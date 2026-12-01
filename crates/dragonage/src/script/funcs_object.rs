//! Object routines from `src/engines/dragonage/script/functions_object.cpp`: local variables,
//! tags, names, positions, the current area, and object searches.
//!
//! `GetNearestObject` applies the alive, perceived and Active filters of the engine's candidate test (0x67fec0); the
//! by-tag searches here do not test them (a tag filter skips the Active test in the engine, and the alive and perceived
//! flags are not read by the tag variants).

use std::cmp::Ordering;

use nwscript::{new_array, Error, FunctionContext, ObjectId, Variable};

use super::host::{DaHost, WorldRoutineFn};
use crate::world::World;
use crate::world_map::load_primary_for_scripts;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("IsObjectValid", is_object_valid),
    ("GetObjectType", get_object_type),
    ("GetTag", get_tag),
    ("GetResRef", get_resref),
    ("GetName", get_name),
    ("SetName", set_name),
    ("GetArea", get_area),
    ("GetPosition", get_position),
    ("SetPosition", set_position),
    ("GetDistanceBetween", get_distance_between),
    ("GetObjectActive", get_object_active),
    ("SetObjectActive", set_object_active),
    ("GetObjectByTag", get_object_by_tag),
    ("GetNearestObject", get_nearest_object),
    ("GetNearestObjectByTag", get_nearest_object_by_tag),
    ("GetObjectsInArea", get_objects_in_area),
    ("UT_GetNearestObjectByTag", ut_get_nearest_object_by_tag),
    ("GetLocalInt", get_local_int),
    ("SetLocalInt", set_local_int),
    ("GetLocalFloat", get_local_float),
    ("SetLocalFloat", set_local_float),
    ("GetLocalString", get_local_string),
    ("SetLocalString", set_local_string),
    ("GetLocalResource", get_local_resource),
    ("SetLocalResource", set_local_resource),
    ("GetLocalObject", get_local_object),
    ("SetLocalObject", set_local_object),
    ("GetLocalLocation", get_local_location),
    ("SetLocalLocation", set_local_location),
    ("GetLocalPlayer", get_local_player),
    ("SetLocalPlayer", set_local_player),
    ("GetLocalEvent", get_local_event),
    ("SetLocalEvent", set_local_event),
    ("GetLocalCommand", get_local_command),
    ("SetLocalCommand", set_local_command),
    ("GetLocalEffect", get_local_effect),
    ("SetLocalEffect", set_local_effect),
    ("GetLocalItemProperty", get_local_item_property),
    ("SetLocalItemProperty", set_local_item_property),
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

/// The object in parameter `n`, if it exists. Invalid and removed objects give None, as
/// `Functions::getParamObject` gives null for them.
pub(crate) fn object_param(world: &World, ctx: &FunctionContext<'_>, n: usize) -> Option<ObjectId> {
    let id = ctx.params.get(n)?.as_object().ok()?;
    world.contains(id).then_some(id)
}

/// Whether `id` is in the area the nearest-object worker searches for `target` (0x6849c0 walks the list of the
/// target's area, 0x695180, for GetNearestObject, GetNearestObjectByTag, GetNearestObjectByHostility and
/// GetNearestObjectByGroup alike; pass 466). A target with no area (a bare test world) is not scoped. The hero and the
/// followers belong to no area in the port ("so it stays when the party changes area", `add_follower`), but the exe has
/// them in the list of the area they stand in, so a party member counts as being in the area being played (pass 680:
/// the Broodmother's tentacles, searching with `perceived` 0, never saw the party and went 400 m for a Legion dwarf).
pub(crate) fn in_search_area(world: &World, target: ObjectId, id: ObjectId) -> bool {
    let party = world.party_members();
    let area_of = |id: ObjectId| {
        world
            .object(id)
            .and_then(|o| o.area)
            .or_else(|| party.contains(&id).then(|| world.current_area()).flatten())
    };
    match area_of(target) {
        None => true,
        area => area_of(id) == area,
    }
}

/// An array of objects, as the nearest-object searches return them.
pub(crate) fn object_array(ids: Vec<ObjectId>) -> Variable {
    let array = new_array();
    array
        .borrow_mut()
        .extend(ids.into_iter().map(Variable::Object));
    Variable::Array(array)
}

/// The squared straight-line distance over x, y and z. DA:O sorts by this: the comparison in
/// the nearest-object worker (`FUN_006849c0`) uses the dot product of the difference vector with
/// itself (`FUN_008d8b60`). The C++ port used the Manhattan distance, which orders differently.
fn squared_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

