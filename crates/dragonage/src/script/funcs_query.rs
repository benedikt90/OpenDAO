//! World query and object-property routines: facings and orientations, locations, the nearest
//! object to a location, tags and teams, object flags, creature and placeable blueprint fields,
//! and the pure angle, distance and hex conversions.
//!
//! Blueprint fields are read from the resources on each call: UTC for a creature, UTP for a
//! placeable. A script's SetPlot, SetPlaceableState and the like take the place of the blueprint
//! value for the rest of the run ([`Overrides`]). The routines were compared with the engine's handlers
//! (NOTES.md, "Deep verification: queries and objects"). The object orientation is the quaternion
//! `[x, y, z, w]` the area record gives; the engine's facing vector is that quaternion applied to +Y
//! ([`crate::facing::forward`]), and script angles are `atan2(-x, +-y)` of it in degrees.
//!
//! Left out: line of sight (no per-area collision is loaded for the world), trigger containment
//! (triggers are not instanced), hostility and reaction routines (the group filter is unknown),
//! the threat and perception tables (no model), and the nearest-by-group and by-hostility
//! searches (their parameter layout is not known).

use std::cmp::Ordering;

use aurora::gff3::Struct as Gff3Struct;
use aurora::locstring::{Gender, Language};
use nwscript::{Engine, Error, FunctionContext, ObjectId, Variable};

use super::funcs_math::normalized;
use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, RoutineFn, WorldRoutineFn};
use crate::events::event_cell;
use crate::facing;
use crate::game_state::SoundRequest;
use crate::world::{object_type, World};

/// NWScript name to routine, for the routines that read or change the world.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("RandomFloat", random_float),
    ("GetOrientation", get_orientation),
    ("SetOrientation", set_orientation),
    ("Location", location),
    ("IsLocationValid", is_location_valid),
    ("GetLocation", get_location),
    ("SetLocation", set_location),
    ("GetPositionFromLocation", get_position_from_location),
    ("SetLocationPosition", set_location_position),
    ("GetAreaFromLocation", get_area_from_location),
    ("SetLocationArea", set_location_area),
    ("GetFacingFromLocation", get_facing_from_location),
    ("GetOrientationFromLocation", get_orientation_from_location),
    ("SetLocationOrientation", set_location_orientation),
    ("SetLocationFacing", set_location_facing),
    (
        "GetDistanceBetweenLocations",
        get_distance_between_locations,
    ),
    ("GetNearestObjectToLocation", get_nearest_object_to_location),
    ("SetTag", set_tag),
    ("GetTeamId", get_team_id),
    ("SetTeamId", set_team_id),
    ("GetObjectInteractive", get_object_interactive),
    ("IsPlot", is_plot),
    ("SetPlot", set_plot),
    ("IsImmortal", is_immortal),
    ("Engine_SetImmortal", set_immortal),
    ("IsDestroyable", is_destroyable),
    ("SetDestroyable", set_destroyable),
    ("GetCreatureGender", get_creature_gender),
    ("GetCreatureRacialType", get_creature_racial_type),
    ("SetCreatureRacialType", set_creature_racial_type),
    ("GetCreatureRank", get_creature_rank),
    ("SetCreatureRank", set_creature_rank),
    ("HasConversation", has_conversation),
    (
        "GetCreatureTreasureCategory",
        get_creature_treasure_category,
    ),
    ("GetCanDiePermanently", get_can_die_permanently),
    ("GetCombatantType", get_combatant_type),
    ("GetPlaceableAction", get_placeable_action),
    ("SetPlaceableActionResult", set_placeable_action_result),
    ("GetPlaceableState", get_placeable_state),
    ("SetPlaceableState", set_placeable_state),
    ("GetPlaceableAutoRemoveKey", get_placeable_auto_remove_key),
    ("GetPlaceableKeyRequired", get_placeable_key_required),
    ("GetPlaceableKeyTag", get_placeable_key_tag),
    ("GetPlaceablePickLockLevel", get_placeable_pick_lock_level),
    ("GetPlaceablePopupText", get_placeable_popup_text),
    (
        "GetPlaceableTreasureCategory",
        get_placeable_treasure_category,
    ),
    ("GetPlaceableTreasureRank", get_placeable_treasure_rank),
    ("GetTrapDetectionDifficulty", get_trap_detection_difficulty),
    ("GetTrapDisarmDifficulty", get_trap_disarm_difficulty),
];

/// NWScript name to routine, for the routines that need no world.
pub const PURE: &[(&str, RoutineFn)] = &[
    ("FeetToMeters", feet_to_meters),
    ("YardsToMeters", yards_to_meters),
    ("HexStringToInt", hex_string_to_int),
    ("AngleToVector", angle_to_vector),
    ("VectorToAngle", vector_to_angle),
];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
    for &(name, routine) in PURE {
        assert!(
            host.register_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// Values scripts set on an object in place of the blueprint's. None keeps the blueprint value.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Overrides {
    pub plot: Option<bool>,
    pub immortal: Option<bool>,
    pub destroyable: Option<bool>,
    pub placeable_state: Option<i32>,
    /// The area instance's own lock, trap and treasure fields of a placeable (`PickLock`,
    /// `KeyRequired`, `AutoRemoveKey`, `TrapDetection`, `TrapDisarm`, `TreasureCategory`, `Rank`).
    /// The instance's value wins over the blueprint's, as the C++ `Placeable::load` reads them.
    pub placeable_fields: PlaceableFields,
    /// The object the script last turned this object to with SetFacingObject. A launcher's shot aims at it
    /// (`World::placeable_shot`).
    pub facing_target: Option<nwscript::ObjectId>,
}

/// The integer fields an area instance may set on a placeable (see [`Overrides::placeable_fields`]).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PlaceableFields {
    pub pick_lock: Option<i32>,
    pub key_required: Option<i32>,
    pub auto_remove_key: Option<i32>,
    pub trap_detection: Option<i32>,
    pub trap_disarm: Option<i32>,
    pub treasure_category: Option<i32>,
    pub rank: Option<i32>,
}

/// A location: an area, a position, and the direction the object faces. A location is a value, so
/// the setters return a new handle and leave the one they were given alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub area: ObjectId,
    pub position: [f32; 3],
    /// The engine's orientation vector (location+0x10): the direction the object faces, as
    /// `GetOrientation` answers it. `Location(area, pos, a)` stores `(-sin a, -cos a, 0)` (see
    /// [`crate::facing::script_direction`]).
    pub orientation: [f32; 3],
}

// Angles and orientations. The conversions between orientation, script angle and direction are in
// `crate::facing`, verified against DAOrigins.exe (NOTES.md, "Deep verification: queries and objects").

/// The object's forward vector (the engine's orientation vector). Zero for an invalid object.
fn orientation_vector(world: &World, id: ObjectId) -> [f32; 3] {
    world
        .object(id)
        .map_or([0.0; 3], |o| facing::forward(o.orientation))
}

fn position_of(world: &World, id: ObjectId) -> [f32; 3] {
    world.object(id).map_or([0.0; 3], |o| o.position)
}

/// The area an object is in: the one it was loaded with, else the area being played.
fn area_of(world: &World, id: ObjectId) -> Option<ObjectId> {
    let object = world.object(id)?;
    object.area.or_else(|| world.current_area())
}

fn toward(from: [f32; 3], to: [f32; 3]) -> [f32; 3] {
    [to[0] - from[0], to[1] - from[1], to[2] - from[2]]
}

// Locations.

pub(crate) fn location_of(value: &Variable) -> Option<&Location> {
    match value {
        Variable::EngineType(Some(engine)) => engine.downcast_ref::<Location>(),
        _ => None,
    }
}

fn handle(location: Location) -> Variable {
    Variable::EngineType(Some(Engine::new(location)))
}

/// A new location handle made from the location in `value` with `change` applied. A null
/// handle stays null.
fn changed_location(value: &Variable, change: impl FnOnce(&mut Location)) -> Variable {
    match location_of(value) {
        Some(location) => {
            let mut location = location.clone();
            change(&mut location);
            handle(location)
        }
        None => Variable::EngineType(None),
    }
}

fn is_area(world: &World, id: ObjectId) -> bool {
    world
        .object(id)
        .is_some_and(|o| o.object_type & object_type::AREA != 0)
}

// Blueprints.

fn is_type(world: &World, id: ObjectId, kind: u32) -> bool {
    world.object(id).is_some_and(|o| o.object_type & kind != 0)
}

