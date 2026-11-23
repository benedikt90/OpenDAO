//! Routines the script execution audit (`dragonage::audit`, `tools script-audit`) found
//! unregistered. They are kept apart from the other `funcs_*` modules, which another
//! change verifies against the executable; fold them in there once that work lands.
//!
//! Registration is additive: a routine another module already registered is left alone, so
//! this module can never shadow a verified body.
//!
//! Verified in `DAOrigins.exe`: `GetPlaceableBaseType` (handler 0x65efc0, no Ghidra
//! procedure): it returns the byte at offset 0x638 of the placeable, 0 for no object. The
//! byte's source is not decoded; the port reads the `BaseType` column of the `placeable_types`
//! row named by the blueprint's `Appearance` (the rows run 0 Invalid, 1 Door, 2 Chest, 3 Bag,
//! 4 Lever, 5 Art, 6 FlipCover, 7 Trap, 8 Cage in `placeable_basetypes`), which fits how the
//! scripts compare it (`== 2` in placeable_core, `== 6` in creature_core and the rules).
//!
//! Everything else here is either read from the handler (see `ROUTINES.md`: GetItemPropertyPower, DialogIsAmbient,
//! GetConversationEntryParameter, IsLocationSafe, GetSafeLocation, IsConjuring, EffectAreaOfEffect, SetTrapDetected,
//! the tactic object getters, Deprecated_ExecuteScript and HandleEvent_String) or a stand-in for state the port does not
//! have (area-of-effect objects, projectiles): those answer an empty list, an invalid object or zero. IsInTrigger is
//! containment against the instanced triggers (`crate::trigger`).

use std::cell::RefCell;

use nwscript::{new_array, Engine, Error, FunctionContext, ObjectId, Variable};

use super::funcs_effect::Effect;
use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, WorldRoutineFn};
use crate::world::{object_type, World};

/// EFFECT_TYPE of an area of effect. The constructor of the effect object in the handler of
/// `EffectAreaOfEffect` (0x662610) is called with 5 (unverified that this is the script-visible type).
pub const EFFECT_TYPE_AREA_OF_EFFECT: i32 = 5;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetPlaceableBaseType", get_placeable_base_type),
    ("EffectAreaOfEffect", effect_area_of_effect),
    ("Deprecated_ExecuteScript", execute_script),
    ("HandleEvent_String", super::funcs_event::handle_event),
    (
        "GetConversationEntryParameter",
        get_conversation_entry_parameter,
    ),
    ("IsLocationSafe", is_location_safe),
    ("GetCreaturesInAOE", get_creatures_in_aoe),
    ("GetConditionedAbilities", get_conditioned_abilities),
    ("SetTrapDetected", set_trap_detected),
    ("GetSafeLocation", get_safe_location),
    ("DialogIsAmbient", dialog_is_ambient),
    // Not simulated in the port: there are no triggers or
    // area-of-effect objects to be in, and nobody conjures. All answer "none" / zero. (The item tag of a
    // tactic is in funcs_ai; GetObjectsInShape and FilterObjectsInShape are in funcs_combat,
    // RemoveEffectsByCreator in funcs_effects, IsMoving in funcs_actions, SetReactionOverride and
    // ShowAsAllyOnMap in funcs_game.)
    ("GetItemPropertyPower", get_item_property_power),
    ("GetAbilitiesDueToAOEs", get_abilities_due_to_aoes),
    ("IsInTrigger", is_in_trigger),
    ("GetAOEFlags", get_aoe_flags),
    ("SetAOEFlags", set_aoe_flags),
    ("IsInAOE", is_in_aoe),
    ("IsConjuring", is_conjuring),
    ("GetVisualEffectLocation", get_visual_effect_location),
    ("GetFollowerWouldBeLocation", follower_would_be_location),
    ("GetMeleeRingPosition", get_melee_ring_position),
    ("SetPhysicsController", set_physics_controller),
    ("FB_SetEffectResource", fb_set_effect_resource),
    ("FB_SetEffectEnabled", fb_set_effect_enabled),
];