/// Up to `count` of the objects in `pool` that match `type_mask`, nearest to `target` first.
/// `target` itself is never in the result unless `include_self` puts it first. Ties keep the
/// pool's order, as the C++ stable list sort does.
fn nearest(
    world: &World,
    target: ObjectId,
    pool: impl Iterator<Item = ObjectId>,
    type_mask: u32,
    count: usize,
    include_self: bool,
) -> Vec<ObjectId> {
    if count == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut left = count;
    if include_self {
        out.push(target);
        left -= 1;
    }
    if left == 0 {
        return out;
    }

    let origin = world.object(target).map_or([0.0; 3], |o| o.position);
    let mut candidates: Vec<(f32, ObjectId)> = pool
        .filter(|&id| id != target)
        .filter_map(|id| {
            let object = world.object(id)?;
            (object.object_type & type_mask != 0)
                .then(|| (squared_distance(origin, object.position), id))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
    out.extend(candidates.into_iter().take(left).map(|(_, id)| id));
    out
}

fn is_object_valid(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // A world-map pin or map is an object to the scripts (`GetObjectByTag` names it) and not an object of the world:
    // `sp_module_travel`'s event 1005 tests each pin it is to activate with IsObjectValid, so a pin of the map is valid
    let handle = ctx.params.first().and_then(|v| v.as_object().ok());
    let map_object = handle.is_some_and(|id| {
        crate::world_map::map_tag_of_handle(id).is_some()
            || crate::world_map::pin_index_of_handle(id)
                .is_some_and(|index| world.script.ui.world_map.pin_at(index).is_some())
    });
    ctx.ret = Variable::Int((map_object || object_param(world, ctx, 0).is_some()) as i32);
    Ok(())
}

fn get_object_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ty = object_param(world, ctx, 0)
        .and_then(|id| world.object(id))
        .map_or(0, |o| o.object_type as i32);
    ctx.ret = Variable::Int(ty);
    Ok(())
}

fn get_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[0].as_object()?;
    let tag = if let Some(object) = world.object(id) {
        object.tag.clone()
    } else if let Some(tag) = crate::world_map::map_tag_of_handle(id) {
        tag.to_owned()
    } else {
        crate::world_map::pin_index_of_handle(id)
            .and_then(|index| world.ui().world_map.pin_at(index))
            .map_or_else(String::new, |pin| pin.tag.clone())
    };
    ctx.ret = Variable::String(tag);
    Ok(())
}

fn get_resref(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let resref = object_param(world, ctx, 0)
        .map_or_else(String::new, |id| world.saved_resource_name(id).to_owned());
    ctx.ret = Variable::String(resref);
    Ok(())
}

fn get_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = match object_param(world, ctx, 0) {
        Some(id) if world.object(id).is_some() => world.object_name_text(id),
        _ => String::new(),
    };
    ctx.ret = Variable::String(name);
    Ok(())
}

fn set_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let name = ctx.params[1].as_str()?.to_string();
    if let Some(object) = world.object_mut(id) {
        object.name = name;
    }
    Ok(())
}

fn get_area(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // Handler 0x655000 answers the area id stored at object+0x254, -1 for no object. The port
    // uses the area the object was loaded with, else the area being played.
    let area = match object_param(world, ctx, 0).and_then(|id| world.object(id)) {
        Some(o) => o
            .area
            .or_else(|| world.current_area())
            .unwrap_or(ObjectId::INVALID),
        None => ObjectId::INVALID,
    };
    ctx.ret = Variable::Object(area);
    Ok(())
}

fn get_position(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let position = object_param(world, ctx, 0)
        .and_then(|id| world.object(id))
        .map_or([0.0; 3], |o| o.position);
    ctx.ret = Variable::Vector(position);
    Ok(())
}

/// The radius, in metres, of the search that places a creature (0x73e370 is called with 5.0, the constant at 0xae7308).
const PLACEMENT_RADIUS: f32 = 5.0;

/// `SetPosition(object, position, flag)` (0x6554b0). A creature with the flag set (the default) is placed by the
/// engine's search (0x73e370): a point it may stand on is taken, else the nearest standable cell within
/// [`PLACEMENT_RADIUS`]; with none the creature does not move. Anything else is written as given.
fn set_position(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let position = ctx.params[1].as_vector()?;
    let placed = ctx.params[2].as_int()? != 0 && world.object(id).is_some_and(is_creature);
    let target = if placed {
        place_creature(world, position)
    } else {
        Some(position)
    };
    if let (Some(target), Some(object)) = (target, world.object_mut(id)) {
        object.position = target;
    }
    Ok(())
}

fn is_creature(object: &crate::world::Object) -> bool {
    object.object_type & crate::world::object_type::CREATURE != 0
}

/// The point a creature placed at `point` stands on: the point itself when the navmesh has it walkable, else the walkable
/// cell centre the navmesh's ring search finds first (`nearest_safe_point`, ring by ring, not the closest one) when it is
/// within [`PLACEMENT_RADIUS`] (planar), else None. Without a navmesh the point is taken as given.
fn place_creature(world: &mut World, point: [f32; 3]) -> Option<[f32; 3]> {
    match world.point_is_walkable(point) {
        None | Some(true) => Some(point),
        Some(false) => world.nearest_safe_point(point).filter(|found| {
            let dx = found[0] - point[0];
            let dy = found[1] - point[1];
            (dx * dx + dy * dy).sqrt() <= PLACEMENT_RADIUS
        }),
    }
}

fn get_distance_between(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let distance = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(a), Some(b)) => {
            let pa = world.object(a).map_or([0.0; 3], |o| o.position);
            let pb = world.object(b).map_or([0.0; 3], |o| o.position);
            (0..3).map(|i| (pa[i] - pb[i]).powi(2)).sum::<f32>().sqrt()
        }
        _ => -1.0,
    };
    ctx.ret = Variable::Float(distance);
    Ok(())
}

fn get_object_active(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let active = object_param(world, ctx, 0)
        .and_then(|id| world.object(id))
        .is_some_and(|o| o.active);
    ctx.ret = Variable::Int(active as i32);
    Ok(())
}

fn set_object_active(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let active = ctx.params[1].as_int()? != 0;
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        let resref = world
            .object(id)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        eprintln!("[spawn] SetObjectActive {id:?} {resref} -> {active}");
    }
    let changed = world.object(id).is_some_and(|o| o.active != active);
    let animation = ctx.params.get(2).map_or(Ok(0), Variable::as_int)?;
    let vfx = ctx.params.get(3).map_or(Ok(0), Variable::as_int)?;
    set_active(world, id, active);
    if changed {
        // Handler 0x6618b0 starts the supplied animation on a transition and uses its
        // duration to hold the actor's commands. A repeated request plays nothing.
        world.start_activity_animation(id, animation, vfx);
    }
    if active {
        world.stage_pool_member(id, ctx.caller);
    }
    Ok(())
}