/// Read a value from the creature, placeable or item blueprint of `id`.
fn blueprint_read<T>(
    world: &World,
    id: ObjectId,
    read: impl FnOnce(&Gff3Struct<'_>) -> Option<T>,
) -> Option<T> {
    let object = world.object(id)?;
    if object.resref.is_empty() {
        return None;
    }
    let (ext, file_type) = if object.object_type & object_type::CREATURE != 0 {
        ("utc", *b"UTC ")
    } else if object.object_type & object_type::PLACEABLE != 0 {
        ("utp", *b"UTP ")
    } else if object.object_type & object_type::ITEM != 0 {
        ("uti", *b"UTI ")
    } else {
        return None;
    };
    let gff = world.cached_blueprint(&object.resref, ext, &file_type)?;
    read(&gff.top())
}

/// An integer field, signed or unsigned.
pub(crate) fn field_int(top: &Gff3Struct<'_>, label: &str) -> Option<i32> {
    let value = match top.get_sint(label) {
        Ok(Some(v)) => v,
        _ => top.get_uint(label).ok().flatten()? as i64,
    };
    Some(value as i32)
}

/// An integer field of the blueprint, None if the object has no blueprint or the blueprint lacks the field.
pub(crate) fn blueprint_int_opt(world: &World, id: ObjectId, label: &str) -> Option<i32> {
    blueprint_read(world, id, |top| field_int(top, label))
}

/// An integer field of the blueprint, 0 if it has none.
pub(crate) fn blueprint_int(world: &World, id: ObjectId, label: &str) -> i32 {
    blueprint_read(world, id, |top| field_int(top, label)).unwrap_or(0)
}

/// A string field of the blueprint, empty if it has none.
pub(crate) fn blueprint_text(world: &World, id: ObjectId, label: &str) -> String {
    blueprint_read(world, id, |top| top.get_string(label).ok().flatten()).unwrap_or_default()
}

/// A localized string field of the blueprint, in English male form, empty if absent.
fn blueprint_loc_text(world: &World, id: ObjectId, label: &str) -> String {
    blueprint_read(world, id, |top| {
        let text = crate::object::locstring(top, label);
        text.get(Language::English as u32, Gender::Male)
            .map(str::to_owned)
    })
    .unwrap_or_default()
}

/// Whether the object is plot-critical: the override if set, else the blueprint's `Plot`.
pub(crate) fn is_plot_of(world: &World, id: ObjectId) -> bool {
    world
        .object(id)
        .and_then(|o| o.overrides.plot)
        .unwrap_or_else(|| blueprint_int(world, id, "Plot") != 0)
}

fn placeable_state_of(world: &World, id: ObjectId) -> i32 {
    world
        .object(id)
        .and_then(|o| o.overrides.placeable_state)
        .unwrap_or_else(|| blueprint_int(world, id, "AnimationState"))
}

/// Define a routine that returns the integer `label` of the blueprint of an object of `kind`
/// (0 for any other object, or a missing field).
macro_rules! blueprint_int_routine {
    ($name:ident, $kind:expr, $label:expr) => {
        fn $name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let world: &World = world;
            let value = object_param(world, ctx, 0)
                .filter(|&id| is_type(world, id, $kind))
                .map_or(0, |id| blueprint_int(world, id, $label));
            ctx.ret = Variable::Int(value);
            Ok(())
        }
    };
}

/// Like [`blueprint_int_routine`], for a string field.
macro_rules! blueprint_text_routine {
    ($name:ident, $kind:expr, $label:expr) => {
        fn $name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let world: &World = world;
            let value = object_param(world, ctx, 0)
                .filter(|&id| is_type(world, id, $kind))
                .map_or_else(String::new, |id| blueprint_text(world, id, $label));
            ctx.ret = Variable::String(value);
            Ok(())
        }
    };
}

// Pure routines.

fn feet_to_meters(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret =
        Variable::Float((f64::from(ctx.params[0].as_float()?) * 0.304_800_003_767_013_55) as f32);
    Ok(())
}

fn yards_to_meters(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // The engine constant is 0.9114 (0xb07da0), not the 0.9144 of a real yard.
    ctx.ret =
        Variable::Float((f64::from(ctx.params[0].as_float()?) * 0.911_400_020_122_528_1) as f32);
    Ok(())
}

/// Handler id 58 is the same function as `StringToInt` (0x64f510): `wcstol(text, &end, 0)`. So
/// "0xFF" is 255 but "FF" is 0 and "10" is 10; the hex prefix is what selects base 16.
fn hex_string_to_int(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(super::funcs_string::wcstol(ctx.params[0].as_str()?));
    Ok(())
}

/// Handler 0x64f260: `(-sin a, cos a, 0)` for degrees `a`, with the engine's degree constant.
fn angle_to_vector(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Vector(facing::script_direction(ctx.params[0].as_float()?, false));
    Ok(())
}

/// Handler 0x64f310: the vector is normalized with the engine's normalizer first (a vector of
/// squared length at most 1e-6 becomes (1, 0, 0)), then `atan2(-x, y)` in degrees, unwrapped.
fn vector_to_angle(ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let v = normalized(ctx.params[0].as_vector()?);
    ctx.ret = Variable::Float(facing::script_angle(v, false));
    Ok(())
}

/// A float in `[0, 1]`, from the script generator. Handler 0x64eb20 takes a 15-bit random value and multiplies
/// it by 1/32767, so 1.0 is a possible answer and there are 32768 distinct values. Deterministic like `Random`.
fn random_float(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let step = world.script.state.random_below(32768);
    ctx.ret = Variable::Float(step as f32 / 32767.0);
    Ok(())
}

// Facings and orientations.

/// The object's facing vector (handler 0x655290 reads the vector at object+0x130). Zero for an
/// invalid object.
fn get_orientation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0).map_or([0.0; 3], |id| orientation_vector(world, id));
    ctx.ret = Variable::Vector(value);
    Ok(())
}

/// Turns the object to face the direction of `vector` (handler 0x655340 normalizes it with the
/// engine's normalizer and stores it as the orientation vector).
fn set_orientation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let direction = normalized(ctx.params[1].as_vector()?);
    world.face_direction(id, direction);
    Ok(())
}

// Locations.

/// `Location(area, position, facing)` (handler 0x65ace0): the orientation vector is the
/// `SetFacing` one, `(-sin a, -cos a, 0)`.
fn location(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = handle(Location {
        area: ctx.params[0].as_object()?,
        position: ctx.params[1].as_vector()?,
        orientation: facing::script_direction(ctx.params[2].as_float()?, true),
    });
    Ok(())
}

/// Handler 0x65ae20: the location names an area that exists, and is not the all-zero location
/// (position (0, 0, 0) with a zero-length orientation vector). A null location is not valid.
fn is_location_valid(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let valid = location_of(&ctx.params[0]).is_some_and(|loc| {
        let empty = loc.position == [0.0; 3] && loc.orientation.iter().all(|&c| c == 0.0);
        is_area(world, loc.area) && !empty
    });
    ctx.ret = Variable::Int(valid as i32);
    Ok(())
}

/// Where the object is, and the way it faces. A null location for an invalid object.
fn get_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match object_param(world, ctx, 0) {
        Some(id) => handle(Location {
            area: area_of(world, id).unwrap_or(ObjectId::INVALID),
            position: position_of(world, id),
            orientation: orientation_vector(world, id),
        }),
        None => Variable::EngineType(None),
    };
    Ok(())
}

/// Moves the object to the position and facing of the location. The area is not changed, since
/// an object does not move between areas here.
fn set_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let Some(loc) = location_of(&ctx.params[1]).cloned() else {
        return Ok(());
    };
    if let Some(object) = world.object_mut(id) {
        object.position = loc.position;
        object.orientation = facing::orientation_of_direction(loc.orientation);
    }
    Ok(())
}

fn get_position_from_location(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let position = location_of(&ctx.params[0]).map_or([0.0; 3], |loc| loc.position);
    ctx.ret = Variable::Vector(position);
    Ok(())
}

fn set_location_position(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let position = ctx.params[1].as_vector()?;
    ctx.ret = changed_location(&ctx.params[0], |loc| loc.position = position);
    Ok(())
}

fn get_area_from_location(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let area = location_of(&ctx.params[0]).map_or(ObjectId::INVALID, |loc| loc.area);
    ctx.ret = Variable::Object(area);
    Ok(())
}

fn set_location_area(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let area = ctx.params[1].as_object()?;
    ctx.ret = changed_location(&ctx.params[0], |loc| loc.area = area);
    Ok(())
}

fn get_facing_from_location(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    // Handler 0x65b630: the stored vector is normalized, y is negated, then `atan2(-x, y)`.
    let facing = location_of(&ctx.params[0]).map_or(0.0, |loc| {
        facing::script_angle(normalized(loc.orientation), true)
    });
    ctx.ret = Variable::Float(facing);
    Ok(())
}

fn get_orientation_from_location(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let orientation = location_of(&ctx.params[0]).map_or([0.0; 3], |loc| loc.orientation);
    ctx.ret = Variable::Vector(orientation);
    Ok(())
}

