//! Combat routines: the weapon statistics, the weapon set, the combat state and the melee ring.
//! They run over the rules in [`crate::rules::combat`] and [`crate::rules::stats`].
//!
//! The REA lookups (DAOrigins.exe, sha 7e719cac) settle the handlers and the argument order of
//! the weapon routines, the table they read (table 6, `bitm_base`, by the weapon's base item) and
//! the ring query's inputs. Each routine states what it does in its doc, and NOTES.md lists what
//! is verified.

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, WorldRoutineFn};
use crate::world::{object_type, World};

/// What the engine returns for a float routine given an object that is not a creature (the
/// default of the handler, from REA).
const NOT_A_CREATURE_FLOAT: f32 = -0.1;
/// What the engine returns for an int weapon routine given an object that is not a creature.
const NOT_A_CREATURE_INT: i32 = -1;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetWeaponAttackRating", get_weapon_attack_rating),
    ("GetWeaponBaseDamage", get_weapon_base_damage),
    ("GetWeaponStrengthModifier", get_weapon_strength_modifier),
    ("GetWeaponArmorPenetration", get_weapon_armor_penetration),
    ("GetActiveWeaponSet", get_active_weapon_set),
    ("GetWeaponsUnsheathedStatus", get_weapons_unsheathed_status),
    ("SwitchWeaponSet", switch_weapon_set),
    ("SetCombatState", set_combat_state),
    ("GetCreaturesInMeleeRing", get_creatures_in_melee_ring),
    ("GetWeaponStyle", get_weapon_style),
    (
        "DEPRECATED_GetCreatureStrengthModifier",
        deprecated_get_creature_strength_modifier,
    ),
    ("EnableWeaponTrail", cosmetic),
    ("SetLookAtEnabled", cosmetic),
    ("Engine_ApplyEffectAtLocation", apply_effect_at_location),
    ("SetAbilityResult", set_ability_result),
    ("ScaleEquippedItems", scale_equipped_items),
    ("GetObjectsInShape", get_objects_in_shape),
    ("FilterObjectsInShape", filter_objects_in_shape),
    (
        "SetIndividualImpactAOEEvent",
        set_individual_impact_aoe_event,
    ),
    ("ApplyEffectModifyProperty", apply_effect_modify_property),
    ("RemoveEffectModifyProperty", apply_effect_modify_property),
    ("GetCurrentEffect", get_current_effect),
    ("SetIsCurrentEffectValid", set_is_current_effect_valid),
    ("SetAttackResult", set_attack_result),
    (
        "GetAttackImpactDamageEffect",
        get_attack_impact_damage_effect,
    ),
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

/// The object parameter `n` if it is a creature the world holds, loaded on first use.
pub(super) fn creature_param(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    n: usize,
) -> Option<ObjectId> {
    let id = object_param(world, ctx, n)?;
    world.ensure_creature(id).then_some(id)
}

/// SetAbilityResult is void. 0x65e050 snapshots the current command’s typed slots into
/// the creature’s ability record. Repeated writes replace the previous result.
fn set_ability_result(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let result = ctx.params[1].as_int()?;
    let extra = ctx
        .params
        .get(2)
        .map(Variable::as_int)
        .transpose()?
        .unwrap_or(0);
    let Some(command) = creature_param(world, ctx, 0).and_then(|id| world.running_command(id))
    else {
        return Ok(());
    };
    let mut command = command.borrow_mut();
    command.ability_result = Some(crate::abilities::AbilityResult {
        ability: command.ints.get(&0).copied().unwrap_or(0),
        target: command
            .objects
            .get(&0)
            .copied()
            .unwrap_or(ObjectId::INVALID),
        item: command
            .objects
            .get(&1)
            .copied()
            .unwrap_or(ObjectId::INVALID),
        location: match &command.body {
            crate::actions::Body::Ability(usage) => usage.location,
            _ => None,
        },
        result,
        extra,
    });
    Ok(())
}

// --- Weapons ----------------------------------------------------------------------------------

/// `GetWeaponAttackRating(obj, hand)`: the `CombatRating` column of the `bitm_base` row of the
/// weapon in `hand` (1 is the main hand), 0 with no weapon (verified, handler 0x66a3b0 and 0x6a8680).
fn get_weapon_attack_rating(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let hand = ctx.params[1].as_int()?;
    let value = match creature_param(world, ctx, 0) {
        Some(id) => world
            .rules
            .weapon_base(id, hand)
            .map_or(0.0, |weapon| weapon.combat_rating),
        None => NOT_A_CREATURE_FLOAT,
    };
    ctx.ret = Variable::Float(value);
    Ok(())
}