/// Register every routine in this module that no other module registered.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        if !host.is_registered_by_name(name) {
            host.register_world_by_name(name, routine);
        }
    }
}

/// `GetPlaceableBaseType(placeable)`: see the module doc.
fn get_placeable_base_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let base = object_param(world, ctx, 0)
        .and_then(|id| placeable_base_type(world, id))
        .unwrap_or(0);
    ctx.ret = Variable::Int(base);
    Ok(())
}

/// The `StateController` of a placeable object's appearance row (`placeable_types`), e.g. `StateCnt_Trap_Trigger`.
pub(crate) fn placeable_state_controller(world: &mut World, id: ObjectId) -> Option<String> {
    let object = world.object(id)?;
    if object.object_type & object_type::PLACEABLE == 0 {
        return None;
    }
    let resref = object.resref.clone();
    let appearance = world
        .cached_blueprint(&resref, "utp", b"UTP ")?
        .top()
        .get_uint("Appearance")
        .ok()
        .flatten()?;
    let rm = world.resources.clone();
    let table = world.script.twodas.merged(&rm, "placeable_types")?;
    let row = table.find_row("ID", &appearance.to_string())?;
    Some(row.string("StateController").to_string())
}

/// The base type of a placeable object, from its blueprint's appearance.
pub(crate) fn placeable_base_type(world: &mut World, id: ObjectId) -> Option<i32> {
    let object = world.object(id)?;
    if object.object_type & object_type::PLACEABLE == 0 {
        return None;
    }
    let resref = object.resref.clone();
    let appearance = world
        .cached_blueprint(&resref, "utp", b"UTP ")?
        .top()
        .get_uint("Appearance")
        .ok()
        .flatten()?;
    let rm = world.resources.clone();
    let table = world.script.twodas.merged(&rm, "placeable_types")?;
    let row = table.find_row("ID", &appearance.to_string())?;
    Some(row.int("BaseType"))
}

/// `EffectAreaOfEffect(aoeType, script, param = 0)` (0x662610): an effect of type 5 with integer 0 = the area type,
/// string 0 = the script resource, the creator set to OBJECT_SELF (when it is an object), and the third
/// argument in the engine value block as integer 2 when it is above 0. Applying it at a location
/// (`Engine_ApplyEffectAtLocation`) creates the supported location-owned area-of-effect object.
fn effect_area_of_effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mut effect = Effect::new(EFFECT_TYPE_AREA_OF_EFFECT);
    effect.integers.insert(0, ctx.params[0].as_int()?);
    effect
        .payload
        .strings
        .insert(0, ctx.params[1].as_str()?.to_string());
    let param = ctx.params[2].as_int()?;
    if param > 0 {
        effect.payload.engine.integers.insert(2, param);
    }
    if world.contains(ctx.caller) {
        effect.creator = ctx.caller;
    }
    ctx.ret = Variable::EngineType(Some(Engine::new(RefCell::new(effect))));
    Ok(())
}

/// `GetItemPropertyPower(item, property id, include sub-items)` (0x665570 -> 0x7556d0): the sum of the powers of the
/// item's properties with that property id (item+0x680 list), adding those of its sub-items when the third
/// argument is 1; 0 for an object that is not an item.
fn get_item_property_power(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let property = ctx.params[1].as_int()?;
    ctx.params[2].as_int()?;
    let item = object_param(world, ctx, 0);
    let mut power: i32 = item
        .and_then(|item| world.rules.items.get(&item))
        .map_or(0, |record| {
            record
                .properties
                .iter()
                .filter(|p| p.property_id == property)
                .map(|p| p.power)
                .sum()
        });
    // The blueprint's on-hit property is one more entry (`ItemOnHitProperty`, see `World::new_item`).
    if let Some(item) = item.filter(|&i| world.game.int_or(i, "ItemOnHitProperty", 0) == property) {
        power += world.game.int_or(item, "ItemOnHitPower", 0);
    }
    ctx.ret = Variable::Int(power);
    Ok(())
}

/// `DialogIsAmbient()` (0x65dc00): the ambient flag of the conversation that is running.
fn dialog_is_ambient(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.script.state.dialog_ambient as i32);
    Ok(())
}