fn set_location_orientation(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    // Handler 0x65b860 stores the vector normalized.
    let orientation = normalized(ctx.params[1].as_vector()?);
    ctx.ret = changed_location(&ctx.params[0], |loc| loc.orientation = orientation);
    Ok(())
}

/// Handler 0x65b6f0: the `Location` vector for the angle, `(-sin a, -cos a, 0)`.
fn set_location_facing(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let orientation = facing::script_direction(ctx.params[1].as_float()?, true);
    ctx.ret = changed_location(&ctx.params[0], |loc| loc.orientation = orientation);
    Ok(())
}

/// The distance between two locations in the same area. Locations in different areas give -1.0 (handler
/// 0x655b70 starts at -1.0 and only an equal area id changes it); a null one gives 0.
fn get_distance_between_locations(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let distance = match (location_of(&ctx.params[0]), location_of(&ctx.params[1])) {
        (Some(a), Some(b)) if a.area == b.area => {
            let d = toward(a.position, b.position);
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
        }
        (Some(_), Some(_)) => -1.0,
        _ => 0.0,
    };
    ctx.ret = Variable::Float(distance);
    Ok(())
}

/// Up to `count` objects of the type mask nearest to the location, in the location's area.
fn get_nearest_object_to_location(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let world: &World = world;
    let ids = match location_of(&ctx.params[0]).cloned() {
        Some(loc) => {
            let mask = ctx.params[1].as_int()? as u32;
            let count = ctx.params[2].as_int()?.max(1) as usize; // a count below 1 is raised to 1 (0x6716a7)
            let mut candidates: Vec<(f32, ObjectId)> = world
                .objects_in_order()
                .into_iter()
                .filter(|&id| {
                    world.object(id).is_some_and(|o| o.object_type & mask != 0)
                        && area_of(world, id) == Some(loc.area)
                })
                .map(|id| {
                    let d = toward(loc.position, position_of(world, id));
                    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2], id)
                })
                .collect();
            candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
            candidates
                .into_iter()
                .take(count)
                .map(|(_, id)| id)
                .collect()
        }
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

// Tags, teams and flags.

/// `SetTag(object, tag)`: the object moves in the tag index, and keeps its creation order there.
fn set_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = ctx.params[1].as_str()?.to_string();
    if let Some(id) = object_param(world, ctx, 0) {
        world.set_tag(id, &tag);
    }
    Ok(())
}

/// The object's `TeamId`, or -1 if it has none.
fn get_team_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let team = object_param(world, ctx, 0)
        .and_then(|id| world.object(id))
        .and_then(|o| o.team)
        .unwrap_or(-1);
    ctx.ret = Variable::Int(team);
    Ok(())
}

fn set_team_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let team = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.team = Some(team);
        }
    }
    Ok(())
}

/// Whether the object can be interacted with. False for an invalid object.
fn get_object_interactive(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let interactive = object_param(world, ctx, 0).is_some_and(|id| match world.object(id) {
        // A placeable's interactive state is its usable flag (see SetObjectInteractive).
        Some(object) if object.object_type & crate::world::object_type::PLACEABLE != 0 => {
            object.usable
        }
        _ => world.script.state.is_interactive(id),
    });
    ctx.ret = Variable::Int(interactive as i32);
    Ok(())
}

fn is_plot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let plot = object_param(world, ctx, 0).is_some_and(|id| is_plot_of(world, id));
    ctx.ret = Variable::Int(plot as i32);
    Ok(())
}

fn set_plot(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let plot = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.overrides.plot = Some(plot);
        }
    }
    Ok(())
}

fn is_immortal(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let immortal = object_param(world, ctx, 0).is_some_and(|id| world.is_immortal(id));
    ctx.ret = Variable::Int(immortal as i32);
    Ok(())
}

fn set_immortal(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let immortal = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.overrides.immortal = Some(immortal);
        }
    }
    Ok(())
}

fn is_destroyable(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let destroyable = object_param(world, ctx, 0).is_some_and(|id| {
        world
            .object(id)
            .and_then(|o| o.overrides.destroyable)
            .unwrap_or_else(|| blueprint_int(world, id, "IsDestroyable") != 0)
    });
    ctx.ret = Variable::Int(destroyable as i32);
    Ok(())
}

fn set_destroyable(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let destroyable = ctx.params[1].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(object) = world.object_mut(id) {
            object.overrides.destroyable = Some(destroyable);
        }
    }
    Ok(())
}

// Creatures.

fn is_creature(world: &World, id: ObjectId) -> bool {
    is_type(world, id, object_type::CREATURE)
}

impl World {
    /// A creature's gender: the hero's as the player chose it or the save holds it (`hero_look`; the hero's template is
    /// the default player, male), else its blueprint's `Appearance Data`.`Gender`. None when neither says.
    pub(crate) fn creature_gender(&self, id: ObjectId) -> Option<i32> {
        if self.hero() == Some(id) {
            if let Some(gender) = self.hero_look.gender {
                return Some(gender as i32);
            }
        }
        blueprint_read(self, id, |top| {
            let appearance = top.strukt("Appearance Data").ok()?;
            appearance
                .get_uint("Gender")
                .ok()
                .flatten()
                .map(|v| v as i32)
        })
    }
}

/// `Appearance Data`.`Gender` of a creature blueprint, 0 if absent. The enum is not known; the
/// raw value is returned (the install uses 1, 2 and 3).
fn get_creature_gender(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let gender = object_param(world, ctx, 0)
        .filter(|&id| is_creature(world, id))
        .and_then(|id| world.creature_gender(id))
        // Handler 0x65a400 starts at -1 and only a creature answers.
        .unwrap_or_else(|| {
            if object_param(world, ctx, 0).is_some_and(|id| is_creature(world, id)) {
                0
            } else {
                -1
            }
        });
    ctx.ret = Variable::Int(gender);
    Ok(())
}

/// The creature's race (`Race` in its blueprint, or as set since).
fn get_creature_racial_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let race = match object_param(world, ctx, 0) {
        Some(id) if world.ensure_creature(id) => {
            world.rules.creatures.get(&id).map_or(0, |c| c.race)
        }
        // Handler 0x65a590 starts at -1 and only a creature answers.
        _ => -1,
    };
    ctx.ret = Variable::Int(race);
    Ok(())
}

/// Sets the race that the creature's rules use from now on. Non-creatures are unchanged.
fn set_creature_racial_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let race = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if world.ensure_creature(id) {
            if let Some(record) = world.rules.creatures.get_mut(&id) {
                record.race = race;
            }
        }
    }
    Ok(())
}

/// The creature's rank: the value a script set with SetCreatureRank, else its blueprint's `Rank`.
fn get_creature_rank(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = object_param(world, ctx, 0)
        .filter(|&id| world.ensure_creature(id))
        .map_or(0, |id| world.creature_rank(id));
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `HasConversation(object)`: 1 if the object's blueprint names a conversation, else 0. Reads the
/// blueprint's `Conversation` field (unverified, as IsPlot reads `Plot`).
fn has_conversation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let has = object_param(world, ctx, 0)
        .is_some_and(|id| !blueprint_text(world, id, "Conversation").is_empty());
    ctx.ret = Variable::Int(has as i32);
    Ok(())
}

/// `SetCreatureRank(creature, rank)`: the rank the creature has from now on. A non-creature is
/// unchanged.
fn set_creature_rank(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let rank = ctx.params[1].as_int()?;
    if let Some(id) =
        object_param(world, ctx, 0).filter(|&id| is_type(world, id, object_type::CREATURE))
    {
        world.game.set_int(id, "Rank", rank);
    }
    Ok(())
}
blueprint_int_routine!(
    get_creature_treasure_category,
    object_type::CREATURE,
    "TreasureCategory"
);

blueprint_int_routine!(get_combatant_type, object_type::CREATURE, "Combatant");

/// The game-state key of the action pending on a placeable (see [`crate::placeable::use_action`]).
pub(crate) const PLACEABLE_ACTION: &str = "PlaceableAction";

/// `GetPlaceableAction(placeable)`: the action pending on the placeable, 0 for none or for an
/// object that is not a placeable. Verified (handler 0x65ef60): a placeable lookup, then the 16-bit
/// field at +0x68c. The use command sets it before delivering the USE event.
fn get_placeable_action(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let action = object_param(world, ctx, 0)
        .filter(|&id| is_type(world, id, object_type::PLACEABLE))
        .map_or(0, |id| world.game.int(id, PLACEABLE_ACTION) & 0xffff);
    ctx.ret = Variable::Int(action);
    Ok(())
}