/// `GetWeaponBaseDamage(obj, hand)`: the `BaseDamage` column of the `bitm_base` row of the weapon in
/// `hand`, 0 with no weapon (verified, handler 0x66a3b0 and 0x6a86f0).
fn get_weapon_base_damage(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let hand = ctx.params[1].as_int()?;
    let value = match creature_param(world, ctx, 0) {
        Some(id) => world
            .rules
            .weapon_base(id, hand)
            .map_or(0, |weapon| weapon.base_damage),
        None => NOT_A_CREATURE_INT,
    };
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `DEPRECATED_GetCreatureStrengthModifier(obj)`: 0 for a creature, -1 for anything else. Verified (handler
/// 0x66a3b0, case 700): the result starts at -1 and a creature with a stats component sets it to 0; the routine
/// reads no value.
fn deprecated_get_creature_strength_modifier(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let value = match creature_param(world, ctx, 0) {
        Some(_) => 0,
        None => NOT_A_CREATURE_INT,
    };
    ctx.ret = Variable::Int(value);
    Ok(())
}

/// `GetWeaponStrengthModifier(obj, hand)`: always -0.1. Verified (handler 0x66a3b0, case 701): after
/// the creature lookup it looks up a second creature with the constant id 0xffffffff
/// (OBJECT_INVALID), which never exists, and only a pair of live creatures reaches the
/// `StrengthModifier` read (0x6a8770). Every other path keeps the handler's default of -0.1.
fn get_weapon_strength_modifier(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.params[1].as_int()?;
    ctx.ret = Variable::Float(NOT_A_CREATURE_FLOAT);
    Ok(())
}

/// `GetWeaponArmorPenetration(attacker, target, hand)`: the `ArmourPenetration` column of the
/// `bitm_base` row of the attacker's weapon in `hand`. Both objects must be creatures. The engine
/// ignores the target beyond that check (0x6a87e0), and `bitm_base` has no such column, so the
/// value is 0 for a weapon in the install (verified: the lookup fails and the handler returns 0).
fn get_weapon_armor_penetration(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.params[2].as_int()?;
    let target = creature_param(world, ctx, 1);
    let value = match creature_param(world, ctx, 0) {
        Some(_) if target.is_some() => 0.0,
        _ => NOT_A_CREATURE_FLOAT,
    };
    ctx.ret = Variable::Float(value);
    Ok(())
}

/// The set a creature starts with.
const DEFAULT_WEAPON_SET: i32 = 0;

/// `GetActiveWeaponSet(obj)`: the index of the set the creature is using, 0 or 1 (handler 0x65cd20
/// reads the active index at +0x10 of the weapon-set component). 0 for an object that is not a
/// creature.
fn get_active_weapon_set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let set = match creature_param(world, ctx, 0) {
        Some(id) => world
            .rules
            .creatures
            .get(&id)
            .and_then(|c| c.weapon_set)
            .unwrap_or(DEFAULT_WEAPON_SET),
        // Handler 0x65cd20 starts at 0 and only a creature changes it.
        None => 0,
    };
    ctx.ret = Variable::Int(set);
    Ok(())
}

/// `GetWeaponsUnsheathedStatus(obj)` (handler 0x668a20): 1 while the creature's weapons are drawn, 0 when they are
/// sheathed (the default) and for an object that is not a creature.
fn get_weapons_unsheathed_status(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let drawn = creature_param(world, ctx, 0).is_some_and(|id| world.weapons_unsheathed(id));
    ctx.ret = Variable::Int(i32::from(drawn));
    Ok(())
}

/// `SwitchWeaponSet(obj, set = -1)` (handler 0x65ccc0 -> 0x6a8fa0): -1 selects the next set
/// (wrapping), 0 or 1 that set, any other value does nothing. The weapons follow the set: see
/// [`World::switch_weapon_set`].
fn switch_weapon_set(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let set = ctx.params[1].as_int()?;
    if let Some(id) = creature_param(world, ctx, 0) {
        world.switch_weapon_set(id, set);
    }
    Ok(())
}

// --- Combat state -----------------------------------------------------------------------------

/// `SetCombatState(obj, state)`: record the combat state of a creature. The value is kept as
/// given; its meaning is not known (unverified). GetCombatState, in `funcs_state`, still returns
/// zero and does not read this value (see NOTES.md).
fn set_combat_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = ctx.params[1].as_int()?;
    if let Some(id) = creature_param(world, ctx, 0) {
        world.set_combat_state(id, state);
    }
    Ok(())
}

// --- Melee ring -------------------------------------------------------------------------------

/// `GetCreaturesInMeleeRing(obj, from, to, hostile, ring)` (handler 0x6712f0): the creatures that hold a slot of
/// `obj`'s melee ring between the angles `from` and `to` (degrees, turned by the creature's facing: 0x4d4d10 adds its
/// heading to both, `0x7cc4f0` walks the slots from the first to the last and collects each slot's occupant, id at
/// record +0xc, once). The shipped scripts always ask `(0, 360)` or `(0, 359.99)`, the whole ring. With `hostile` 1
/// the occupants that are not hostile to `obj` are dropped afterwards (0x64bb40 -> 0x64b900); `ring` (default 0) is
/// the index of the creature's ring (only ring 0 is ported). The occupants are the attackers the port's rings
/// ([`crate::melee`]) hold: an attacker takes its slots when it walks in and gives them up when it stops attacking or
/// leaves. The order is the slot order from the first slot. The earlier port read the two floats as a point's offset,
/// which put the query centre 360 m away.
fn get_creatures_in_melee_ring(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let from = ctx.params[1].as_float()?;
    let to = ctx.params[2].as_float()?;
    let hostile = ctx.params[3].as_int()? == 1;
    let ring = ctx.params.get(4).map_or(Ok(0), |p| p.as_int())?;
    let ids = match creature_param(world, ctx, 0) {
        Some(centre) if ring == 0 => {
            let heading = world
                .object(centre)
                .map_or(0.0, |o| crate::facing::script_angle_of(o.orientation, true));
            world.melee_ring_occupants(centre, heading + from, heading + to, hostile)
        }
        _ => Vec::new(),
    };
    ctx.ret = object_array(ids);
    Ok(())
}