/// The effect of `SetObjectActive(id, active)` on the object: its Active flag (a creature's static flag is its
/// inverse), an inactive placeable stops blocking the walk, and a companion activated in a camp joins the camp area.
/// The picker's submit uses it too: a companion the plot sent out (SetObjectActive 0) comes back active when it joins.
pub(crate) fn set_active(world: &mut World, id: ObjectId, active: bool) {
    if let Some(object) = world.object_mut(id) {
        object.active = active;
        if object.object_type & crate::world::object_type::CREATURE != 0 {
            object.static_creature = !active;
        }
    }
    // An inactive placeable stops blocking the walk (see `World::box_blocks`)
    world.apply_placeable_box(id);
    // Activating a companion that has no area in a camp puts it in the camp (see `World::join_camp_area`)
    if active {
        world.join_camp_area(id);
    }
}

fn get_object_by_tag(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // Handler 0x6597e0 (lookup 0x5ff450): the tag is cut to 64 characters, found in the sorted tag
    // table (case sensitive) and the nth entry from the first one is taken; an entry that does not
    // carry the tag, which includes any negative index, gives OBJECT_INVALID.
    let tag: String = ctx.params[0].as_str()?.chars().take(64).collect();
    let nth = usize::try_from(ctx.params[1].as_int()?).ok();
    let found = match nth {
        // Registering an object inserts it before the entries with the same tag (0x602650 inserts
        // at the lower bound), so index 0 is the newest object with the tag.
        Some(nth) if !tag.is_empty() => world
            .objects_with_tag(&tag)
            .iter()
            .rev()
            .nth(nth)
            .copied()
            .unwrap_or(ObjectId::INVALID),
        _ => ObjectId::INVALID,
    };
    // A sound object (an entry of the area's `SoundList`) is named by its tag too; `PlaySoundObject` and
    // `StopSoundObject` take its handle (see `World::sound_object_handle`).
    let found = match world.sound_object_handle(&tag) {
        Some(handle) if found == ObjectId::INVALID && nth == Some(0) => handle,
        _ => found,
    };
    // A world-map pin is named by its tag too: with no object of the tag, the first lookup gives the pin's handle
    // (SetWorldMapLocationStatus takes the pin from it, see world_map::pin_handle).
    let found = if found == ObjectId::INVALID
        && nth == Some(0)
        && tag.to_ascii_lowercase().starts_with("wml_")
    {
        let resources = world.resources.clone();
        load_primary_for_scripts(&mut world.script.ui.world_map, &resources);
        world.script.ui.world_map.script_pin(&tag).unwrap_or(found)
    } else if found == ObjectId::INVALID && nth == Some(0) {
        // A world map the scripts name by its tag (`underground_map`, `wide_open_world`): its handle, which
        // SetWorldMapPrimary takes (see `crate::world_map::map_handle`)
        crate::world_map::map_handle(&tag).unwrap_or(found)
    } else {
        found
    };
    ctx.ret = Variable::Object(found);
    Ok(())
}