/// `SetPlaceableActionResult(placeable, action, success, extra)`: finishes the placeable's pending
/// action. Verified (handler 0x65eec0, then 0x74fc10): the engine hands the result to the
/// placeable's script component when it has one and `success` is set, and clears the 16-bit
/// pending action at +0x68c either way. The port clears the pending action and, on success, moves
/// the placeable along its state table (the state controller runs right after this call in the
/// trace, see [`World::apply_placeable_action`]).
fn set_placeable_action_result(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let action = ctx.params[1].as_int()?;
    let success = ctx.params[2].as_int()?;
    ctx.params[3].as_int()?;
    // The creator of the running event is the USE's user: the shooter of a launcher's shot.
    let user = ctx
        .env
        .get("Event")
        .and_then(event_cell)
        .map(|event| event.borrow().creator);
    if let Some(id) =
        object_param(world, ctx, 0).filter(|&id| is_type(world, id, object_type::PLACEABLE))
    {
        world.game.set_int(id, PLACEABLE_ACTION, 0);
        let fired = apply_placeable_action(world, id, action, success != 0);
        // A USE the state table takes (a launcher's shot, see `World::placeable_shot`) fires the placeable.
        if let Some(user) = user.filter(|_| fired && action == crate::placeable::action::USE) {
            world.placeable_shot(id, user);
        }
    }
    Ok(())
}

/// Whether the creature can die permanently: false when its blueprint says `NoPermDeath`.
fn get_can_die_permanently(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let can = object_param(world, ctx, 0)
        .filter(|&id| is_creature(world, id))
        .is_some_and(|id| blueprint_int(world, id, "NoPermDeath") == 0);
    ctx.ret = Variable::Int(can as i32);
    Ok(())
}

// Placeables and traps.

fn is_placeable(world: &World, id: ObjectId) -> bool {
    is_type(world, id, object_type::PLACEABLE)
}

fn get_placeable_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let state = object_param(world, ctx, 0)
        .filter(|&id| is_placeable(world, id))
        .map_or(-1, |id| placeable_state_of(world, id));
    // Handler 0x65f590 starts at -1 and a placeable replaces it.
    ctx.ret = Variable::Int(state);
    Ok(())
}

fn set_placeable_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if is_placeable(world, id) {
            change_placeable_state(world, id, state);
        }
    }
    Ok(())
}

/// The state a placeable keeps for `state` (what `0x74f9d0` stores): a state its `StateController`
/// table has no row for becomes 0. The applier compares the state with the table's row count (at
/// +0x20, the rows read by `0xa3bae0`) with `setge` and masks the state with the result, so a state
/// at or past the count is stored as 0. A placeable with no state table keeps the state as given.
pub(crate) fn stored_state(state: i32, rows: Option<i32>) -> i32 {
    match rows {
        Some(rows) if !(0..rows).contains(&state) => 0,
        _ => state,
    }
}

/// Set the state of placeable `id` and queue the change, which plays its animation (see
/// `dragonage::placeable_state`).
pub(crate) fn change_placeable_state(world: &mut World, id: ObjectId, state: i32) {
    let from = placeable_state_of(world, id);
    let rows = placeable_controller(world, id).and_then(|controller| {
        let rm = world.resources.clone();
        crate::placeable_state::StateTable::load(&rm, &controller).map(|table| table.row_count())
    });
    let state = stored_state(state, rows);
    if let Some(object) = world.object_mut(id) {
        object.overrides.placeable_state = Some(state);
    }
    world.note_placeable_change(id, from, state);
    // The lock came off (a pick, a key, a script): UNLOCKED (23) to the placeable, queued as the script is running (pass
    // 773). The cores' case only logs; GUESSED moment, the exe's sender is not read.
    if from == crate::placeable::LOCKED_STATE && state != crate::placeable::LOCKED_STATE {
        let event =
            crate::events::Event::new(crate::events::EventType::UNLOCKED, ObjectId::INVALID, id);
        world.signal_event(event, None);
    }
    if let Some(sound) = placeable_transition_sound(world, id, from, state) {
        world.push_sound_request(SoundRequest::Play { source: id, sound });
    }
    // The lock came off: the row's pick-lock success sound (GUESSED moment)
    if from == crate::placeable::LOCKED_STATE && state != crate::placeable::LOCKED_STATE {
        play_placeable_sound(world, id, &["PickLockSuccess"]);
    }
}

impl World {
    /// Change placeable `id` to `state` as `SetPlaceableState` does: the state, the animation
    /// change and the transition sound. For the window's own changes and for tests.
    pub fn set_placeable_state(&mut self, id: ObjectId, state: i32) {
        change_placeable_state(self, id, state);
    }
}

/// The `StateController` of placeable `id`'s appearance (its row of `placeable_types`, read from
/// its blueprint), such as `StateCnt_Door`. None if it has none.
pub(crate) fn placeable_controller(world: &mut World, id: ObjectId) -> Option<String> {
    placeable_type_cell(world, id, "StateController")
}

/// Whether placeable `id`'s appearance row sets `EnableCollisionEvent` (`placeable_types`, column hash 0xe19f98b1).
/// The exe reads the column in one place, 0x74f7e3 (a method of the placeable, 0x74f7a0, that sets up its physics
/// body): a non-zero value calls the body helper's vtable +0x5c with 0.2 (the call is not decoded; that it is what
/// gives the body the trigger flag the contact callback tests is inferred). The rows that set it are the invisible
/// area transitions (159, 162, 233, 272) and the invisible static object 523.
pub(crate) fn placeable_collision_event(world: &mut World, id: ObjectId) -> bool {
    placeable_type_cell(world, id, "EnableCollisionEvent")
        .is_some_and(|v| v.trim().parse::<i32>().is_ok_and(|n| n != 0))
}

/// A cell of placeable `id`'s row in `placeable_types`, the row of its blueprint's `Appearance`.
/// None when the placeable has no such row or the cell is empty (`****`).
fn placeable_type_cell(world: &mut World, id: ObjectId, column: &str) -> Option<String> {
    let resref = world.object(id)?.resref.clone();
    let appearance = world
        .cached_blueprint(&resref, "utp", b"UTP ")?
        .top()
        .get_uint("Appearance")
        .ok()
        .flatten()?;
    let rm = world.resources.clone();
    let table = world.script.twodas.merged(&rm, "placeable_types")?;
    let row = table.find_row("ID", &appearance.to_string())?;
    (!row.is_empty(column)).then(|| row.string(column).to_owned())
}

/// Play the sound that `column` of placeable `id`'s `placeable_types` row names (`PickLockSuccess`, `PickLockFailure`,
/// `Locked`, `Hit` or a weapon column), as a one-shot at the placeable. GUESSED: which moment the exe plays each at is
/// not read (the cells' names say what they are for).
pub(crate) fn play_placeable_sound(world: &mut World, id: ObjectId, columns: &[&str]) {
    let sound = columns
        .iter()
        .find_map(|column| placeable_type_cell(world, id, column));
    if let Some(sound) = sound {
        world.push_sound_request(SoundRequest::Play { source: id, sound });
    }
}

/// The `placeable_types` weapon column for the weapon `creature` swings: by the base item's label (`ItemStatDef`),
/// `BareHands` for none. GUESSED mapping; the columns are `Sword`, `Axe`, `Blunt`, `Dagger`, `Staff`, `BareHands`,
/// `Claws`, `Arrow`, `Rock` (313 rows give the first four a `glo_fly_wep/weapon_impacts/<kind>/impact_materials/<material>`
/// event).
fn weapon_hit_column(world: &World, creature: ObjectId) -> &'static str {
    world
        .rules
        .weapon_stats(creature, 1)
        .map_or("BareHands", |w| hit_column_of_label(&w.label))
}

fn hit_column_of_label(label: &str) -> &'static str {
    let label = label.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| label.contains(w));
    if has(&["axe"]) {
        "Axe"
    } else if has(&["mace", "hammer", "club", "maul"]) {
        "Blunt"
    } else if has(&["dagger", "knife"]) {
        "Dagger"
    } else if has(&["staff"]) {
        "Staff"
    } else if has(&["bow", "arrow"]) {
        "Arrow"
    } else {
        "Sword"
    }
}

/// A blow (DAMAGED) or the breaking (DEATH) of a placeable, seen as the event is signalled: the blow plays the
/// weapon-material hit sound of the placeable's row (else its `Hit` cell), the breaking queues its `DestroyVFX` row
/// as a visual request at it (the window plays it). GUESSED: the exe's own senders of both are not read.
pub(crate) fn note_placeable_blow(
    world: &mut World,
    target: ObjectId,
    creator: ObjectId,
    broke: bool,
) {
    if !broke {
        let column = weapon_hit_column(world, creator);
        let sound = placeable_type_cell(world, target, column)
            .or_else(|| placeable_type_cell(world, target, "Hit"));
        if let Some(sound) = sound {
            world.push_sound_request(SoundRequest::Play {
                source: target,
                sound,
            });
        }
        return;
    }
    let vfx = placeable_type_cell(world, target, "DestroyVFX")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .filter(|&v| v != 0);
    if let Some(vfx) = vfx {
        world.push_visual_request(target, vfx, 0.0);
    }
}