/// `SetIndividualImpactAOEEvent(caster, target, ability, location, flag)`: see
/// [`World::queue_individual_impact`] (unverified: the handler is unread).
fn set_individual_impact_aoe_event(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let (Some(caster), Some(target)) = (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        let ability = ctx.params[2].as_int()?;
        world.queue_individual_impact(caster, target, ability, &ctx.params[3]);
    }
    Ok(())
}

/// `GetObjectsInShape(mask, shape, location, size1, size2, size3, flag)`: the objects of the
/// area that pass the object-type mask and lie in the shape around the location, nearest to the
/// location first. Shape 1 is the sphere (radius `size1`), the one call every area-of-effect
/// ability script makes (`spell_aoe_instant`: mask 32, shape 1, radius from `aoe_param1`).
/// Handler 0x670eb0 (shared with FilterObjectsInShape): shape 1 tests the distance in the x-y
/// plane only (the z term is multiplied by zero in 0x4eb340) against the radius plus the
/// object's own radius (the creature's vcall +0x9c is the appearance's `PerSpace`, exe 0x6a21a0: pass 68); shape 2 is a
/// cone/sector test (0x4eb3b0, decompiled in pass 638: size1 must lie in [0, 180) degrees and is the cone's FULL
/// width, the edges are the heading plus and minus `size1 * 0.5`; size2 is the length; the target counts with its
/// own body radius, `PerSpace` itself: the vcall +0x9c is 0x6a21a0, pass 68). `spell_cone` passes `aoe_param1` (35 for Flame Blast, Cone of Cold
/// and Shock) as size1 and `aoe_param2` (10) as size2: a 35 degree wide, 10 m long cone about the location's
/// orientation (an object at the apex is inside). The other shapes are not decoded and use the sphere of radius size1. The flag (the last argument, default 0)
/// skips dead objects in the engine (`IsDead` is tested when it is set).
fn get_objects_in_shape(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mask = ctx.params[0].as_int()? as u32;
    let candidates = world.objects_in_order();
    let found = in_shape(
        world,
        candidates,
        mask,
        (ctx.params[1].as_int()?, &ctx.params[2]),
        (ctx.params[3].as_float()?, ctx.params[4].as_float()?),
        ctx,
    );
    ctx.ret = object_array(found);
    Ok(())
}

/// `FilterObjectsInShape(objects, mask, shape, location, size1, size2, size3, flag)`: the same test as
/// GetObjectsInShape over the objects of the list (handler 0x670eb0 serves both ids; the list replaces the
/// area's objects), in the list's order.
fn filter_objects_in_shape(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let candidates: Vec<ObjectId> = match &ctx.params[0] {
        Variable::Array(array) => array
            .borrow()
            .iter()
            .filter_map(|v| v.as_object().ok())
            .collect(),
        _ => Vec::new(),
    };
    let mask = ctx.params[1].as_int()? as u32;
    let found = in_shape(
        world,
        candidates,
        mask,
        (ctx.params[2].as_int()?, &ctx.params[3]),
        (ctx.params[4].as_float()?, ctx.params[5].as_float()?),
        ctx,
    );
    ctx.ret = object_array(found);
    Ok(())
}

/// The candidates that pass the object-type mask and lie in the shape, in the candidates' order (the engine
/// does not sort: it removes the failing entries from the list in place). The optional last argument skips
/// dead objects.
fn in_shape(
    world: &mut World,
    candidates: Vec<ObjectId>,
    mask: u32,
    (shape, location): (i32, &Variable),
    (size1, size2): (f32, f32),
    ctx: &FunctionContext<'_>,
) -> Vec<ObjectId> {
    let exclude_dead = ctx
        .params
        .last()
        .filter(|_| ctx.params_specified > ctx.params.len().saturating_sub(1))
        .and_then(|v| v.as_int().ok())
        .is_some_and(|v| v != 0);
    // GetLocation makes the query module's location value, the action routines the actions one.
    let found = super::funcs_query::location_of(location)
        .map(|l| (l.position, l.orientation))
        .or_else(|| {
            crate::actions::location_of(location)
                .map(|l| (l.position, crate::facing::script_direction(l.facing, true)))
        });
    let Some((centre, axis)) = found else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for id in candidates {
        let Some(object) = world.object(id) else {
            continue;
        };
        if object.object_type & mask == 0 || object.object_type & object_type::AREA != 0 {
            continue;
        }
        let (position, is_creature) = (
            object.position,
            object.object_type & object_type::CREATURE != 0,
        );
        if exclude_dead && world.script.state.is_dead(id) {
            continue;
        }
        let d = [position[0] - centre[0], position[1] - centre[1]];
        let d2 = d[0] * d[0] + d[1] * d[1];
        // Both shapes count a target with its body radius: the creature's vcall +0x9c (0x6a21a0) returns the
        // appearance row's `PerSpace` (set by 0x748a40 from column hash 0xb04db298), the same value the melee reach
        // reads. Other object types are not read (radius 0).
        let radius = if is_creature {
            world.body_radius(id)
        } else {
            0.0
        };
        let inside = if shape == 2 {
            in_cone(d2, d, axis, size1, size2, radius)
        } else {
            // 0x4eb340: x-y distance strictly inside `radius + size1`.
            in_sphere(d2, size1, radius)
        };
        if inside {
            found.push(id);
        }
    }
    found
}