/// `GetNearestObject(target, type, count, alive, perceived, includeSelf)` (handler 0x671510, id 433, the worker 0x6849c0
/// with group -1): up to `count` objects of the type mask nearest to `target`. Every candidate goes through 0x67fec0:
/// the object's Active byte first (`GetObjectActive`; an inactive object is never a result, since no tag filter is
/// given here), then the type, then `alive` (health above zero) and `perceived` (in the target's perceived set). The
/// target goes first only when `includeSelf` is set and it passes the same tests.
fn get_nearest_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ids = match object_param(world, ctx, 0) {
        Some(target) => {
            let type_mask = ctx.params[1].as_int()? as u32;
            let count = ctx.params[2].as_int()?.max(1) as usize; // a count below 1 is raised to 1 (0x6716a7)
            let alive = ctx.params[3].as_int()? != 0;
            let perceived = ctx.params[4].as_int()? != 0;
            let passes = |world: &World, id: ObjectId| {
                world.object(id).is_some_and(|o| o.active)
                    && (!alive || !super::funcs_group::object_is_dead(world, id))
                    && (!perceived || world.ai.perceives(target, id))
            };
            let include_self = ctx.params[5].as_int()? != 0
                && world
                    .object(target)
                    .is_some_and(|o| o.object_type & type_mask != 0)
                && passes(world, target);
            let pool: Vec<ObjectId> = world
                .objects_in_order()
                .into_iter()
                .filter(|&id| in_search_area(world, target, id) && passes(world, id))
                .collect();
            nearest(
                world,
                target,
                pool.into_iter(),
                type_mask,
                count,
                include_self,
            )
        }
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

fn get_nearest_object_by_tag(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let ids = match object_param(world, ctx, 0) {
        Some(target) => {
            let tag = ctx.params[1].as_str()?.to_string();
            let type_mask = ctx.params[2].as_int()? as u32;
            // nCount below 1 is raised to 1 (`if (local_a4 < 1) local_a4 = 1`).
            let count = ctx.params[3].as_int()?.max(1) as usize;
            // The target is put first only when it passes the same type and tag filter as
            // the candidates (`FUN_006849c0` tests it with `FUN_0067fec0` before inserting).
            let wanted = ctx.params[6].as_int()? != 0
                && world
                    .object(target)
                    .is_some_and(|o| o.tag == tag && o.object_type & type_mask != 0);
            if tag.is_empty() {
                Vec::new()
            } else {
                let pool: Vec<ObjectId> = world
                    .objects_with_tag(&tag)
                    .iter()
                    .copied()
                    .filter(|&id| in_search_area(world, target, id))
                    .collect();
                nearest(world, target, pool.into_iter(), type_mask, count, wanted)
            }
        }
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

/// The objects loaded with the area in parameter 0, in creation order. A non-empty tag in
/// parameter 1 keeps only the objects with that tag.
fn get_objects_in_area(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let tag = ctx.params[1].as_str()?.to_string();
    let ids = match object_param(world, ctx, 0) {
        Some(area) => world
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.area == Some(area) && (tag.is_empty() || o.tag == tag))
            })
            .collect(),
        None => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

fn ut_get_nearest_object_by_tag(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let mut found = ObjectId::INVALID;
    if let Some(target) = object_param(world, ctx, 0) {
        let tag = ctx.params[1].as_str()?.to_string();
        let include_self = ctx.params[2].as_int()? != 0;
        if !tag.is_empty() {
            if include_self && world.object(target).is_some_and(|o| o.tag == tag) {
                found = target;
            } else {
                let pool: Vec<ObjectId> = world.objects_with_tag(&tag).to_vec();
                let nearest_one = nearest(world, target, pool.into_iter(), u32::MAX, 1, false);
                found = nearest_one.first().copied().unwrap_or(ObjectId::INVALID);
            }
        }
    }
    ctx.ret = Variable::Object(found);
    Ok(())
}

// Local variables. Verified against DAOrigins.exe (handlers 0x655fa0 to 0x657c40): the lookup
// takes the variable container of the object (the one at +0x260 for type 4 objects, +0x394 for
// type 3, else the one in the object's data component at +0x2e0), interns the name (the hash is a
// CRC of the UTF-16 text and the comparison is case sensitive) and searches the record array of
// the variable's own type (`FUN_00702d50(container, type)`), so a local int and a local string
// of the same name are different variables. A missing variable answers the type's zero value
// (0, 0.0, "", OBJECT_INVALID, a null engine value) and writes a log line; a setter creates the
// record. An invalid object, or one without a container, reads the zero value and ignores sets.

/// The record array of each local variable type (the second argument of `FUN_00702d50`).
pub mod slot {
    pub const INT: u8 = 1;
    pub const FLOAT: u8 = 2;
    pub const STRING: u8 = 3;
    pub const OBJECT: u8 = 4;
    pub const LOCATION: u8 = 5;
    pub const PLAYER: u8 = 6;
    pub const EVENT: u8 = 7;
    pub const COMMAND: u8 = 8;
    pub const EFFECT: u8 = 9;
    pub const ITEM_PROPERTY: u8 = 10;
    pub const RESOURCE: u8 = 12;
}

/// The object's local variable named by parameter 1 in `slot`, if the object exists and the
/// variable is set.
fn local<'w>(world: &'w World, ctx: &FunctionContext<'_>, slot: u8) -> Option<&'w Variable> {
    let object = object_param(world, ctx, 0)?;
    let name = ctx.params.get(1)?.as_str().ok()?;
    let value = world.object(object)?.vars.get_in(slot, name);
    if std::env::var_os("DAO_PLOT_LOG").is_some() && is_army_local(name) {
        eprintln!(
            "[local] get {name} on {object:?} ({}) slot {slot} -> {value:?}",
            world.object(object).map_or("", |o| o.resref.as_str())
        );
    }
    value
}

/// The locals the army system reads and writes (traced with DAO_PLOT_LOG): `CLIMAX_ARMY_*` and the `AREA_COUNTER_*` counters.
fn is_army_local(name: &str) -> bool {
    name.starts_with("CLIMAX_ARMY")
        || name.starts_with("AREA_COUNTER")
        || name.starts_with("PLC_COUNTER")
        || name.starts_with("CREATURE_COUNTER")
}

/// The module's string local `name` ("" when it is not set): the port's own use of a script's module local,
/// as the camp travel reads `WORLD_MAP_STORED_PRE_CAMP_AREA` (see `origins_engine::play`).
pub fn module_string_local(world: &World, name: &str) -> String {
    world
        .module()
        .and_then(|module| world.object(module))
        .and_then(|module| module.vars.get_in(slot::STRING, name))
        .and_then(|value| value.as_str().ok().map(str::to_string))
        .unwrap_or_default()
}

/// Set the module's string local `name` to `value`, as a script's `SetLocalString` on the module does.
pub fn set_module_string_local(world: &mut World, name: &str, value: &str) {
    if let Some(module) = world.module() {
        if let Some(object) = world.object_mut(module) {
            object
                .vars
                .set_in(slot::STRING, name, Variable::String(value.into()));
        }
    }
}

/// The module's int local `name` (None when it is not set).
pub fn module_int_local(world: &World, name: &str) -> Option<i32> {
    let value = world
        .object(world.module()?)?
        .vars
        .get_in(slot::INT, name)?;
    match value {
        Variable::Int(v) => Some(*v),
        _ => None,
    }
}

/// Set the module's int local `name` to `value`, as a script's `SetLocalInt` on the module does (a debug op uses it to
/// put a run back at a module state a save has left, e.g. `ALISTAIR_FRIEND_TRACK` 0).
pub fn set_module_int_local(world: &mut World, name: &str, value: i32) {
    if let Some(module) = world.module() {
        if let Some(object) = world.object_mut(module) {
            object.vars.set_in(slot::INT, name, Variable::Int(value));
        }
    }
}

/// Set int local `name` of every object tagged `tag` (a debug op: `play setlocal`); the count of objects.
pub fn set_object_int_local(world: &mut World, tag: &str, name: &str, value: i32) -> usize {
    let ids = world.objects_with_tag(tag).to_vec();
    for &id in &ids {
        if let Some(object) = world.object_mut(id) {
            object.vars.set_in(slot::INT, name, Variable::Int(value));
        }
    }
    ids.len()
}

/// The module's object local `name` (None when it is not set): the port's own use of a script's module local, as the
/// world map's trip origin reads `WORLD_MAP_CURRENT_LOCATION` (see `origins_engine::play`).
pub fn module_object_local(world: &World, name: &str) -> Option<ObjectId> {
    let module = world.module()?;
    world
        .object(module)?
        .vars
        .get_in(slot::OBJECT, name)
        .and_then(|value| match value {
            Variable::Object(id) => Some(*id),
            _ => None,
        })
}

/// Set the local variable named by parameter 1 in `slot` on the object in parameter 0.
fn set_local(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    slot: u8,
    value: Variable,
) -> Result<(), Error> {
    let Some(object) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let name = ctx.params[1].as_str()?;
    if std::env::var_os("DAO_PLOT_LOG").is_some() && is_army_local(name) {
        eprintln!("[local] set {name} on {object:?} slot {slot} = {value:?}");
    }
    if let Some(o) = world.object_mut(object) {
        o.set_var_in(slot, name, value);
    }
    Ok(())
}

/// A getter: the stored value, else the type's zero value.
macro_rules! local_getter {
    ($name:ident, $slot:expr, $variant:ident, $zero:expr) => {
        fn $name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            ctx.ret = match local(world, ctx, $slot) {
                Some(Variable::$variant(v)) => Variable::$variant(v.clone()),
                _ => $zero,
            };
            Ok(())
        }
    };
}

/// A setter: stores parameter 2 as the local variable.
macro_rules! local_setter {
    ($name:ident, $slot:expr) => {
        fn $name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
            let value = ctx.params[2].clone();
            set_local(world, ctx, $slot, value)
        }
    };
}