/// `GetConversationEntryParameter()` (0x65dbd0): the `param` of the conversation condition or action running now.
fn get_conversation_entry_parameter(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.script.state.conversation_param);
    Ok(())
}

/// `IsConjuring(creature)` (0x659cc0): true in native action state 7, during the positive-time conjure phase.
fn is_conjuring(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let conjuring = object_param(world, ctx, 0)
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
        })
        .is_some_and(|id| world.is_conjuring(id));
    ctx.ret = Variable::Int(conjuring as i32);
    Ok(())
}

/// `Deprecated_ExecuteScript(script, target)` (0x653de0): run the script with the target as OBJECT_SELF (the
/// caller is the triggerer). An object that does not exist runs it with no owner.
fn execute_script(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let script = ctx.params[0].as_str()?.to_string();
    let target = object_param(world, ctx, 1).unwrap_or(ObjectId::INVALID);
    let event = crate::events::Event::new(crate::events::EventType::INVALID, ctx.caller, target);
    world.reroute(Some(event.into_value()), &script);
    Ok(())
}

/// `IsLocationSafe(location)` (0x65af40 -> 0x73de70): true when the location's position lies on walkable ground of
/// the area (the engine also tests clearance around it, 0x67cfa0 and 0x73d780, which the port does not).
fn is_location_safe(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let safe = super::funcs_query::location_of(&ctx.params[0])
        .and_then(|loc| world.point_is_walkable(loc.position))
        .unwrap_or(false);
    ctx.ret = Variable::Int(safe as i32);
    Ok(())
}

/// A routine whose result is an empty list: there are no area-of-effect objects, and no
/// conditioned abilities, in the port.
/// `GetCreaturesInAOE(object)`: the creatures in the area of effect of the object. For a trap or a pressure plate that is
/// the creatures standing on it (see [`World::creatures_on_trap`]); the pad's enter branch counts them, and a count
/// of one means the entering creature is the only one there. Location-owned AOEs use their tracked members;
/// trap objects retain the existing trap-membership fallback.
fn get_creatures_in_aoe(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ids = object_param(world, ctx, 0)
        .map(|id| {
            world
                .aoe_members(id)
                .unwrap_or_else(|| world.creatures_on_trap(id))
        })
        .unwrap_or_default();
    ctx.ret = object_array(ids);
    Ok(())
}

fn get_aoe_flags(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(
        object_param(world, ctx, 0)
            .and_then(|id| world.aoe_flags(id))
            .unwrap_or(0),
    );
    Ok(())
}

fn set_aoe_flags(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flags = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.set_aoe_flags(id, flags);
    }
    Ok(())
}

/// `GetAbilitiesDueToAOEs(creature)` (0x6734b0): the ability of each area-of-effect object the creature stands in
/// (zero abilities skipped), as an int array; empty for anything that is not a creature.
fn get_abilities_due_to_aoes(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let abilities = object_param(world, ctx, 0)
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
        })
        .map(|id| world.abilities_due_to_aoes(id))
        .unwrap_or_default();
    let array = new_array();
    array
        .borrow_mut()
        .extend(abilities.into_iter().map(Variable::Int));
    ctx.ret = Variable::Array(array);
    Ok(())
}

/// `GetConditionedAbilities(creature, mask)` (0x6743a0): the creature's abilities whose `Conditions` bits (abilities sheet; 1
/// one-handed, 2 shield, 4 ranged, 16 staff, 64 dual, 128 two-handed, by the labels of the rows that carry them) meet
/// `mask`. `player_core` (the equipment-changed handler) asks with 199, the weapon styles, and removes the upkeep effects of
/// each ability returned (0xE40B). GUESSED: the second argument is that mask; the engine tests the creature's weapon set
/// (0x71c310), which is not decoded. Abilities with no `Conditions` are never listed.
fn get_conditioned_abilities(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let mask = ctx.params[1].as_int()?;
    let owned = object_param(world, ctx, 0)
        .map(|id| super::funcs_ai::creature_abilities(world, id))
        .unwrap_or_default();
    let listed: Vec<i32> = owned
        .into_iter()
        .filter(|&ability| world.ability_row(ability, "Conditions") as i32 & mask != 0)
        .collect();
    ctx.ret = super::funcs_ai::int_array(listed);
    Ok(())
}