/// The sphere test, 0x4eb340: the squared x-y distance `d2` is strictly below `(radius + size)^2`.
fn in_sphere(d2: f32, size: f32, radius: f32) -> bool {
    d2 < (radius + size) * (radius + size)
}

/// Whether the offset `d` (squared length `d2`) from a cone's apex lies inside it, as 0x4eb3b0 tests a target of body
/// `radius`: the distance to the apex is within `length + radius` (0x4eb340), and the centre lies between the two edges,
/// which are the axis (the xy part of the location's orientation) turned by plus and minus half of `angle` degrees (the
/// FULL width, `param_5 * 0.5`), or lies within `radius` of an edge segment (0x4eb240 with the edge's end at `length`).
/// The apex itself is inside; an angle outside [0, 180) holds nothing.
fn in_cone(d2: f32, d: [f32; 2], axis: [f32; 3], angle: f32, length: f32, radius: f32) -> bool {
    if !(0.0..180.0).contains(&angle) || d2.sqrt() >= length + radius {
        return false;
    }
    let (dist, along) = (d2.sqrt(), (axis[0] * axis[0] + axis[1] * axis[1]).sqrt());
    if dist < 1e-3 || along < 1e-3 {
        return true;
    }
    let half = (angle * 0.5).to_radians();
    if (d[0] * axis[0] + d[1] * axis[1]) / (dist * along) >= half.cos() {
        return true;
    }
    let heading = axis[1].atan2(axis[0]);
    [heading + half, heading - half].into_iter().any(|a| {
        let e = [a.cos(), a.sin()];
        let t = (d[0] * e[0] + d[1] * e[1]).clamp(0.0, length);
        (d[0] - t * e[0]).powi(2) + (d[1] - t * e[1]).powi(2) <= radius * radius
    })
}

// --- Attack results (the scripted combat, see `rules::scripted`) -------------------------------

/// `SetAttackResult(attacker, result0, effect0, result1, effect1)`: store the result code and the
/// damage effect for each hand. Verified shape (handler 0x65de40, string 0xb09e44 pushed at
/// 0x678191): it reads an object, an int, an effect (object type 3), another int and effect;
/// for the creature it fills two records (hand 0 and hand 1) with the result and a copy of the
/// effect. The records are read back when the swing hits (`GetAttackImpactDamageEffect`).
fn set_attack_result(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    use crate::rules::scripted::HandResult;
    let Some(attacker) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let hand = |result: &Variable, effect: &Variable| -> Result<Option<HandResult>, Error> {
        Ok(Some(HandResult {
            result: result.as_int()?,
            effect: effect.clone(),
        }))
    };
    let slots = [
        hand(&ctx.params[1], &ctx.params[2])?,
        hand(&ctx.params[3], &ctx.params[4])?,
    ];
    world.rules.scripted.results.insert(attacker, slots);
    Ok(())
}

/// `GetAttackImpactDamageEffect(attacker, hand)`: the damage effect `SetAttackResult` stored for
/// the hand (verified, handler 0x65e180: it looks the creature up, takes the record of the hand
/// index through 0x7c3770 and returns a copy as an effect value). A null effect when none is stored.
fn get_attack_impact_damage_effect(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let hand = ctx.params[1].as_int()?.clamp(0, 1) as usize;
    ctx.ret = object_param(world, ctx, 0)
        .and_then(|id| world.rules.scripted.results.get(&id))
        .and_then(|slots| slots[hand].as_ref())
        .map_or(Variable::EngineType(None), |h| h.effect.clone());
    Ok(())
}

/// `GetWeaponStyle(creature)`: the creature's weapon style. The handler (case 354 of 0x668a20, then 0x6a3c30)
/// returns the word at +0x5c of the creature's combat record, which 0x7c3600 sets from the style 0x7c3500 picks
/// from the equipment (see [`crate::rules::Rules::weapon_style_code`]): 1 one weapon or weapon and shield, 2 two
/// weapons, 3 two-handed, 0 otherwise. The scripts compare it with 2 (dual weapons: they alternate hands with
/// COMBAT_LAST_WEAPON) and 3, and the attack time switches on 0/1, 2, 3.
fn get_weapon_style(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let style = creature_param(world, ctx, 0).map_or(0, |id| world.rules.weapon_style_code(id));
    ctx.ret = Variable::Int(style);
    Ok(())
}

/// `GetCurrentEffect()`: the effect of the APPLY_EFFECT / REMOVE_EFFECT event that is running
/// (`rules_core` calls it first in cases 33 and 34). A null effect outside those events.
fn get_current_effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = world
        .rules
        .scripted
        .current_effects
        .last()
        .map_or(Variable::EngineType(None), |(effect, _)| effect.clone());
    Ok(())
}

/// `SetIsCurrentEffectValid(valid)`: let the running effect event keep (1) or reject (0) the
/// effect. Unverified: the engine's handler was not read; the port rejects the effect when the
/// script clears the flag.
fn set_is_current_effect_valid(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let valid = ctx.params[0].as_int()? != 0;
    if let Some(current) = world.rules.scripted.current_effects.last_mut() {
        current.1 = valid;
    }
    Ok(())
}