/// The sound a placeable plays when its state changes from `from` to `to`: the `placeable_types`
/// cell of the change (`ClosedToOpened`, `OpenedToClosed`, or `Destroyed` for a state named
/// `Dead`), by the state labels of its `StateController` table (`Closed_Unlocked`,
/// `Closed_Locked`, `Open`, `Dead` in `statecnt_door`). None for any other change, or when the row
/// has no sound for it.
pub(crate) fn placeable_transition_sound(
    world: &mut World,
    id: ObjectId,
    from: i32,
    to: i32,
) -> Option<String> {
    let controller = placeable_controller(world, id)?;
    let rm = world.resources.clone();
    let states = crate::placeable_state::StateTable::load(&rm, &controller)?;
    let column = match (states.label(from)?.as_str(), states.label(to)?.as_str()) {
        (was, "Open") if was.starts_with("Closed") => "ClosedToOpened",
        ("Open", now) if now.starts_with("Closed") => "OpenedToClosed",
        (_, "Dead") => "Destroyed",
        _ => return None,
    };
    placeable_type_cell(world, id, column)
}

/// The state a finished action moves placeable `id` to: its `StateController` table's `ActionN`
/// and `SuccessN` columns, read at its current state (the engine's state controller, which runs
/// after `SetPlaceableActionResult`). A failed action, a placeable without a state or controller,
/// and an action the row does not name change nothing. The change goes through
/// [`change_placeable_state`], so the animation plays.
///
/// Returns true when the table moved the placeable (the change was made).
fn apply_placeable_action(world: &mut World, id: ObjectId, action: i32, success: bool) -> bool {
    if !success {
        return false;
    }
    let Some(from) = world.object(id).and_then(|o| o.overrides.placeable_state) else {
        return false;
    };
    let Some(controller) = placeable_controller(world, id) else {
        return false;
    };
    let rm = world.resources.clone();
    let Some(table) = crate::placeable_state::StateTable::load(&rm, &controller) else {
        return false;
    };
    match table.success(from, action) {
        Some(to) => {
            change_placeable_state(world, id, to);
            true
        }
        None => false,
    }
}

/// An integer field of a placeable: the area instance's value when it set one, else the
/// blueprint's (0 when neither has it).
pub(crate) fn placeable_int(
    world: &World,
    id: ObjectId,
    label: &str,
    instance: fn(&PlaceableFields) -> Option<i32>,
) -> i32 {
    world
        .object(id)
        .and_then(|o| instance(&o.overrides.placeable_fields))
        .unwrap_or_else(|| blueprint_int(world, id, label))
}

/// Define a routine that returns a placeable's integer field `label`, the instance's first.
macro_rules! placeable_field_routine {
    ($name:ident, $label:expr, $field:ident) => {
        fn $name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let world: &World = world;
            let value = object_param(world, ctx, 0)
                .filter(|&id| is_placeable(world, id))
                .map_or(0, |id| placeable_int(world, id, $label, |f| f.$field));
            ctx.ret = Variable::Int(value);
            Ok(())
        }
    };
}

placeable_field_routine!(
    get_placeable_auto_remove_key,
    "AutoRemoveKey",
    auto_remove_key
);
placeable_field_routine!(get_placeable_key_required, "KeyRequired", key_required);
blueprint_text_routine!(get_placeable_key_tag, object_type::PLACEABLE, "KeyName");
placeable_field_routine!(get_placeable_pick_lock_level, "PickLock", pick_lock);
placeable_field_routine!(
    get_placeable_treasure_category,
    "TreasureCategory",
    treasure_category
);
placeable_field_routine!(get_placeable_treasure_rank, "Rank", rank);
placeable_field_routine!(
    get_trap_detection_difficulty,
    "TrapDetection",
    trap_detection
);
placeable_field_routine!(get_trap_disarm_difficulty, "TrapDisarm", trap_disarm);