/// `SetTrapDetected(placeable, detected)` (0x65a740 -> 0x74fbd0): placeables only; stores the flag at placeable+0x5ec
/// and shows or hides the detection marker. The script local is maintained by the trap script.
fn set_trap_detected(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let detected = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0).filter(|&id| {
        world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::PLACEABLE != 0)
    }) {
        if let Some(object) = world.object_mut(id) {
            object.trap_detected = detected != 0;
        }
    }
    Ok(())
}

/// Handler 0x6646b0 reads script object 0 of a type-4 visual. For an area it reads
/// script vectors 0 and 1. An attached visual instead follows the object and its facing.
fn get_visual_effect_location(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    use super::funcs_query::Location;
    let mut location = Location {
        area: ObjectId::INVALID,
        position: [0.0; 3],
        orientation: [0.0; 3],
    };
    if let Some(cell) = super::funcs_effect::effect_cell(&ctx.params[0]) {
        let effect = cell.borrow();
        if effect.kind == crate::save_effects::VISUAL_EFFECT {
            if let Some((&id, object)) = effect
                .objects
                .get(&0)
                .and_then(|id| world.object(*id).map(|o| (id, o)))
            {
                if object.object_type & object_type::AREA != 0 {
                    location.area = id;
                    location.position = effect.payload.vectors.first().copied().unwrap_or_default();
                    location.orientation =
                        effect.payload.vectors.get(1).copied().unwrap_or_default();
                } else if let Some(area) = object.area.or_else(|| {
                    world
                        .party_members()
                        .contains(&id)
                        .then(|| world.current_area())
                        .flatten()
                }) {
                    location.area = area;
                    location.position = object.position;
                    location.orientation = crate::facing::forward(object.orientation);
                }
            }
        }
    }
    ctx.ret = Variable::EngineType(Some(Engine::new(location)));
    Ok(())
}

/// `GetSafeLocation(location)` (0x65b0d0 -> 0x73e370): the location, with its position moved to the nearest walkable
/// cell of the area when the navigation data finds one; the location itself without navigation data.
fn get_safe_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match super::funcs_query::location_of(&ctx.params[0]) {
        Some(found) => {
            let mut loc = found.clone();
            if world.point_is_walkable(loc.position) == Some(false) {
                if let Some(point) = world.nearest_safe_point(loc.position) {
                    loc.position = point;
                }
            }
            Variable::EngineType(Some(Engine::new(loc)))
        }
        None => ctx.params[0].clone(),
    };
    Ok(())
}

/// `GetMeleeRingPosition(creature, slot)` (0x66cac0): the position of slot `slot` of the creature's melee ring (40
/// slots 9 degrees apart, radius from the appearance's `MeleeRingOffset`; see [`crate::melee`]). GUESSED: the ring is not
/// turned with the creature (slot 0 lies along +X) and a slot past 39 wraps. The zero vector for no creature.
fn get_melee_ring_position(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let slot = ctx.params[1]
        .as_int()?
        .rem_euclid(crate::melee::RING_SLOTS as i32) as usize;
    ctx.ret = Variable::Vector(match object_param(world, ctx, 0) {
        Some(id) => {
            let radius = world.melee_ring_radius(id);
            let center = world.object(id).map_or([0.0; 3], |o| o.position);
            crate::melee::slot_position(center, radius, slot, 1, 0.0)
        }
        None => [0.0; 3],
    });
    Ok(())
}

/// `IsInAOE(creature, aoe)` (0x66e040): whether the creature is among the occupants of the area-of-effect object (a
/// trap or pressure plate counts the creatures standing on it, as `GetCreaturesInAOE` does).
fn is_in_aoe(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let inside = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(creature), Some(aoe)) => world
            .aoe_members(aoe)
            .unwrap_or_else(|| world.creatures_on_trap(aoe))
            .contains(&creature),
        _ => false,
    };
    ctx.ret = Variable::Int(inside as i32);
    Ok(())
}