/// `ApplyEffectModifyProperty(effect)` / `RemoveEffectModifyProperty(effect)`: `rules_core`'s
/// APPLY_EFFECT / REMOVE_EFFECT handlers call these for a property-modifying effect (type 1012),
/// so the engine's property store takes the modifier from the script. The port's effect set
/// applies and removes the modifier itself (`rules::effects`), so there is nothing to do here
/// (unverified: the handlers were not read).
fn apply_effect_modify_property(
    _world: &mut World,
    _ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    Ok(())
}

/// The `areadata` M2DA id and its `TargetLevel` column hash (exe 0x6a88f0 reads both).
const AREADATA: i32 = 225;
const TARGET_LEVEL: u32 = 0x39e0_446f;
/// The `TS_Material` M2DA id (the treasure system's material sheet).
const TS_MATERIAL: i32 = 199;

/// `ScaleEquippedItems(creature, level)`: set the material of the creature's worn items from the level (handler
/// 0x6664d0, the work in 0x6a88f0). Each worn item of the twelve slots (the active weapon set's weapons, the armour,
/// the accessories and the bite) whose base item shows a material gets the `TS_Material` cell (M2DA 199) in the row of
/// its `MaterialProgress` and the column `Material1` to `Material8` that `level / 3` names: an Iron blade of a level 20
/// creature becomes Dragonbone. The exe's `SetMaterial` (0x756540) re-applies the item's stat effects with the new
/// grade, which the port's `GetItemStat` does when it is asked. A `level` of 0 or less reads the area's `TargetLevel`
/// instead (`areadata`, by the area's `AREA_ID`).
///
/// It does nothing for a party member (the party's member test, 0x631830), and works once per creature: a later call
/// scales again only with a non-zero argument (the flag at creature+0xcc4). It also needs an area with an id, unless
/// the level is above 0. Not ported: the creature+0xbd4 test of the exe (not decoded). The call does not change an
/// item's properties: the powers that differ between a save and the blueprint come from the blueprint version.
fn scale_equipped_items(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(creature) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let argument = ctx.params[1].as_int()?;
    world.scale_equipped_items(creature, argument);
    Ok(())
}

impl World {
    /// `ScaleEquippedItems` for `creature` (see [`scale_equipped_items`]). Returns whether any item changed material.
    pub fn scale_equipped_items(&mut self, creature: ObjectId, argument: i32) -> bool {
        use crate::rules::items::{scaled_material, SCALED_SLOTS, SCALING_COLUMNS};
        const SCALED_FLAG: &str = "EquipmentScaled";
        if !self.rules.creatures.contains_key(&creature)
            || self.party_members().contains(&creature)
            || (self.game.int(creature, SCALED_FLAG) != 0 && argument == 0)
        {
            return false;
        }
        self.game.set_int(creature, SCALED_FLAG, 1);
        let area_id = self
            .object(creature)
            .and_then(|o| o.area.or(self.current_area()))
            .or_else(|| self.current_area())
            .and_then(|area| self.object(area))
            .and_then(
                |area| match area.vars.get_in(super::funcs_object::slot::INT, "AREA_ID") {
                    Some(Variable::Int(id)) => Some(*id),
                    _ => None,
                },
            )
            .unwrap_or(0);
        if area_id == 0 && argument <= 0 {
            return false;
        }
        let level = if argument > 0 {
            argument
        } else {
            super::funcs_m2da::m2da_int_by_hash(self, AREADATA, TARGET_LEVEL, area_id).unwrap_or(-1)
        };
        if crate::rules::items::scaling_tier(level).is_none() {
            return false;
        }
        let worn: Vec<ObjectId> = SCALED_SLOTS
            .iter()
            .filter_map(|slot| self.rules.creatures[&creature].inventory.equipped.get(slot))
            .copied()
            .collect();
        let mut changed = false;
        for item in worn {
            let Some(record) = self.rules.items.get(&item) else {
                continue;
            };
            let show = self
                .rules
                .tables()
                .base_item(record.base_item)
                .is_some_and(|base| base.show_material);
            let progression = self.game.int(item, "ItemMaterialProgression");
            let material = scaled_material(show, level, |tier| {
                super::funcs_m2da::m2da_int_by_hash(
                    self,
                    TS_MATERIAL,
                    SCALING_COLUMNS[tier],
                    progression,
                )
                .unwrap_or(0)
            });
            if let (Some(material), Some(record)) = (material, self.rules.items.get_mut(&item)) {
                changed |= record.material != material;
                record.material = material;
            }
        }
        changed
    }
}

/// `EnableWeaponTrail` and `SetLookAtEnabled`: animation and visual
/// settings that `rules_core` makes around an attack. The port has no animation state to set, so
/// they do nothing (unverified: the handlers were not read).
fn cosmetic(_world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    Ok(())
}