/// The placeable's popup text (`LocPopupText`), in English male form.
fn get_placeable_popup_text(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let world: &World = world;
    let text = object_param(world, ctx, 0)
        .filter(|&id| is_placeable(world, id))
        .map_or_else(String::new, |id| {
            blueprint_loc_text(world, id, "LocPopupText")
        });
    ctx.ret = Variable::String(text);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;
    use crate::world::{test_world, Object};

    /// Pass 774: the weapon column a blow on a placeable plays, by the weapon's label.
    #[test]
    fn a_weapon_label_picks_the_placeable_hit_column() {
        for (label, column) in [
            ("Greatsword", "Sword"),
            ("Battleaxe", "Axe"),
            ("Mace", "Blunt"),
            ("Dagger", "Dagger"),
            ("Mage staff", "Staff"),
            ("Longbow", "Arrow"),
        ] {
            assert_eq!(hit_column_of_label(label), column, "{label}");
        }
    }

    /// Pass 774: a placeable with no row (a test world has no install) breaks and takes blows without a sound or an effect.
    #[test]
    fn a_placeable_without_a_row_breaks_silently() {
        let mut world = test_world();
        let crate_ = world.insert(Object::new(object_type::PLACEABLE, "crate"));
        let hero = world.create_fake_pc();
        note_placeable_blow(&mut world, crate_, hero, false);
        note_placeable_blow(&mut world, crate_, hero, true);
        assert!(world.take_visual_requests().is_empty());
    }

    /// The GetFacing answer for `id` with the given flag (true: the default, mirrored y).
    fn script_facing(world: &World, id: ObjectId, mirror_y: bool) -> Option<f32> {
        world
            .object(id)
            .map(|o| facing::script_angle_of(o.orientation, mirror_y))
    }

    /// Call `name` on `world` with `args`, the way the VM does.
    fn call(world: &mut World, name: &str, args: Vec<Variable>) -> Variable {
        let mut host = DaHost::dao(world);
        invoke(&mut host, name, args)
    }

    fn float(v: Variable) -> f32 {
        match v {
            Variable::Float(f) => f,
            other => panic!("expected a float, got {other:?}"),
        }
    }

    fn int(v: Variable) -> i32 {
        match v {
            Variable::Int(i) => i,
            other => panic!("expected an int, got {other:?}"),
        }
    }

    fn vector(v: Variable) -> [f32; 3] {
        match v {
            Variable::Vector(x) => x,
            other => panic!("expected a vector, got {other:?}"),
        }
    }

    fn text(v: Variable) -> String {
        match v {
            Variable::String(s) => s,
            other => panic!("expected a string, got {other:?}"),
        }
    }

    fn object(v: Variable) -> ObjectId {
        match v {
            Variable::Object(id) => id,
            other => panic!("expected an object, got {other:?}"),
        }
    }

    fn location(v: &Variable) -> Location {
        location_of(v).cloned().expect("a location")
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    fn near3(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| near(a[i], b[i]))
    }

    fn members(v: Variable) -> Vec<ObjectId> {
        let Variable::Array(array) = v else {
            panic!("expected an array");
        };
        let elems = array.borrow();
        elems.iter().map(|v| v.as_object().unwrap()).collect()
    }

    fn area(world: &mut World) -> ObjectId {
        world.insert(Object::new(object_type::AREA, "area"))
    }

    #[test]
    fn pure_conversions() {
        let mut world = test_world();
        assert!(near(
            float(call(
                &mut world,
                "FeetToMeters",
                vec![Variable::Float(10.0)]
            )),
            3.048
        ));
        assert!(near(
            float(call(
                &mut world,
                "YardsToMeters",
                vec![Variable::Float(2.0)]
            )),
            1.8228
        ));
        let hex = |world: &mut World, s: &str| {
            int(call(
                world,
                "HexStringToInt",
                vec![Variable::String(s.into())],
            ))
        };
        assert_eq!(hex(&mut world, "0xFF"), 255);
        assert_eq!(hex(&mut world, "ff"), 0); // same handler as StringToInt: base 0
        assert_eq!(hex(&mut world, "10"), 10);
        assert_eq!(hex(&mut world, "zz"), 0);
        assert_eq!(hex(&mut world, ""), 0);

        let v = vector(call(
            &mut world,
            "AngleToVector",
            vec![Variable::Float(90.0)],
        ));
        // Handler 0x64f260: (-sin a, cos a, 0); 0x64f310: atan2(-x, y) in degrees, not wrapped.
        assert!(near3(v, [-1.0, 0.0, 0.0]));
        let up = vector(call(
            &mut world,
            "AngleToVector",
            vec![Variable::Float(0.0)],
        ));
        assert!(near3(up, [0.0, 1.0, 0.0]));
        let angle = |world: &mut World, v: [f32; 3]| {
            float(call(world, "VectorToAngle", vec![Variable::Vector(v)]))
        };
        assert!(near(angle(&mut world, [0.0, 1.0, 0.0]), 0.0));
        assert!(near(angle(&mut world, [-1.0, 0.0, 0.0]), 90.0));
        assert!(near(angle(&mut world, [1.0, 0.0, 0.0]), -90.0));
        assert!(near(angle(&mut world, [0.0, -1.0, 0.0]), -180.0));
        // A zero vector normalizes to (1, 0, 0) first.
        assert!(near(angle(&mut world, [0.0; 3]), -90.0));

        for _ in 0..50 {
            let f = float(call(&mut world, "RandomFloat", vec![]));
            assert!((0.0..=1.0).contains(&f));
        }
    }

    #[test]
    fn facings_and_orientations_round_trip() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let orient = |world: &mut World, v: [f32; 3]| {
            call(
                world,
                "SetOrientation",
                vec![Variable::Object(pc), Variable::Vector(v)],
            );
            vector(call(world, "GetOrientation", vec![Variable::Object(pc)]))
        };
        // SetOrientation normalizes (0x451a30) and GetOrientation reads it back.
        assert!(near3(orient(&mut world, [3.0, 0.0, 0.0]), [1.0, 0.0, 0.0]));
        assert!(near(script_facing(&world, pc, true).unwrap(), -90.0));
        assert!(near3(orient(&mut world, [0.0, 2.0, 0.0]), [0.0, 1.0, 0.0]));
        assert!(near(script_facing(&world, pc, true).unwrap(), -180.0));
        // The flag-0 angle is the yaw of the same vector: 0 for +Y.
        assert!(near(script_facing(&world, pc, false).unwrap(), 0.0));
        // The vector of a script angle `a` (flag 1) is (-sin a, -cos a): 270 gives (1, 0).
        assert!(near3(
            facing::script_direction(270.0, true),
            [1.0, 0.0, 0.0]
        ));
        world.face_direction(pc, facing::script_direction(270.0, true));
        assert!(near(script_facing(&world, pc, true).unwrap(), -90.0));
        let invalid = Variable::Object(ObjectId::INVALID);
        assert!(script_facing(&world, ObjectId::INVALID, true).is_none());
        assert_eq!(
            vector(call(&mut world, "GetOrientation", vec![invalid])),
            [0.0; 3]
        );
    }

    /// The area record's quaternion rotates +Y into the vector at object+0x130 (`FUN_004cbd30`),
    /// and the script angle is `atan2(-x, +-y)` of it: the identity faces +Y, which is -180 (the
    /// negative zero of -x keeps the sign) with the default flag and 0 with flag 0.
    #[test]
    fn the_angle_comes_from_the_forward_vector_of_the_quaternion() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let get = |world: &mut World, flag: i32| script_facing(world, pc, flag == 1).unwrap();
        world.object_mut(pc).unwrap().orientation = [0.0, 0.0, 0.0, 1.0];
        assert!(near(get(&mut world, 1), -180.0));
        assert!(near(get(&mut world, 0), 0.0));
        assert!(near3(
            vector(call(
                &mut world,
                "GetOrientation",
                vec![Variable::Object(pc)]
            )),
            [0.0, 1.0, 0.0]
        ));
        // A quarter turn about +Z (counter-clockwise) turns +Y into -X.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        world.object_mut(pc).unwrap().orientation = [0.0, 0.0, h, h];
        assert!(near3(
            vector(call(
                &mut world,
                "GetOrientation",
                vec![Variable::Object(pc)]
            )),
            [-1.0, 0.0, 0.0]
        ));
        assert!(near(get(&mut world, 1), 90.0));
        assert!(near(get(&mut world, 0), 90.0));
        // 180 - yaw for the default flag, yaw for flag 0 (here 45 degrees).
        let q = (22.5f32).to_radians();
        world.object_mut(pc).unwrap().orientation = [0.0, 0.0, q.sin(), q.cos()];
        assert!(near(get(&mut world, 0), 45.0));
        assert!(near(get(&mut world, 1), 135.0));
        // The conversion helpers agree with the round trip.
        let f = facing::forward(facing::orientation_of_direction([0.6, 0.8, 0.0]));
        assert!(near3(f, [0.6, 0.8, 0.0]));
    }

    #[test]
    fn a_location_at_the_origin_with_no_orientation_is_not_valid() {
        let mut world = test_world();
        let area = area(&mut world);
        let value = |position: [f32; 3], orientation: [f32; 3]| {
            handle(Location {
                area,
                position,
                orientation,
            })
        };
        let valid = |world: &mut World, v: Variable| int(call(world, "IsLocationValid", vec![v]));
        assert_eq!(valid(&mut world, value([0.0; 3], [0.0; 3])), 0);
        assert_eq!(valid(&mut world, value([0.0; 3], [0.0, 1.0, 0.0])), 1);
        assert_eq!(valid(&mut world, value([1.0, 0.0, 0.0], [0.0; 3])), 1);
        // Location(area, origin, 0) keeps a non-zero vector, so it is valid.
        let origin = call(
            &mut world,
            "Location",
            vec![
                Variable::Object(area),
                Variable::Vector([0.0; 3]),
                Variable::Float(0.0),
            ],
        );
        assert_eq!(valid(&mut world, origin), 1);
    }

    #[test]
    fn facing_toward_a_position_or_an_object() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let target = world.create_fake_pc();
        call(
            &mut world,
            "SetPosition",
            vec![Variable::Object(pc), Variable::Vector([0.0; 3])],
        );
        call(
            &mut world,
            "SetPosition",
            vec![Variable::Object(target), Variable::Vector([-5.0, 0.0, 0.0])],
        );
        call(
            &mut world,
            "SetFacingPosition",
            vec![Variable::Object(pc), Variable::Vector([0.0, 5.0, 0.0])],
        );
        // North is +Y, which the default flag reads as 180 - 0 = -180.
        assert!(near(
            float(call(&mut world, "GetFacing", vec![Variable::Object(pc)])),
            -180.0
        ));
        call(
            &mut world,
            "SetFacingObject",
            vec![Variable::Object(pc), Variable::Object(target)],
        );
        // The target is at -X, which reads 90 with the default flag.
        assert!(near(
            float(call(&mut world, "GetFacing", vec![Variable::Object(pc)])),
            90.0
        ));
    }

    #[test]
    fn locations_are_values_with_area_position_and_facing() {
        let mut world = test_world();
        let area = area(&mut world);
        let loc = call(
            &mut world,
            "Location",
            vec![
                Variable::Object(area),
                Variable::Vector([1.0, 2.0, 3.0]),
                Variable::Float(90.0),
            ],
        );
        assert_eq!(
            int(call(&mut world, "IsLocationValid", vec![loc.clone()])),
            1
        );
        assert_eq!(
            vector(call(
                &mut world,
                "GetPositionFromLocation",
                vec![loc.clone()]
            )),
            [1.0, 2.0, 3.0]
        );
        assert!(near(
            float(call(&mut world, "GetFacingFromLocation", vec![loc.clone()])),
            90.0
        ));
        assert_eq!(
            object(call(&mut world, "GetAreaFromLocation", vec![loc.clone()])),
            area
        );

        let moved = call(
            &mut world,
            "SetLocationPosition",
            vec![loc.clone(), Variable::Vector([4.0, 5.0, 6.0])],
        );
        assert_eq!(
            vector(call(
                &mut world,
                "GetPositionFromLocation",
                vec![moved.clone()]
            )),
            [4.0, 5.0, 6.0]
        );
        assert!(near(
            float(call(&mut world, "GetFacingFromLocation", vec![moved])),
            90.0
        ));
        // The original is unchanged.
        assert_eq!(
            vector(call(
                &mut world,
                "GetPositionFromLocation",
                vec![loc.clone()]
            )),
            [1.0, 2.0, 3.0]
        );

        let turned = call(
            &mut world,
            "SetLocationFacing",
            vec![loc.clone(), Variable::Float(0.0)],
        );
        assert!(near(
            float(call(&mut world, "GetFacingFromLocation", vec![turned])),
            0.0
        ));

        let null = Variable::EngineType(None);
        assert_eq!(
            int(call(&mut world, "IsLocationValid", vec![null.clone()])),
            0
        );
        assert_eq!(
            vector(call(
                &mut world,
                "GetPositionFromLocation",
                vec![null.clone()]
            )),
            [0.0; 3]
        );
        let still_null = call(
            &mut world,
            "SetLocationArea",
            vec![null, Variable::Object(area)],
        );
        assert!(matches!(still_null, Variable::EngineType(None)));

        let nowhere = call(
            &mut world,
            "Location",
            vec![
                Variable::Object(ObjectId::INVALID),
                Variable::Vector([0.0; 3]),
                Variable::Float(0.0),
            ],
        );
        assert_eq!(int(call(&mut world, "IsLocationValid", vec![nowhere])), 0);
    }

    #[test]
    fn object_locations_follow_position_and_facing() {
        let mut world = test_world();
        let area = area(&mut world);
        let pc = world.create_fake_pc();
        world.object_mut(pc).unwrap().area = Some(area);
        call(
            &mut world,
            "SetPosition",
            vec![Variable::Object(pc), Variable::Vector([1.0, 1.0, 1.0])],
        );
        world.face_direction(pc, facing::script_direction(45.0, true));

        let here = call(&mut world, "GetLocation", vec![Variable::Object(pc)]);
        let l = location(&here);
        assert_eq!(l.area, area);
        assert_eq!(l.position, [1.0, 1.0, 1.0]);
        assert!(near(facing::script_angle(l.orientation, true), 45.0));

        let target = call(
            &mut world,
            "Location",
            vec![
                Variable::Object(area),
                Variable::Vector([7.0, 8.0, 9.0]),
                Variable::Float(10.0),
            ],
        );
        call(
            &mut world,
            "SetLocation",
            vec![Variable::Object(pc), target],
        );
        assert_eq!(
            vector(call(&mut world, "GetPosition", vec![Variable::Object(pc)])),
            [7.0, 8.0, 9.0]
        );
        assert!(near(script_facing(&world, pc, true).unwrap(), 10.0));

        let nothing = call(
            &mut world,
            "GetLocation",
            vec![Variable::Object(ObjectId::INVALID)],
        );
        assert!(matches!(nothing, Variable::EngineType(None)));
    }

    #[test]
    fn distance_between_locations_needs_one_area() {
        let mut world = test_world();
        let a = area(&mut world);
        let b = area(&mut world);
        let at = |world: &mut World, area: ObjectId, p: [f32; 3]| {
            call(
                world,
                "Location",
                vec![
                    Variable::Object(area),
                    Variable::Vector(p),
                    Variable::Float(0.0),
                ],
            )
        };
        let origin = at(&mut world, a, [0.0; 3]);
        let far = at(&mut world, a, [3.0, 4.0, 0.0]);
        let elsewhere = at(&mut world, b, [3.0, 4.0, 0.0]);
        assert!(near(
            float(call(
                &mut world,
                "GetDistanceBetweenLocations",
                vec![origin.clone(), far]
            )),
            5.0
        ));
        assert_eq!(
            float(call(
                &mut world,
                "GetDistanceBetweenLocations",
                vec![origin, elsewhere]
            )),
            -1.0
        );
    }

    #[test]
    fn nearest_object_to_a_location_is_sorted_and_limited_to_its_area() {
        let mut world = test_world();
        let a = area(&mut world);
        let b = area(&mut world);
        let creature = |world: &mut World, area: ObjectId, x: f32| {
            let mut o = Object::new(object_type::CREATURE, "n");
            o.position = [x, 0.0, 0.0];
            o.area = Some(area);
            world.insert(o)
        };
        let far = creature(&mut world, a, 10.0);
        let near_one = creature(&mut world, a, 1.0);
        let middle = creature(&mut world, a, 5.0);
        let other = creature(&mut world, b, 0.5);

        let origin = call(
            &mut world,
            "Location",
            vec![
                Variable::Object(a),
                Variable::Vector([0.0; 3]),
                Variable::Float(0.0),
            ],
        );
        let ids = |world: &mut World, count: i32| {
            members(call(
                world,
                "GetNearestObjectToLocation",
                vec![
                    origin.clone(),
                    Variable::Int(object_type::CREATURE as i32),
                    Variable::Int(count),
                ],
            ))
        };
        assert_eq!(ids(&mut world, 2), vec![near_one, middle]);
        assert_eq!(ids(&mut world, 10), vec![near_one, middle, far]);
        assert!(!ids(&mut world, 10).contains(&other));
        // A count below 1 is raised to 1 (handler 0x671510).
        assert_eq!(ids(&mut world, 0), vec![near_one]);
    }

    #[test]
    fn a_placeable_becomes_usable_when_a_script_makes_it_interactive() {
        // The Proving gate's door is Useable 0 in the Commons; the gate's plot makes it interactive after the guard.
        let mut world = test_world();
        let door = world.insert(Object::new(object_type::PLACEABLE, "door"));
        world.object_mut(door).expect("door").usable = false;
        let p = Variable::Object(door);
        assert_eq!(
            int(call(&mut world, "GetObjectInteractive", vec![p.clone()])),
            0
        );
        call(
            &mut world,
            "SetObjectInteractive",
            vec![p.clone(), Variable::Int(1)],
        );
        assert_eq!(
            int(call(&mut world, "GetObjectInteractive", vec![p.clone()])),
            1
        );
        assert!(world.object(door).expect("door").usable);
        call(
            &mut world,
            "SetObjectInteractive",
            vec![p.clone(), Variable::Int(0)],
        );
        assert_eq!(int(call(&mut world, "GetObjectInteractive", vec![p])), 0);
        assert!(!world.object(door).expect("door").usable);
    }

    #[test]
    fn set_tag_registers_the_object_again_as_the_newest_with_that_tag() {
        let mut world = test_world();
        let a = world.insert(Object::new(object_type::PLACEABLE, "x"));
        let b = world.insert(Object::new(object_type::PLACEABLE, "y"));
        let c = world.insert(Object::new(object_type::PLACEABLE, "x"));
        let by_tag = |world: &mut World, tag: &str, nth: i32| {
            object(call(
                world,
                "GetObjectByTag",
                vec![Variable::String(tag.into()), Variable::Int(nth)],
            ))
        };
        call(
            &mut world,
            "SetTag",
            vec![Variable::Object(b), Variable::String("x".into())],
        );
        assert_eq!(
            text(call(&mut world, "GetTag", vec![Variable::Object(b)])),
            "x"
        );
        // Newest registration first: b was registered under "x" last (0x602650).
        assert_eq!(by_tag(&mut world, "x", 0), b);
        assert_eq!(by_tag(&mut world, "x", 1), c);
        assert_eq!(by_tag(&mut world, "x", 2), a);
        assert_eq!(by_tag(&mut world, "y", 0), ObjectId::INVALID);
    }

    #[test]
    fn team_and_flags_default_then_follow_the_script() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let p = Variable::Object(pc);
        assert_eq!(int(call(&mut world, "GetTeamId", vec![p.clone()])), -1);
        call(&mut world, "SetTeamId", vec![p.clone(), Variable::Int(3)]);
        assert_eq!(int(call(&mut world, "GetTeamId", vec![p.clone()])), 3);

        assert_eq!(int(call(&mut world, "IsPlot", vec![p.clone()])), 0);
        call(&mut world, "SetPlot", vec![p.clone(), Variable::Int(1)]);
        assert_eq!(int(call(&mut world, "IsPlot", vec![p.clone()])), 1);
        call(&mut world, "SetPlot", vec![p.clone(), Variable::Int(0)]);
        assert_eq!(int(call(&mut world, "IsPlot", vec![p.clone()])), 0);

        assert_eq!(int(call(&mut world, "IsImmortal", vec![p.clone()])), 0);
        call(
            &mut world,
            "Engine_SetImmortal",
            vec![p.clone(), Variable::Int(1)],
        );
        assert_eq!(int(call(&mut world, "IsImmortal", vec![p.clone()])), 1);

        assert_eq!(int(call(&mut world, "IsDestroyable", vec![p.clone()])), 0);
        call(
            &mut world,
            "SetDestroyable",
            vec![p.clone(), Variable::Int(1)],
        );
        assert_eq!(int(call(&mut world, "IsDestroyable", vec![p.clone()])), 1);

        assert_eq!(
            int(call(&mut world, "GetObjectInteractive", vec![p.clone()])),
            1
        );
        call(
            &mut world,
            "SetObjectInteractive",
            vec![p.clone(), Variable::Int(0)],
        );
        assert_eq!(int(call(&mut world, "GetObjectInteractive", vec![p])), 0);

        // Invalid objects are never an error.
        let invalid = Variable::Object(ObjectId::INVALID);
        call(
            &mut world,
            "SetPlot",
            vec![invalid.clone(), Variable::Int(1)],
        );
        assert_eq!(int(call(&mut world, "IsPlot", vec![invalid.clone()])), 0);
        assert_eq!(int(call(&mut world, "GetTeamId", vec![invalid])), -1);
    }

    #[test]
    fn the_heros_gender_is_the_one_the_save_holds_not_its_template() {
        // The hero's template (`default_player`) is male; a loaded save's hero is female (`hero_look`).
        // The scripts ask GetCreatureGender, so the hero must answer the save's gender (pass 415: Leliana's
        // romance flag 257 needs a female hero, and the port answered 1 for every save).
        let mut world = test_world();
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world.hero_look.gender = Some(2);
        let p = Variable::Object(pc);
        assert_eq!(
            int(call(&mut world, "GetCreatureGender", vec![p])),
            2,
            "the hero's gender comes from the save"
        );
        let other = world.create_fake_pc();
        assert_eq!(
            int(call(
                &mut world,
                "GetCreatureGender",
                vec![Variable::Object(other)]
            )),
            0,
            "a creature that is not the hero keeps its own answer"
        );
    }

    #[test]
    fn creature_fields_without_a_blueprint_use_defaults() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let p = Variable::Object(pc);
        assert_eq!(
            int(call(&mut world, "GetCreatureGender", vec![p.clone()])),
            0
        );
        assert_eq!(int(call(&mut world, "GetCreatureRank", vec![p.clone()])), 0);
        assert_eq!(
            int(call(
                &mut world,
                "GetCreatureTreasureCategory",
                vec![p.clone()]
            )),
            0
        );
        assert_eq!(
            int(call(&mut world, "GetCanDiePermanently", vec![p.clone()])),
            1
        );

        assert_eq!(
            int(call(&mut world, "GetCreatureRacialType", vec![p.clone()])),
            0
        );
        call(
            &mut world,
            "SetCreatureRacialType",
            vec![p.clone(), Variable::Int(4)],
        );
        assert_eq!(int(call(&mut world, "GetCreatureRacialType", vec![p])), 4);
    }

    #[test]
    fn a_pending_placeable_action_is_read_and_cleared_on_placeables_only() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let p = world.insert(Object::new(object_type::PLACEABLE, "p"));
        let action = |world: &mut World, id: ObjectId| {
            int(call(
                world,
                "GetPlaceableAction",
                vec![Variable::Object(id)],
            ))
        };
        assert_eq!(action(&mut world, p), 0);
        world.game.set_int(p, PLACEABLE_ACTION, 5);
        world.game.set_int(pc, PLACEABLE_ACTION, 5);
        assert_eq!(action(&mut world, p), 5);
        assert_eq!(
            action(&mut world, pc),
            0,
            "a creature has no placeable action"
        );
        call(
            &mut world,
            "SetPlaceableActionResult",
            vec![
                Variable::Object(p),
                Variable::Int(5),
                Variable::Int(1),
                Variable::Int(0),
            ],
        );
        assert_eq!(action(&mut world, p), 0, "the result clears the action");
    }

    #[test]
    fn the_combatant_type_is_zero_for_a_creature_without_a_blueprint_and_for_others() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let p = world.insert(Object::new(object_type::PLACEABLE, "p"));
        for id in [pc, p] {
            assert_eq!(
                int(call(
                    &mut world,
                    "GetCombatantType",
                    vec![Variable::Object(id)]
                )),
                0
            );
        }
    }

    #[test]
    fn placeable_state_is_set_on_placeables_only() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let p = world.insert(Object::new(object_type::PLACEABLE, "p"));
        let state = |world: &mut World, id: ObjectId| {
            int(call(world, "GetPlaceableState", vec![Variable::Object(id)]))
        };
        assert_eq!(state(&mut world, p), 0);
        call(
            &mut world,
            "SetPlaceableState",
            vec![Variable::Object(p), Variable::Int(3)],
        );
        assert_eq!(state(&mut world, p), 3);
        call(
            &mut world,
            "SetPlaceableState",
            vec![Variable::Object(pc), Variable::Int(3)],
        );
        assert_eq!(state(&mut world, pc), -1);

        let pv = Variable::Object(p);
        assert_eq!(
            text(call(&mut world, "GetPlaceableKeyTag", vec![pv.clone()])),
            ""
        );
        assert_eq!(
            text(call(&mut world, "GetPlaceablePopupText", vec![pv.clone()])),
            ""
        );
        assert_eq!(
            int(call(
                &mut world,
                "GetPlaceableKeyRequired",
                vec![pv.clone()]
            )),
            0
        );
        assert_eq!(
            int(call(&mut world, "GetTrapDisarmDifficulty", vec![pv])),
            0
        );
        // A creature has no placeable fields.
        assert_eq!(
            int(call(
                &mut world,
                "GetPlaceablePickLockLevel",
                vec![Variable::Object(pc)]
            )),
            0
        );
    }

    #[test]
    fn unregistered_routines_are_listed() {
        // Prints the table entries with no routine, for the coverage report:
        // cargo test -p dragonage unregistered -- --ignored --nocapture
        let mut world = test_world();
        let host = DaHost::dao(&mut world);
        let (done, total) = host.coverage();
        eprintln!("coverage {done}/{total}");
        for name in host.unregistered() {
            eprintln!("{name}");
        }
    }

    #[test]
    fn a_script_sets_the_creature_rank() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        call(
            &mut world,
            "SetCreatureRank",
            vec![Variable::Object(pc), Variable::Int(3)],
        );
        assert_eq!(
            int(call(
                &mut world,
                "GetCreatureRank",
                vec![Variable::Object(pc)]
            )),
            3
        );
        call(
            &mut world,
            "SetCreatureRank",
            vec![Variable::Object(ObjectId::INVALID), Variable::Int(9)],
        );
        assert_eq!(
            int(call(
                &mut world,
                "GetCreatureRank",
                vec![Variable::Object(pc)]
            )),
            3
        );
    }
    #[test]
    fn has_conversation_is_false_without_a_blueprint_conversation() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        assert_eq!(
            int(call(
                &mut world,
                "HasConversation",
                vec![Variable::Object(pc)]
            )),
            0
        );
        assert_eq!(
            int(call(
                &mut world,
                "HasConversation",
                vec![Variable::Object(ObjectId::INVALID)]
            )),
            0
        );
    }
}