/// `SetPhysicsController(object, on)` (0x66be50 case 839): the engine hands the object to (or takes it from) its physics
/// controller (a creature standing or sitting at its waypoint, the Proving's Duncan, the Dalish camp's props). The port has
/// no physics step, so the state is only kept (`PHYSICS_CONTROLLER` in the object's variables, read back by nobody).
fn set_physics_controller(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let on = ctx.params[1].as_int()?;
    if let Some(object) = object_param(world, ctx, 0).and_then(|id| world.object_mut(id)) {
        object
            .vars
            .set("PHYSICS_CONTROLLER".to_string(), Variable::Int(on));
    }
    Ok(())
}

/// `FB_SetEffectResource(effect, parameter, value)` (0x651880): see [`crate::frame_effects`].
fn fb_set_effect_resource(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let effect = ctx.params[0].as_str()?.to_string();
    let parameter = ctx.params[1].as_str()?.to_string();
    let value = ctx.params[2].as_float()?;
    world.set_frame_effect_value(&effect, &parameter, value);
    Ok(())
}

/// `FB_SetEffectEnabled(effect, enabled)` (0x6519b0): see [`crate::frame_effects`].
fn fb_set_effect_enabled(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let effect = ctx.params[0].as_str()?.to_string();
    let enabled = ctx.params[1].as_int()? != 0;
    world.set_frame_effect_enabled(&effect, enabled);
    Ok(())
}

/// `GetFollowerWouldBeLocation(member)` (handler 0x666650 -> 0x632bb0 -> 0x632640): where the member would stand in the
/// formation of the party leader (the player, `0x5d5ca0`): the formation place of its slot (`0x760810`), in the
/// leader's area, with the leader's orientation. The engine answers false for the leader itself and for a creature that
/// is not in the party list; the port then gives the creature's own location, as before.
fn follower_would_be_location(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let (Some(id), Some(leader)) = (object_param(world, ctx, 0), world.party_leader()) {
        if id != leader {
            if let (Some(place), Some(lead)) =
                (world.formation_slot(leader, id), world.object(leader))
            {
                ctx.ret = Variable::EngineType(Some(Engine::new(super::funcs_query::Location {
                    area: lead.area.unwrap_or(ObjectId::INVALID),
                    position: place,
                    orientation: crate::facing::forward(lead.orientation),
                })));
                return Ok(());
            }
        }
    }
    object_location(world, ctx)
}

/// The location of the object in parameter 0, facing along +X; null for no object.
fn object_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match object_param(world, ctx, 0).and_then(|id| world.object(id)) {
        Some(o) => Variable::EngineType(Some(Engine::new(super::funcs_query::Location {
            area: o.area.unwrap_or(ObjectId::INVALID),
            position: o.position,
            orientation: [1.0, 0.0, 0.0],
        }))),
        None => Variable::EngineType(None),
    };
    Ok(())
}

/// IsInTrigger(creature, trigger) tests the creature's registered overlap (0x66da90).
fn is_in_trigger(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let inside = match (object_param(world, ctx, 0), object_param(world, ctx, 1)) {
        (Some(creature), Some(trigger)) => world.is_in_trigger(creature, trigger),
        _ => false,
    };
    ctx.ret = Variable::Int(inside as i32);
    Ok(())
}

#[cfg(test)]
mod tests {
    use nwscript::Variable;

    use super::*;
    use crate::script::host::testing::invoke;
    use crate::world::test_world;