/// `Engine_ApplyEffectAtLocation(duration type, effect, location, seconds, creator, ability id)` (0x65c830, pass 471).
///
/// The handler pops the six arguments (creator default -1, ability default 0), looks the location's area up
/// (0x5d5960: no such area drops the effect), and, when a creator is given, requires that object to exist and to be
/// in that same area (0x65c7d0: a creature's area through its vtable +0xa0, any other object's through +0x8); a
/// creator that fails the test drops the effect, and OBJECT_INVALID makes the creator the area itself
/// (`FUN_0053cc40` of the area's id member). The setter 0x65c760 then keeps duration types 1 to 4 and 6 and turns
/// every other value into 3 (permanent), stores seconds times 1000 rounded for type 2, the creator (+0x40) and the
/// ability (+0x44); the location goes in effect parameters 0 (position) and 1 (orientation), and the effect is given
/// to the area's effect container (0x7a1a20). That container dispatches on the effect type: type 5 is the
/// area-of-effect handler 0x7a0230, type 4 the visual-effect handler 0x7a00a0 (visual only), types 1 to 11 have
/// their own handlers and the 1001 and up types take the generic path. Only type 5 is modelled here.
fn apply_effect_at_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(cell) = super::funcs_effect::effect_cell(&ctx.params[1]) else {
        return Ok(());
    };
    let effect = cell.borrow();
    if effect.kind == crate::rules::combat::SCREEN_SHAKE {
        // A shake at a location (pass 772): shakes the camera as the one on an object does
        let creator = ctx.params[4].as_object()?;
        world.screen_shake_effect(creator, ObjectId::INVALID, &effect.floats);
        return Ok(());
    }
    if effect.kind != 5 {
        // Location visual effects are not modeled by this gameplay AOE path.
        return Ok(());
    }
    let location = super::funcs_query::location_of(&ctx.params[2])
        .cloned()
        .or_else(|| {
            crate::actions::location_of(&ctx.params[2]).map(|location| {
                super::funcs_query::Location {
                    area: location.area,
                    position: location.position,
                    orientation: crate::facing::script_direction(location.facing, true),
                }
            })
        });
    let Some(location) = location else {
        return Ok(());
    };
    let given = ctx.params[4].as_object()?;
    // OBJECT_INVALID makes the area itself the creator (0x65c830: `FUN_0053cc40` of the area's id member).
    let creator = if given == ObjectId::INVALID {
        location.area
    } else {
        given
    };
    if given != ObjectId::INVALID && !creator_in_area(world, creator, location.area) {
        // 0x65c7d0 failed: the engine releases the effect and nothing is made.
        return Ok(());
    }
    let application = crate::aoe::Application {
        creator,
        ability: ctx.params[5].as_int()?,
        // The setter's normalisation (0x65c760): only 1 to 4 and 6 are kept, the rest is permanent.
        duration_type: crate::rules::effects::DurationType::engine_value(ctx.params[0].as_int()?),
        seconds: ctx.params[3].as_float()?,
    };
    let created = world
        .create_location_aoe(&effect, &location, application)
        .is_some();
    drop(effect);
    if created {
        let mut effect = cell.borrow_mut();
        effect.creator = application.creator;
        effect.ability_id = application.ability;
        effect.duration_type = application.duration_type;
    }
    Ok(())
}