#[cfg(test)]
mod stored_state_tests {
    use super::stored_state;

    /// Seeded: the applier keeps a state its table has a row for, and stores 0 for any other,
    /// negative ones included (a four-row door: SetPlaceableState(obj, 4) closes it to Closed_Unlocked).
    #[test]
    fn a_state_past_the_table_is_stored_as_zero() {
        assert_eq!(stored_state(2, Some(4)), 2, "Open is a row");
        assert_eq!(stored_state(3, Some(4)), 3, "the last row");
        assert_eq!(stored_state(4, Some(4)), 0, "past the rows: 0");
        assert_eq!(stored_state(-1, Some(4)), 0, "negative: 0");
        assert_eq!(stored_state(4, None), 4, "no state table: as given");
    }
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;
    use aurora::filetype;
    use aurora::gff3::Gff3;

    use super::*;
    use crate::script::host::testing::invoke;
    use crate::world::Object;

    /// The first resource of `ext` whose blueprint has a true (nonzero) `label`.
    fn first_with(
        names: &[(String, u16)],
        rm: &aurora::resman::ResMan,
        ext: &str,
        label: &str,
    ) -> Option<String> {
        let ty = filetype::from_extension(ext)?;
        names
            .iter()
            .filter(|(_, t)| *t == ty)
            .find_map(|(name, _)| {
                let data = rm.get(name, ty).ok()?;
                let gff = Gff3::parse(&data).ok()?;
                let top = gff.top();
                let set = top.get_uint(label).ok().flatten().unwrap_or(0) != 0
                    || top.get_sint(label).ok().flatten().unwrap_or(0) != 0;
                set.then(|| name.clone())
            })
    }