    /// The Anvil's apparatus controls fire their beam through the shared projectile (pass 747): the impact event the
    /// control sets (ATTACK_IMPACT, created by the control itself) reaches the control when the beam lands (pass 752).
    #[test]
    fn an_apparatus_projectile_delivers_its_impact_event_to_its_owner() {
        use crate::events::{Event, EventType};
        use crate::world::Object;
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_module();
        let control = world.insert(Object::new(
            object_type::PLACEABLE,
            "orz540ip_apparatus_control",
        ));
        let shot = {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "FireProjectile",
                vec![
                    Variable::Int(211),
                    Variable::Vector([0.0; 3]),
                    Variable::Vector([1.0, 0.0, 0.0]),
                    Variable::Int(0),
                    Variable::Int(1),
                    Variable::Object(control),
                ],
            )
        };
        let Variable::Object(shot) = shot else {
            panic!("an object");
        };
        assert_ne!(shot, ObjectId::INVALID);
        let event = Event::new(EventType::ATTACK_IMPACT, control, control);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetProjectileImpactEvent",
                vec![
                    Variable::Object(shot),
                    Variable::EngineType(Some(event.into_value())),
                ],
            );
        }
        for _ in 0..50 {
            world.tick_projectiles(0.1);
        }
        let landed = world.queue.pop_signal().expect("the impact event");
        assert_eq!(landed.event.event_type, EventType::ATTACK_IMPACT);
        assert_eq!(landed.event.recipient(), control);
    }

    #[test]
    fn a_followers_would_be_location_is_its_formation_place() {
        // Handler 0x666650 -> 0x632640: the place of the member's slot in the leader's formation, in the leader's area.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let companion = world.create_fake_pc();
        world.set_party(vec![hero, companion]);
        world
            .game
            .set_int(companion, "FollowerState", crate::party::FOLLOWER_ACTIVE);
        world.object_mut(hero).unwrap().position = [10.0, 20.0, 0.0];
        world.object_mut(companion).unwrap().position = [0.0, 0.0, 0.0];
        let expected = world.formation_slot(hero, companion).unwrap();
        let mut h = DaHost::dao(&mut world);
        let Variable::EngineType(Some(value)) = invoke(
            &mut h,
            "GetFollowerWouldBeLocation",
            vec![Variable::Object(companion)],
        ) else {
            panic!("a location");
        };
        let loc = value
            .downcast_ref::<crate::script::funcs_query::Location>()
            .expect("a location value");
        assert_eq!(loc.position, expected);
        assert_ne!(
            loc.position,
            [0.0, 0.0, 0.0],
            "not the creature's own place"
        );
    }

    #[test]
    fn audit_routines_register_without_shadowing() {
        let mut world = test_world();
        let host = DaHost::dao(&mut world);
        assert_eq!(host.duplicates(), &[] as &[&str]);
        for (name, _) in ROUTINES {
            assert!(host.is_registered_by_name(name), "{name}");
        }
    }

    #[test]
    fn area_of_effect_effect_records_its_arguments() {
        let mut world = test_world();
        let mut host = DaHost::dao(&mut world);
        let value = invoke(
            &mut host,
            "EffectAreaOfEffect",
            vec![
                Variable::Int(3),
                Variable::String("spell_x".into()),
                Variable::Int(10),
            ],
        );
        let cell = super::super::funcs_effect::effect_cell(&value).expect("an effect");
        let effect = cell.borrow();
        assert_eq!(effect.kind, EFFECT_TYPE_AREA_OF_EFFECT);
        assert_eq!(effect.integers.get(&0), Some(&3));
        assert_eq!(
            effect.payload.strings.get(&0).map(String::as_str),
            Some("spell_x")
        );
    }

    #[test]
    fn area_of_effect_keeps_the_param_in_the_engine_block() {
        let mut world = test_world();
        let mut host = DaHost::dao(&mut world);
        let args = |param: i32| {
            vec![
                Variable::Int(3),
                Variable::String("spell_x".into()),
                Variable::Int(param),
            ]
        };
        let value = invoke(&mut host, "EffectAreaOfEffect", args(7));
        let effect = super::super::funcs_effect::effect_cell(&value)
            .unwrap()
            .borrow();
        assert_eq!(effect.payload.engine.integers.get(&2), Some(&7));
        assert!(!effect.integers.contains_key(&1));
        drop(effect);
        let none = invoke(&mut host, "EffectAreaOfEffect", args(0));
        let effect = super::super::funcs_effect::effect_cell(&none)
            .unwrap()
            .borrow();
        assert!(
            effect.payload.engine.integers.is_empty(),
            "a param of 0 is not stored"
        );
    }

    #[test]
    fn item_property_power_sums_the_powers_of_one_property_id() {
        use crate::rules::items::ItemProperty;
        let mut world = test_world();
        let sword = world.new_item("sword", "", 1, crate::spawn::Placement::default());
        let record = world.rules.items.get_mut(&sword).unwrap();
        for (property_id, power) in [(10, 2), (10, 3), (11, 9)] {
            record.properties.push(ItemProperty {
                property_id,
                power,
                ..Default::default()
            });
        }
        let mut host = DaHost::dao(&mut world);
        let get = |host: &mut DaHost<'_>, id: i32| {
            invoke(
                host,
                "GetItemPropertyPower",
                vec![Variable::Object(sword), Variable::Int(id), Variable::Int(0)],
            )
        };
        assert_eq!(get(&mut host, 10), Variable::Int(5));
        assert_eq!(get(&mut host, 12), Variable::Int(0));
    }

    #[test]
    fn dialog_ambient_and_the_entry_parameter_follow_what_the_conversation_set() {
        let mut world = test_world();
        world.set_dialog_ambient(true);
        world.set_conversation_entry_parameter(42);
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut host, "DialogIsAmbient", vec![]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut host, "GetConversationEntryParameter", vec![]),
            Variable::Int(42)
        );
    }

    #[test]
    fn base_type_of_no_object_is_zero() {
        let mut world = test_world();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut host,
                "GetPlaceableBaseType",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn frame_effect_routines_keep_what_the_script_set() {
        let mut world = test_world();
        let mut host = DaHost::dao(&mut world);
        invoke(
            &mut host,
            "FB_SetEffectResource",
            vec![
                Variable::String("da_HSVMatrix".into()),
                Variable::String("Saturation".into()),
                Variable::Float(0.25),
            ],
        );
        invoke(
            &mut host,
            "FB_SetEffectEnabled",
            vec![Variable::String("da_HSVMatrix".into()), Variable::Int(1)],
        );
        drop(host);
        let fx = world.frame_effect("da_hsvmatrix").expect("set");
        assert_eq!(fx.value("Saturation"), Some(0.25));
        assert_eq!(fx.enabled, Some(true));
    }

    #[test]
    fn physics_controller_state_is_kept_on_the_object() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let mut host = DaHost::dao(&mut world);
        invoke(
            &mut host,
            "SetPhysicsController",
            vec![Variable::Object(pc), Variable::Int(1)],
        );
        drop(host);
        assert_eq!(
            world.object(pc).unwrap().vars.get("PHYSICS_CONTROLLER"),
            Some(&Variable::Int(1))
        );
    }

    #[test]
    fn a_melee_ring_slot_lies_on_the_ring_round_the_creature() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        world.object_mut(pc).unwrap().position = [5.0, 5.0, 0.0];
        let radius = world.melee_ring_radius(pc);
        let mut host = DaHost::dao(&mut world);
        let at = |host: &mut DaHost<'_>, slot: i32| match invoke(
            host,
            "GetMeleeRingPosition",
            vec![Variable::Object(pc), Variable::Int(slot)],
        ) {
            Variable::Vector(v) => v,
            other => panic!("{other:?}"),
        };
        let first = at(&mut host, 0);
        assert!((first[0] - 5.0 - radius).abs() < 1e-4 && (first[1] - 5.0).abs() < 1e-4);
        let ten = at(&mut host, 10);
        assert!(((ten[0] - 5.0).hypot(ten[1] - 5.0) - radius).abs() < 1e-4);
        assert_ne!(first, ten);
        assert_eq!(at(&mut host, 40), first, "the ring wraps at 40 slots");
    }

    #[test]
    fn a_creature_is_in_an_aoe_only_when_it_is_a_member() {
        let mut world = test_world();
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        let mut host = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut host,
                "IsInAOE",
                vec![Variable::Object(pc), Variable::Object(other)]
            ),
            Variable::Int(0)
        );
    }
}