/// 0x65c7d0: the creator exists and is in the location's area. An object with no area (a bare test world) passes.
fn creator_in_area(world: &World, creator: ObjectId, area: ObjectId) -> bool {
    world
        .object(creator)
        .is_some_and(|o| o.area.is_none_or(|a| a == area))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::combat::MAIN_HAND_SLOT;
    use crate::rules::items::{Inventory, Item};
    use crate::rules::tables::testing::table;
    use crate::rules::tables::Tables;
    use crate::rules::Rules;
    use crate::script::host::testing::invoke;
    use crate::script::host::DaHost;

    /// Rules with one weapon base item (id 2: a longsword) and the creature and item records a
    /// test needs.
    fn tables() -> Tables {
        Tables::from_source(|name| match name {
            "bitm_base" => Some(table(
                "2DA V2.0\n\n  ID Label CombatRating StrengthModifier BaseDamage\n\
                 2 Longsword 2 1 7\n\
                 3 Dagger 1.5 1 1\n",
            )),
            _ => None,
        })
    }

    /// Add a longsword (base item 2) as an item object `item`, equipped in `slot` of `who`.
    fn equip_longsword(world: &mut World, who: ObjectId, item: ObjectId, slot: u32) {
        world.rules.items.insert(
            item,
            Item {
                base_item: 2,
                ..Default::default()
            },
        );
        let creature = world.rules.creatures.entry(who).or_default();
        creature.inventory = Inventory {
            carried: vec![item],
            ..Default::default()
        };
        assert!(creature.inventory.equip(item, slot));
    }

    fn fresh() -> World {
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables());
        world
    }

    fn float(value: Variable) -> f32 {
        match value {
            Variable::Float(v) => v,
            other => panic!("expected a float, got {other:?}"),
        }
    }

    fn int(value: Variable) -> i32 {
        value.as_int().expect("int")
    }

    /// Give `who` the items `(object, base item, slot)`, carried and equipped, after registering the base items
    /// (id, item type, equippable slots): a longsword (melee, either hand), a greatsword (melee, main hand only),
    /// a shield and a bow.
    fn wield_in_world(world: &mut World, who: ObjectId, items: &[(u32, i32, u32)]) {
        use crate::rules::items::BaseItemDef;
        for (id, item_type, equippable_slots) in [(2, 2, 3), (5, 2, 1), (6, 3, 2), (19, 6, 1)] {
            world.rules.tables.base_items.insert(
                id,
                BaseItemDef {
                    id,
                    item_type,
                    equippable_slots,
                    ..Default::default()
                },
            );
        }
        world.rules.creatures.entry(who).or_default();
        for &(object, base_item, slot) in items {
            let object = ObjectId(object);
            world.rules.items.insert(
                object,
                Item {
                    base_item,
                    ..Default::default()
                },
            );
            let creature = world.rules.creatures.get_mut(&who).unwrap();
            creature.inventory.carried.push(object);
            assert!(creature.inventory.equip(object, slot));
        }
    }

    /// `GetWeaponStyle` reads the combat record's +0x5c, which 0x7c3600 sets from the style 0x7c3500 picks: a melee
    /// main-hand weapon that fits the main hand only is two-handed (3); else a melee weapon with a melee off hand
    /// is dual (2), with a shield or alone it is 1 (one-handed); a bow, a staff, a bare hand or any other pairing
    /// is 0.
    #[test]
    fn get_weapon_style_follows_the_style_the_exe_picks_from_the_equipment() {
        let style = |items: &[(u32, i32, u32)]| {
            let mut world = fresh();
            let pc = world.create_fake_pc();
            wield_in_world(&mut world, pc, items);
            let mut host = DaHost::dao(&mut world);
            int(invoke(
                &mut host,
                "GetWeaponStyle",
                vec![Variable::Object(pc)],
            ))
        };
        assert_eq!(style(&[]), 0, "bare handed");
        assert_eq!(style(&[(0x601, 2, 0)]), 1, "one longsword");
        assert_eq!(
            style(&[(0x601, 2, 0), (0x602, 6, 1)]),
            1,
            "sword and shield"
        );
        assert_eq!(style(&[(0x601, 2, 0), (0x602, 2, 1)]), 2, "two swords");
        assert_eq!(style(&[(0x611, 5, 0)]), 3, "greatsword");
        assert_eq!(
            style(&[(0x611, 5, 0), (0x602, 6, 1)]),
            3,
            "greatsword and shield"
        );
        assert_eq!(style(&[(0x621, 19, 0)]), 0, "bow");
        assert_eq!(style(&[(0x601, 2, 0), (0x621, 19, 1)]), 0, "sword and bow");
    }

    #[test]
    fn weapon_routines_read_the_main_hand_base_item_row() {
        let mut world = fresh();
        let pc = world.create_fake_pc();
        equip_longsword(&mut world, pc, ObjectId(0x500), MAIN_HAND_SLOT);
        let mut host = DaHost::dao(&mut world);
        let obj = Variable::Object(pc);
        assert_eq!(
            int(invoke(
                &mut host,
                "GetWeaponBaseDamage",
                vec![obj.clone(), Variable::Int(1)]
            )),
            7
        );
        // The engine's handler never reaches the column: always -0.1.
        assert_eq!(
            float(invoke(
                &mut host,
                "GetWeaponStrengthModifier",
                vec![obj.clone(), Variable::Int(1)]
            )),
            NOT_A_CREATURE_FLOAT
        );
        assert_eq!(
            float(invoke(
                &mut host,
                "GetWeaponAttackRating",
                vec![obj.clone(), Variable::Int(1)]
            )),
            2.0
        );
        // The other hand is empty.
        assert_eq!(
            int(invoke(
                &mut host,
                "GetWeaponBaseDamage",
                vec![obj, Variable::Int(2)]
            )),
            0
        );
    }

    #[test]
    fn weapon_routines_give_the_engine_defaults_for_a_non_creature() {
        let mut world = fresh();
        let door = world.insert(crate::world::Object::new(object_type::PLACEABLE, "door"));
        let mut host = DaHost::dao(&mut world);
        let obj = Variable::Object(door);
        assert_eq!(
            float(invoke(
                &mut host,
                "GetWeaponAttackRating",
                vec![obj.clone(), Variable::Int(1)]
            )),
            NOT_A_CREATURE_FLOAT
        );
        assert_eq!(
            int(invoke(
                &mut host,
                "GetWeaponBaseDamage",
                vec![obj, Variable::Int(1)]
            )),
            NOT_A_CREATURE_INT
        );
    }

    #[test]
    fn armor_penetration_needs_two_creatures_and_the_column_is_missing_from_bitm_base() {
        let mut world = fresh();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        equip_longsword(&mut world, attacker, ObjectId(0x500), MAIN_HAND_SLOT);
        let mut host = DaHost::dao(&mut world);
        let pen = |host: &mut DaHost<'_>, a: ObjectId, t: ObjectId| {
            float(invoke(
                host,
                "GetWeaponArmorPenetration",
                vec![Variable::Object(a), Variable::Object(t), Variable::Int(1)],
            ))
        };
        assert_eq!(pen(&mut host, attacker, target), 0.0);
        assert_eq!(
            pen(&mut host, attacker, ObjectId(0x7fff_0000)),
            NOT_A_CREATURE_FLOAT
        );
    }

    #[test]
    fn the_weapon_set_is_an_index_and_minus_one_cycles() {
        let mut world = fresh();
        let pc = world.create_fake_pc();
        let mut host = DaHost::dao(&mut world);
        let obj = Variable::Object(pc);
        let set =
            |host: &mut DaHost<'_>| int(invoke(host, "GetActiveWeaponSet", vec![obj.clone()]));
        let switch = |host: &mut DaHost<'_>, to: i32| {
            invoke(
                host,
                "SwitchWeaponSet",
                vec![obj.clone(), Variable::Int(to)],
            );
        };
        assert_eq!(set(&mut host), 0);
        switch(&mut host, 1);
        assert_eq!(set(&mut host), 1);
        // -1 is the next set, wrapping (handler 0x6a8fa0).
        switch(&mut host, -1);
        assert_eq!(set(&mut host), 0);
        switch(&mut host, -1);
        assert_eq!(set(&mut host), 1);
        // A value that is not a set leaves the set as it was.
        switch(&mut host, 7);
        switch(&mut host, 2);
        assert_eq!(set(&mut host), 1);
    }

    #[test]
    fn combat_state_is_recorded_on_the_creature() {
        let mut world = fresh();
        let pc = world.create_fake_pc();
        {
            let mut host = DaHost::dao(&mut world);
            invoke(
                &mut host,
                "SetCombatState",
                vec![Variable::Object(pc), Variable::Int(3)],
            );
        }
        assert_eq!(world.rules.creatures[&pc].combat_state, 3);
    }

    #[test]
    fn the_melee_ring_holds_the_attackers_that_took_a_slot() {
        let mut world = fresh();
        let centre = world.create_fake_pc();
        let near = world.create_fake_pc();
        let far = world.create_fake_pc();
        let friend = world.create_fake_pc();
        world.object_mut(near).unwrap().position = [1.0, 0.0, 0.0];
        world.object_mut(far).unwrap().position = [9.0, 0.0, 0.0];
        world.object_mut(friend).unwrap().position = [0.5, 0.0, 0.0];
        // The centre and `friend` share group 1; `near` and `far` are in group 2, so hostile.
        world.script.state.cache_group(centre, 1);
        world.script.state.cache_group(friend, 1);
        world.script.state.cache_group(near, 2);
        world.script.state.cache_group(far, 2);
        world.script.factions.insert((1, 2), 1);
        // `near` and `friend` walked in to the centre's ring; `far` never asked for a slot.
        for id in [near, friend] {
            let attack = crate::actions::new_command(
                crate::actions::CommandType::Attack,
                crate::actions::Body::Attack { target: centre },
            );
            world.add_command(id, &attack, false, false, None);
            world.melee_place(id, centre);
        }
        let mut host = DaHost::dao(&mut world);
        let ring = |host: &mut DaHost<'_>, from: f32, to: f32, flag: i32| {
            let value = invoke(
                host,
                "GetCreaturesInMeleeRing",
                vec![
                    Variable::Object(centre),
                    Variable::Float(from),
                    Variable::Float(to),
                    Variable::Int(flag),
                    Variable::Int(0),
                ],
            );
            let Variable::Array(array) = value else {
                panic!("expected an array");
            };
            let elems = array.borrow();
            elems
                .iter()
                .map(|v| v.as_object().unwrap())
                .collect::<Vec<_>>()
        };
        let all = ring(&mut host, 0.0, 360.0, 0);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&near) && all.contains(&friend));
        assert_eq!(ring(&mut host, 0.0, 360.0, 1), vec![near]);
        assert_eq!(ring(&mut host, 0.0, 359.99, 1), vec![near]);
        assert!(!all.contains(&far), "it holds no slot");
        // An empty range holds nobody.
        assert!(ring(&mut host, 40.0, 40.0, 0).is_empty());
    }

    #[test]
    fn a_sphere_counts_the_targets_body_radius() {
        // Fireball radius 4 (hypothetical size): a target 4.4 m off is out for a point and in for a 0.5 m body.
        assert!(!super::in_sphere(4.4 * 4.4, 4.0, 0.0));
        assert!(super::in_sphere(4.4 * 4.4, 4.0, 0.5));
        assert!(
            !super::in_sphere(16.0, 4.0, 0.0),
            "strictly inside, as 0x4eb340"
        );
    }

    #[test]
    fn a_cone_holds_what_is_ahead_inside_its_length_and_angle() {
        // Flame Blast: 35 degrees wide (half-angle 17.5, exe 0x4eb3b0), length 10, aimed along +X
        let inside = |x: f32, y: f32| {
            super::in_cone(x * x + y * y, [x, y], [1.0, 0.0, 0.0], 35.0, 10.0, 0.0)
        };
        assert!(inside(3.0, 0.0), "straight ahead");
        assert!(inside(5.0, 1.5), "within the half-angle (16.7 degrees)");
        assert!(
            !inside(5.0, 3.0),
            "31 degrees is outside the 17.5 half-angle"
        );
        assert!(!inside(3.0, 3.0), "45 degrees is outside");
        assert!(!inside(-3.0, 0.0), "behind");
        // A target of body radius 0.6 is held by the cone's edge as well: 5 m ahead and 2.0 m aside is 21.8 degrees off the
        // axis (outside the 17.5 half-angle) but 0.5 m from the edge ray.
        let wide = |x: f32, y: f32, r: f32| {
            super::in_cone(x * x + y * y, [x, y], [1.0, 0.0, 0.0], 35.0, 10.0, r)
        };
        assert!(
            !wide(5.0, 2.0, 0.0) && wide(5.0, 2.0, 0.6),
            "the radius widens the edge"
        );
        assert!(
            wide(10.5, 0.0, 0.6) && !wide(10.7, 0.0, 0.6),
            "and the length"
        );
        assert!(!inside(11.0, 0.0), "past the length");
        assert!(inside(0.0, 0.0), "the apex");
    }
}