local_getter!(get_local_int, slot::INT, Int, Variable::Int(0));
local_getter!(get_local_float, slot::FLOAT, Float, Variable::Float(0.0));
local_getter!(
    get_local_string,
    slot::STRING,
    String,
    Variable::String(String::new())
);
local_getter!(
    get_local_resource,
    slot::RESOURCE,
    String,
    Variable::String(String::new())
);
local_getter!(
    get_local_object,
    slot::OBJECT,
    Object,
    Variable::Object(ObjectId::INVALID)
);
local_getter!(
    get_local_location,
    slot::LOCATION,
    EngineType,
    Variable::EngineType(None)
);
local_getter!(
    get_local_player,
    slot::PLAYER,
    EngineType,
    Variable::EngineType(None)
);
local_getter!(
    get_local_event,
    slot::EVENT,
    EngineType,
    Variable::EngineType(None)
);
local_getter!(
    get_local_command,
    slot::COMMAND,
    EngineType,
    Variable::EngineType(None)
);
local_getter!(
    get_local_effect,
    slot::EFFECT,
    EngineType,
    Variable::EngineType(None)
);
local_getter!(
    get_local_item_property,
    slot::ITEM_PROPERTY,
    EngineType,
    Variable::EngineType(None)
);

local_setter!(set_local_int, slot::INT);
local_setter!(set_local_float, slot::FLOAT);
local_setter!(set_local_string, slot::STRING);
local_setter!(set_local_resource, slot::RESOURCE);
local_setter!(set_local_object, slot::OBJECT);
local_setter!(set_local_location, slot::LOCATION);
local_setter!(set_local_player, slot::PLAYER);
local_setter!(set_local_event, slot::EVENT);
local_setter!(set_local_command, slot::COMMAND);
local_setter!(set_local_effect, slot::EFFECT);
local_setter!(set_local_item_property, slot::ITEM_PROPERTY);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;
    use crate::world::{object_type, Object};

    fn world_with(objects: Vec<(u32, &str, [f32; 3])>) -> (World, Vec<ObjectId>) {
        let mut world = crate::world::test_world();
        let mut ids = Vec::new();
        for (ty, tag, position) in objects {
            let mut o = Object::new(ty, tag);
            o.position = position;
            ids.push(world.insert(o));
        }
        (world, ids)
    }

    fn host(world: &mut World) -> DaHost<'_> {
        DaHost::dao(world)
    }

    #[test]
    fn an_area_script_can_activate_a_pool_member_without_joining_the_party() {
        let (mut world, ids) = world_with(vec![
            (object_type::AREA, "castle", [0.0; 3]),
            (object_type::CREATURE, "companion", [0.0; 3]),
        ]);
        let area = ids[0];
        let companion = ids[1];
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world.current_area = Some(area);
        world.remember_in_pool(companion);
        set_active(&mut world, companion, false);

        let mut env = nwscript::VariableContainer::default();
        let mut ctx = FunctionContext {
            params: vec![Variable::Object(companion), Variable::Int(1)],
            params_specified: 2,
            ret: Variable::Void,
            caller: ObjectId::INVALID,
            triggerer: hero,
            env: &mut env,
        };
        set_object_active(&mut world, &mut ctx).unwrap();
        assert_eq!(world.object(companion).unwrap().area, None);

        ctx.caller = area;
        set_object_active(&mut world, &mut ctx).unwrap();
        assert_eq!(world.object(companion).unwrap().area, Some(area));
        assert!(!world.party_members().contains(&companion));

        world.leave_area();
        assert_eq!(world.object(companion).unwrap().area, None);
        assert!(world.pool_members().contains(&companion));
    }

    #[test]
    fn an_activity_transition_can_play_a_visual_without_an_animation() {
        let (mut world, ids) = world_with(vec![(object_type::CREATURE, "enemy", [0.0; 3])]);
        let enemy = ids[0];
        let mut env = nwscript::VariableContainer::default();
        let mut ctx = FunctionContext {
            params: vec![
                Variable::Object(enemy),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(1125),
            ],
            params_specified: 4,
            ret: Variable::Void,
            caller: ObjectId::INVALID,
            triggerer: ObjectId::INVALID,
            env: &mut env,
        };
        for active in [false, true] {
            ctx.params[1] = Variable::Int(i32::from(active));
            set_object_active(&mut world, &mut ctx).unwrap();
            assert_eq!(world.object(enemy).unwrap().active, active);
            assert_eq!(world.activity_animation(enemy), None);

            let visuals = world.take_visual_requests();
            assert_eq!(visuals.len(), 1);
            assert_eq!(visuals[0].target, enemy);
            assert_eq!(visuals[0].vfx, 1125);

            set_object_active(&mut world, &mut ctx).unwrap();
            assert!(world.take_visual_requests().is_empty());
        }
    }

    /// SetPosition on a creature with the flag (the default) goes through the engine's placement (0x6554b0 and the
    /// search 0x73e370): a point the navmesh does not let it stand on moves it to the nearest standable cell within
    /// 5 m, and when there is none it does not move at all. With the flag 0 the point is written as given.
    #[test]
    fn a_creature_placed_on_a_blocked_cell_moves_only_within_the_search_radius() {
        use crate::physics::{Collision, NavGrid, NavMesh, CELL_BLOCKED, CELL_OPEN};
        let mut world = crate::world::test_world();
        // Columns 0 to 9 are open; columns 10 to 19 are blocked.
        let cells: Vec<u8> = (0..20 * 11)
            .map(|i| if i % 20 < 10 { CELL_OPEN } else { CELL_BLOCKED })
            .collect();
        let grid = NavGrid::from_cells(20, 11, 1.0, [0.0, 0.0, 0.0], cells);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        world.object_mut(pc).unwrap().position = [1.5, 5.5, 0.0];
        let place = |world: &mut World, at: [f32; 3], flag: i32| {
            let mut h = host(world);
            invoke(
                &mut h,
                "SetPosition",
                vec![
                    Variable::Object(pc),
                    Variable::Vector(at),
                    Variable::Int(flag),
                ],
            );
            world.object(pc).unwrap().position
        };
        // The nearest open centre to 15.5 is 9.5, 6 m away: beyond the radius, so the creature stays.
        assert_eq!(place(&mut world, [15.5, 5.5, 0.0], 1), [1.5, 5.5, 0.0]);
        // 12.5, 2.5 is 3 m from column 9, which is open: the creature is placed on it. Which row of the column the
        // ring search finds first is the search's order (the engine's spiral order is not ported), so only the column
        // and the radius are checked.
        let moved = place(&mut world, [12.5, 2.5, 0.0], 1);
        assert_eq!(moved[0], 9.5, "on the open column");
        assert!((moved[0] - 12.5).hypot(moved[1] - 2.5) <= PLACEMENT_RADIUS);
        // An open point is taken as it is.
        assert_eq!(place(&mut world, [4.5, 5.5, 0.0], 1), [4.5, 5.5, 0.0]);
        // Without the flag the point is written as given, blocked or not.
        assert_eq!(place(&mut world, [15.5, 5.5, 0.0], 0), [15.5, 5.5, 0.0]);
    }

    #[test]
    fn nearest_orders_by_squared_distance_and_keeps_ties_in_order() {
        let (world, ids) = world_with(vec![
            (object_type::CREATURE, "target", [0.0, 0.0, 0.0]),
            (object_type::PLACEABLE, "far", [5.0, 5.0, 0.0]),
            (object_type::PLACEABLE, "near", [1.0, 1.0, 0.0]),
            (object_type::PLACEABLE, "tie", [2.0, 0.0, 0.0]),
            (object_type::WAYPOINT, "wp", [0.5, 0.0, 0.0]),
        ]);
        let pool: Vec<ObjectId> = world.objects_in_order();

        // Squared distances: wp 0.25, near 2, tie 4, far 50. Manhattan would put tie (2) and
        // near (2) level; the Euclidean order keeps near ahead of tie.
        let got = nearest(&world, ids[0], pool.iter().copied(), u32::MAX, 3, false);
        assert_eq!(got, vec![ids[4], ids[2], ids[3]]);

        let only_placeables = nearest(
            &world,
            ids[0],
            pool.iter().copied(),
            object_type::PLACEABLE,
            10,
            false,
        );
        assert_eq!(only_placeables, vec![ids[2], ids[3], ids[1]]);
    }

    /// GetNearestObject runs every candidate through 0x67fec0, whose first test is the Active byte: an inactive object
    /// (a creature SetObjectActive(0) took out, a placeable the area marks inactive) is not a result, however near.
    #[test]
    fn get_nearest_object_skips_inactive_objects() {
        let (mut world, ids) = world_with(vec![
            (object_type::CREATURE, "target", [0.0, 0.0, 0.0]),
            (object_type::CREATURE, "asleep", [1.0, 0.0, 0.0]),
            (object_type::CREATURE, "awake", [3.0, 0.0, 0.0]),
        ]);
        world.object_mut(ids[1]).unwrap().active = false;
        let mut h = host(&mut world);
        let got = invoke(
            &mut h,
            "GetNearestObject",
            vec![
                Variable::Object(ids[0]),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        let Variable::Array(array) = got else {
            panic!("an array")
        };
        assert_eq!(*array.borrow(), vec![Variable::Object(ids[2])]);
    }

    /// 0x671510 sends 433 and 435 to the worker 0x6849c0 behind the target's area lookup (0x695180), as it does 436
    /// (pass 466): an object of another area is never a result, however near.
    #[test]
    fn nearest_object_and_by_tag_only_see_the_targets_area() {
        let (mut world, ids) = world_with(vec![
            (object_type::CREATURE, "target", [0.0; 3]),
            (object_type::PLACEABLE, "rope", [1.0, 0.0, 0.0]),
            (object_type::PLACEABLE, "rope", [6.0, 0.0, 0.0]),
        ]);
        let (here, there) = (ObjectId(0x7001), ObjectId(0x7002));
        world.object_mut(ids[0]).unwrap().area = Some(here);
        world.object_mut(ids[1]).unwrap().area = Some(there);
        world.object_mut(ids[2]).unwrap().area = Some(here);
        let mut h = host(&mut world);
        let by_distance = invoke(
            &mut h,
            "GetNearestObject",
            vec![
                Variable::Object(ids[0]),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        let Variable::Array(array) = by_distance else {
            panic!("an array")
        };
        assert_eq!(*array.borrow(), vec![Variable::Object(ids[2])]);
        let by_tag = invoke(
            &mut h,
            "GetNearestObjectByTag",
            vec![
                Variable::Object(ids[0]),
                Variable::String("rope".into()),
                Variable::Int(-1),
                Variable::Int(5),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        let Variable::Array(array) = by_tag else {
            panic!("an array")
        };
        assert_eq!(*array.borrow(), vec![Variable::Object(ids[2])]);
    }

    #[test]
    fn nearest_puts_the_target_first_when_asked() {
        let (world, ids) = world_with(vec![
            (object_type::CREATURE, "target", [0.0; 3]),
            (object_type::PLACEABLE, "p", [9.0, 0.0, 0.0]),
        ]);
        let pool = world.objects_in_order();
        assert_eq!(
            nearest(&world, ids[0], pool.iter().copied(), u32::MAX, 2, true),
            vec![ids[0], ids[1]]
        );
        assert_eq!(
            nearest(&world, ids[0], pool.iter().copied(), u32::MAX, 1, true),
            vec![ids[0]]
        );
        assert!(nearest(&world, ids[0], pool.iter().copied(), u32::MAX, 0, true).is_empty());
    }

    #[test]
    fn nearest_by_tag_with_no_match_is_an_empty_array() {
        // Verified against DAOrigins.exe: the worker only inserts matching objects, so there is
        // no placeholder entry for a miss.
        let (mut world, ids) = world_with(vec![
            (object_type::CREATURE, "target", [0.0; 3]),
            (object_type::PLACEABLE, "p", [1.0, 0.0, 0.0]),
        ]);
        let got = invoke(
            &mut host(&mut world),
            "GetNearestObjectByTag",
            vec![
                Variable::Object(ids[0]),
                Variable::String("nobody".into()),
                Variable::Int(-1),
                Variable::Int(1),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(0),
            ],
        );
        match got {
            Variable::Array(a) => assert!(a.borrow().is_empty()),
            _ => panic!("GetNearestObjectByTag must return an array"),
        }
    }

    #[test]
    fn objects_in_area_are_the_ones_loaded_with_it_and_filter_by_tag() {
        let mut world = crate::world::test_world();
        let area = world.insert(Object::new(object_type::AREA, "area"));
        let other_area = world.insert(Object::new(object_type::AREA, "other"));
        let mut place = |tag: &str, in_area: ObjectId| {
            let mut o = Object::new(object_type::PLACEABLE, tag);
            o.area = Some(in_area);
            world.insert(o)
        };
        let a = place("chest", area);
        let b = place("door", area);
        place("chest", other_area);
        let got = |world: &mut World, tag: &str| -> Vec<ObjectId> {
            match invoke(
                &mut host(world),
                "GetObjectsInArea",
                vec![Variable::Object(area), Variable::String(tag.into())],
            ) {
                Variable::Array(v) => v
                    .borrow()
                    .iter()
                    .map(|x| match x {
                        Variable::Object(id) => *id,
                        _ => ObjectId::INVALID,
                    })
                    .collect(),
                _ => panic!("GetObjectsInArea must return an array"),
            }
        };
        assert_eq!(got(&mut world, ""), vec![a, b]);
        assert_eq!(got(&mut world, "chest"), vec![a]);
        assert!(got(&mut world, "missing").is_empty());
    }

    #[test]
    fn get_object_by_tag_counts_from_zero() {
        let (mut world, ids) = world_with(vec![
            (object_type::WAYPOINT, "wp", [0.0; 3]),
            (object_type::WAYPOINT, "other", [0.0; 3]),
            (object_type::WAYPOINT, "wp", [0.0; 3]),
        ]);
        let by = |w: &mut World, tag: &str, nth: i32| {
            let mut h = host(w);
            invoke(
                &mut h,
                "GetObjectByTag",
                vec![Variable::String(tag.into()), Variable::Int(nth)],
            )
        };
        // The tag table lists the newest object first.
        assert_eq!(by(&mut world, "wp", 0), Variable::Object(ids[2]));
        assert_eq!(by(&mut world, "wp", 1), Variable::Object(ids[0]));
        assert_eq!(by(&mut world, "wp", 2), Variable::Object(ObjectId::INVALID));
        assert_eq!(
            by(&mut world, "wp", -3),
            Variable::Object(ObjectId::INVALID)
        );
        assert_eq!(by(&mut world, "", 0), Variable::Object(ObjectId::INVALID));
    }

    #[test]
    fn local_variables_round_trip_and_default_when_missing_or_of_another_type() {
        let (mut world, ids) = world_with(vec![(object_type::WAYPOINT, "wp", [0.0; 3])]);
        let obj = ids[0];
        {
            let mut h = host(&mut world);
            invoke(
                &mut h,
                "SetLocalInt",
                vec![
                    Variable::Object(obj),
                    Variable::String("n".into()),
                    Variable::Int(7),
                ],
            );
        }
        let get = |w: &mut World, name: &str, ty: &str| {
            let mut h = host(w);
            invoke(
                &mut h,
                ty,
                vec![Variable::Object(obj), Variable::String(name.into())],
            )
        };
        assert_eq!(get(&mut world, "n", "GetLocalInt"), Variable::Int(7));
        assert_eq!(get(&mut world, "missing", "GetLocalInt"), Variable::Int(0));
        assert_eq!(
            get(&mut world, "n", "GetLocalString"),
            Variable::String(String::new())
        );
        assert_eq!(
            get(&mut world, "missing", "GetLocalObject"),
            Variable::Object(ObjectId::INVALID)
        );
    }

    /// The engine keeps one record array per variable type, so names do not clash across types
    /// and are case sensitive.
    #[test]
    fn local_variables_have_a_namespace_per_type_and_case_sensitive_names() {
        let (mut world, ids) = world_with(vec![(object_type::WAYPOINT, "wp", [0.0; 3])]);
        let obj = ids[0];
        let mut h = host(&mut world);
        let set = |h: &mut DaHost, f: &str, name: &str, v: Variable| {
            invoke(
                h,
                f,
                vec![Variable::Object(obj), Variable::String(name.into()), v],
            )
        };
        let get = |h: &mut DaHost, f: &str, name: &str| {
            invoke(
                h,
                f,
                vec![Variable::Object(obj), Variable::String(name.into())],
            )
        };
        set(&mut h, "SetLocalInt", "x", Variable::Int(5));
        set(&mut h, "SetLocalString", "x", Variable::String("s".into()));
        set(&mut h, "SetLocalFloat", "x", Variable::Float(1.5));
        assert_eq!(get(&mut h, "GetLocalInt", "x"), Variable::Int(5));
        assert_eq!(
            get(&mut h, "GetLocalString", "x"),
            Variable::String("s".into())
        );
        assert_eq!(get(&mut h, "GetLocalFloat", "x"), Variable::Float(1.5));
        assert_eq!(get(&mut h, "GetLocalInt", "X"), Variable::Int(0));
        // The resource variables are a separate type from the strings.
        assert_eq!(
            get(&mut h, "GetLocalResource", "x"),
            Variable::String(String::new())
        );
    }

    #[test]
    fn distance_is_euclidean_and_minus_one_without_two_objects() {
        let (mut world, ids) = world_with(vec![
            (object_type::WAYPOINT, "a", [0.0, 0.0, 0.0]),
            (object_type::WAYPOINT, "b", [3.0, 4.0, 0.0]),
        ]);
        let mut h = host(&mut world);
        let d = invoke(
            &mut h,
            "GetDistanceBetween",
            vec![Variable::Object(ids[0]), Variable::Object(ids[1])],
        );
        assert_eq!(d, Variable::Float(5.0));
        let none = invoke(
            &mut h,
            "GetDistanceBetween",
            vec![
                Variable::Object(ids[0]),
                Variable::Object(ObjectId::INVALID),
            ],
        );
        assert_eq!(none, Variable::Float(-1.0));
    }

    /// A pin of the primary world map is a valid object to the scripts, one past the map's pins is not (event 1005 of
    /// `sp_module_travel` activates the trip's pins only if `IsObjectValid` holds for them).
    #[test]
    fn is_object_valid_is_true_for_a_pin_of_the_primary_map() {
        use crate::world_map::{pin_handle, Pin, WorldMapDef};
        let (mut world, _) = world_with(vec![]);
        world.script.ui.world_map.primary = Some(WorldMapDef {
            name: "denerim_climax".into(),
            routes: Vec::new(),
            id: 4,
            pins: vec![Pin {
                tag: "wml_cli_market".into(),
                ..Pin::default()
            }],
        });
        let mut h = host(&mut world);
        let valid = |h: &mut _, id| invoke(h, "IsObjectValid", vec![Variable::Object(id)]);
        assert_eq!(valid(&mut h, pin_handle(0)), Variable::Int(1));
        assert_eq!(valid(&mut h, pin_handle(1)), Variable::Int(0));
    }

    #[test]
    fn is_object_valid_is_false_for_removed_objects() {
        let (mut world, ids) = world_with(vec![(object_type::WAYPOINT, "a", [0.0; 3])]);
        world.remove(ids[0]);
        let mut h = host(&mut world);
        let v = invoke(&mut h, "IsObjectValid", vec![Variable::Object(ids[0])]);
        assert_eq!(v, Variable::Int(0));
    }

    #[test]
    fn name_prefers_the_non_localized_name() {
        let (mut world, ids) = world_with(vec![(object_type::CREATURE, "c", [0.0; 3])]);
        let mut h = host(&mut world);
        invoke(
            &mut h,
            "SetName",
            vec![Variable::Object(ids[0]), Variable::String("Bob".into())],
        );
        let name = invoke(&mut h, "GetName", vec![Variable::Object(ids[0])]);
        assert_eq!(name, Variable::String("Bob".into()));
    }
}