    /// Real blueprints: a creature with `Plot` set reports IsPlot, and a placeable with
    /// `KeyRequired` set reports its key.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn blueprint_fields_are_read_from_the_install() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let creature = first_with(&names, &rm, "utc", "Plot").expect("a plot creature");
        let placeable = first_with(&names, &rm, "utp", "KeyRequired").expect("a keyed placeable");

        let mut world = World::new(Arc::new(rm));
        let mut c = Object::new(object_type::CREATURE, "c");
        c.resref = creature.clone();
        let c = world.insert(c);
        let mut p = Object::new(object_type::PLACEABLE, "p");
        p.resref = placeable.clone();
        let p = world.insert(p);

        let mut host = DaHost::dao(&mut world);
        let run = |host: &mut DaHost<'_>, name: &str, id: ObjectId| {
            invoke(host, name, vec![Variable::Object(id)])
        };
        assert_eq!(run(&mut host, "IsPlot", c), Variable::Int(1), "{creature}");
        assert_eq!(run(&mut host, "IsPlot", p), Variable::Int(1), "{placeable}");
        assert_eq!(
            run(&mut host, "GetPlaceableKeyRequired", p),
            Variable::Int(1),
            "{placeable}"
        );
        let key = run(&mut host, "GetPlaceableKeyTag", p);
        assert!(
            matches!(&key, Variable::String(s) if !s.is_empty()),
            "{key:?}"
        );
    }
}
