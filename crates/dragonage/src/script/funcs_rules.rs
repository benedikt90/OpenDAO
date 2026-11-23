//! Rules routines: creature properties and pools, abilities and class ranks, effects, items, and
//! damage. They run over the rules layer in [`crate::rules`].
//!
//! Each routine states in its doc what it does and what is unverified. The engine's behaviour is
//! checked where REA could reach it: Engine_ApplyEffectOnObject (ACTION 597, handler 0x65ca20)
//! takes the duration type, effect, target, duration, creator and flags, and kills the target
//! when the effect is a death effect. GetCreatureProperty and GetCreatureAttribute share the native
//! selector dispatch at 0x66cf60.

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use std::cell::RefCell;

use super::funcs_effect::{
    effect_cell, handle, set_effect_engine_integer, set_effect_float, Effect,
};
use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::EventType;
use crate::rules::effects::{Applied, DurationType, EffectSpec, DAMAGE, DEATH, MOVEMENT_SPEED};

/// The stealth skill's ability id (`skill_stealth`).
const STEALTH_ABILITY: i32 = 100075;
use crate::rules::stats::CreatureRules;
use crate::rules::tables::{PropertyKind, EXPERIENCE, HEALTH, MANA_STAMINA};
use crate::rules::{PROPERTY_BASE, PROPERTY_CURRENT, PROPERTY_MAX, PROPERTY_VALUE};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetCreatureProperty", get_creature_property),
    ("SetCreatureProperty", set_creature_property),
    ("UpdateCreatureProperty", update_creature_property),
    ("GetCreaturePropertyType", get_creature_property_type),
    ("ClearCreatureProperties", clear_creature_properties),
    ("GetCreatureAttribute", get_creature_attribute),
    ("GetHealth", get_health),
    ("Deprecated_GetMaxHealth", get_max_health),
    ("SetMaxHealth", set_max_health),
    ("GetCreatureStamina", get_creature_stamina),
    ("SetCreatureStamina", set_creature_stamina),
    ("GetCreatureMaxStamina", get_creature_max_stamina),
    ("SetCreatureMaxStamina", set_creature_max_stamina),
    ("GetCreatureMana", get_creature_mana),
    ("SetCreatureMana", set_creature_mana),
    ("GetCreatureMaxMana", get_creature_max_mana),
    ("SetCreatureMaxMana", set_creature_max_mana),
    ("HasAbility", has_ability),
    ("AddAbility", add_ability),
    ("RemoveAbility", remove_ability),
    ("CharGen_ClearAbilityList", char_gen_clear_ability_list),
    ("GetClassRank", get_class_rank),
    ("SetClassRank", set_class_rank),
    ("SetDead", set_dead),
    ("SetAttackDuration", set_attack_duration),
    ("SetAimLoopDuration", set_aim_loop_duration),
    ("SignalDamage", signal_damage),
    ("Engine_ApplyEffectOnObject", apply_effect_on_object),
    ("Engine_ApplyEffectOnParty", apply_effect_on_party),
    ("RemoveEffect", remove_effect),
    ("RemoveAllEffects", remove_all_effects),
    ("HasDeathEffect", has_death_effect),
    ("IsEffectValid", is_effect_valid),
    ("GetEffectType", get_effect_type),
    ("GetEffectCreator", get_effect_creator),
    ("GetEffectID", get_effect_id),
    ("GetEffectDurationType", get_effect_duration_type),
    ("GetEffectInteger", get_effect_integer),
    ("GetEffectFloat", get_effect_float),
    ("SetEffectFloat", set_effect_float),
    ("SetEffectEngineInteger", set_effect_engine_integer),
    ("GetEffectObject", get_effect_object),
    ("SetEffectObject", set_effect_object),
    ("GetEffectString", get_effect_string),
    ("SetEffectString", set_effect_string),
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

/// The creature record of `id`, loaded from its blueprint on first use. None for a missing
/// object or one that is not a creature.
fn creature_mut(world: &mut World, id: ObjectId) -> Option<&mut CreatureRules> {
    if world.ensure_creature(id) {
        world.rules.creatures.get_mut(&id)
    } else {
        None
    }
}

/// Whether a property is a depletable pool.
fn is_pool(world: &World, prop: i32) -> bool {
    world.rules.is_depletable(prop)
}

// --- Properties -------------------------------------------------------------------------------

/// The script selectors at 0x66cf60 call vtable slots +0x0c, +0x14, +0x24 and +0x18.
/// Only a depletable has a current value. Attributes and depletables expose their modifier
/// through slot +0x18. Internal pool accessors use a separate convention for maximum.
fn script_property(world: &mut World, ctx: &FunctionContext<'_>) -> Result<f32, Error> {
    let prop = ctx.params[1].as_int()?;
    let sub = ctx.params[2].as_int()?;
    let Some(id) = object_param(world, ctx, 0).filter(|&id| is_creature(world, id)) else {
        return Ok(-1.0);
    };
    if !(1..=4).contains(&sub) || !world.ensure_creature(id) {
        return Ok(-1.0);
    }
    let kind = world.rules.tables().property(prop).map(|p| p.kind);
    Ok(match (sub, kind) {
        (PROPERTY_CURRENT, Some(PropertyKind::Attribute | PropertyKind::Simple)) => -1.0,
        (PROPERTY_CURRENT, Some(PropertyKind::Depletable)) => world.rules.script_current(id, prop),
        (4, Some(PropertyKind::Attribute | PropertyKind::Depletable)) => {
            world.rules.modifier(id, prop)
        }
        (4, Some(PropertyKind::Simple)) => 0.0,
        _ => world.rules.sub_value(id, prop, sub),
    })
}

fn get_creature_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Float(script_property(world, ctx)?);
    Ok(())
}

/// Writes a property. For a depletable pool the value sub-property sets the current value, and
/// every other write sets the base.
fn write_property(world: &mut World, id: ObjectId, prop: i32, sub: i32, value: f32) {
    if !world.ensure_creature(id) {
        return;
    }
    if (sub == PROPERTY_VALUE || sub == PROPERTY_CURRENT) && is_pool(world, prop) {
        let before = world.rules.current(id, prop);
        world.rules.set_current(id, prop, value);
        if prop == HEALTH {
            // A script's lower health is a damage (the damage ledger, `DAO_DAMAGE_LEDGER`)
            let after = world.rules.current(id, prop);
            world.log_damage(id, before - value, before, after, "script");
        }
    } else {
        // Experience is only stored: the reward code (addxp) grants the points and sets CanLevelUp
        // itself, and Level rises when the level-up is finished (see `World::finish_level_up`).
        if prop == EXPERIENCE && std::env::var_os("DAO_XP_LOG").is_some() {
            // The XP ledger (`DAO_XP_LOG=1`): every script write of Experience, with the script chain
            eprintln!(
                "[xp] {id:?} {} {} -> {value} (sub {sub}) in {}",
                world.object(id).map_or("?", |o| o.resref.as_str()),
                world.rules.base(id, prop),
                world.script_stack.join(" > ")
            );
        }
        world.rules.set_base(id, prop, value);
    }
}

/// Set (0x669890) and Update (0x6699c0) dispatch to different slots of the property object's
/// vtable. Only pools own a current; attributes and pools own a modifier. A pool's base and
/// modifier setters reclamp its previous current (0x79c860, 0x79c890, 0x79c8b0).
fn change_script_property(
    world: &mut World,
    ctx: &FunctionContext<'_>,
    update: bool,
) -> Result<(), Error> {
    let prop = ctx.params[1].as_int()?;
    let amount = ctx.params[2].as_float()?;
    let sub = ctx.params[3].as_int()?;
    let Some(id) = object_param(world, ctx, 0).filter(|&id| is_creature(world, id)) else {
        return Ok(());
    };
    let Some(kind) = world.rules.tables().property(prop).map(|def| def.kind) else {
        return Ok(());
    };
    if !world.ensure_creature(id) {
        return Ok(());
    }
    use PropertyKind::{Attribute, Depletable, Simple};
    let previous_current = (kind == Depletable).then(|| world.rules.script_current(id, prop));
    let mut requested_current = previous_current;
    match (sub, kind) {
        (1 | 2, Simple | Attribute | Depletable) if !update => {
            write_property(world, id, prop, PROPERTY_BASE, amount);
        }
        (3, Depletable) => {
            requested_current =
                previous_current.map(|before| if update { before + amount } else { amount });
        }
        (4, Attribute | Depletable) => {
            let modifier = if update {
                world.rules.modifier(id, prop) + amount
            } else {
                amount
            };
            world.rules.set_modifier(id, prop, modifier);
        }
        _ => return Ok(()),
    }
    if let (Some(before), Some(requested)) = (previous_current, requested_current) {
        // Engine_SetImmortal (0x6ad130) sets Health's floor, vtable +0x30, to 1 or 0.
        let floor = if prop == HEALTH && world.is_immortal(id) {
            1.0
        } else {
            0.0
        };
        let after = world
            .rules
            .set_script_current(id, prop, before, requested, floor);
        if prop == HEALTH {
            world.log_damage(id, before - after, before, after, "script");
        }
    }
    Ok(())
}

fn set_creature_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    change_script_property(world, ctx, false)
}

fn update_creature_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    change_script_property(world, ctx, true)
}

/// `GetCreaturePropertyType(obj, prop)` (0x66d120): for a creature, the creature's property holder (0x66c770: ids
/// below 1000 in one vector, 1000 to 1999 in a second, 2000 and up in a global table) hands out the property object
/// and its vtable slot 0 answers a constant per class: `CreaturePropertyAttribute` 1 (0x79b310),
/// `CreaturePropertySimple` 2 (0x4ccae0), `CreaturePropertyDepletable` 3 (0x4ce240), `CreaturePropertyDerived` 4
/// (0xa11120). No creature or no property object gives 0. The scripts test `== 3` before they set a pool's current
/// value (sub 3), so 3 is the depletable; the port had Attribute 1, Depletable 2, Simple 3, which sent Level and
/// Experience down the pool branch. The derived class has no type in the properties sheet; those ids answer 0 here.
fn get_creature_property_type(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let prop = ctx.params[1].as_int()?;
    let creature = object_param(world, ctx, 0).filter(|&id| is_creature(world, id));
    let kind = creature.and_then(|_| world.rules.tables().property(prop).map(|d| d.kind));
    let code = match kind {
        Some(PropertyKind::Attribute) => 1,
        Some(PropertyKind::Simple) => 2,
        Some(PropertyKind::Depletable) => 3,
        _ => 0,
    };
    ctx.ret = Variable::Int(code);
    Ok(())
}

/// `ClearCreatureProperties(obj)`: drop every base and current value a script set, so the
/// derived values apply again.
fn clear_creature_properties(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(creature) = creature_mut(world, id) {
            creature.bases.clear();
            creature.current.clear();
        }
    }
    Ok(())
}

/// 0x66d0a0 truncates the result of the shared property reader to an integer.
fn get_creature_attribute(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(script_property(world, ctx)? as i32);
    Ok(())
}

/// Reads one sub-property of a property as an int. The handlers (0x65a1e0 GetHealth, 0x66cc30 GetCreatureStamina)
/// start at -1 for an object that is not a creature and truncate the float they read (`_ftol`).
fn property_int(world: &mut World, ctx: &FunctionContext<'_>, prop: i32, sub: i32) -> Variable {
    let value = match object_param(world, ctx, 0).filter(|&id| is_creature(world, id)) {
        Some(id) => world.creature_property(id, prop, sub),
        None => -1.0,
    };
    Variable::Int(value as i32)
}

/// True if the object exists and is a creature.
fn is_creature(world: &World, id: ObjectId) -> bool {
    world
        .object(id)
        .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
}

/// `GetHealth(object)` (0x65a1e0): virtual +0x120 of the object's data component, -1 without one. A
/// creature answers its health property (truncated); a placeable answers what SetPlaceableHealth or a blow left,
/// else its UTP `Health` (pass 704: the Alienage attackers' AI reads the closed gate's, 150, and a -1 there read as
/// "gate down" from the first tick).
fn get_health(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let placeable = object_param(world, ctx, 0).and_then(|id| world.placeable_health(id));
    ctx.ret = match placeable {
        Some(health) => Variable::Int(health),
        None => property_int(world, ctx, HEALTH, PROPERTY_VALUE),
    };
    Ok(())
}

fn get_max_health(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match object_param(world, ctx, 0).and_then(|id| world.placeable_max_health(id)) {
        Some(maximum) => Variable::Int(maximum),
        None => property_int(world, ctx, HEALTH, PROPERTY_MAX),
    };
    Ok(())
}

/// The original passes a signed short to the data component’s maximum-health setter.
fn set_max_health(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        let maximum = i32::from(value as i16);
        if world
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0)
        {
            world.creation.placeable_max_health.insert(id, maximum);
        } else {
            write_property(world, id, HEALTH, PROPERTY_BASE, maximum as f32);
        }
    }
    Ok(())
}

/// The mana and stamina pool. This port keeps one pool for both (NOTES.md, unverified).
fn get_pool(world: &mut World, ctx: &mut FunctionContext<'_>, sub: i32) -> Result<(), Error> {
    ctx.ret = property_int(world, ctx, MANA_STAMINA, sub);
    Ok(())
}

fn set_pool_current(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        write_property(world, id, MANA_STAMINA, PROPERTY_VALUE, value as f32);
    }
    Ok(())
}

fn set_pool_max(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        write_property(world, id, MANA_STAMINA, PROPERTY_BASE, value as f32);
    }
    Ok(())
}

fn get_creature_stamina(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    get_pool(world, ctx, PROPERTY_VALUE)
}

fn set_creature_stamina(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    set_pool_current(world, ctx)
}

fn get_creature_max_stamina(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    get_pool(world, ctx, PROPERTY_MAX)
}

fn set_creature_max_stamina(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    set_pool_max(world, ctx)
}

fn get_creature_mana(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    get_pool(world, ctx, PROPERTY_VALUE)
}

fn set_creature_mana(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    set_pool_current(world, ctx)
}

fn get_creature_max_mana(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    get_pool(world, ctx, PROPERTY_MAX)
}

fn set_creature_max_mana(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    set_pool_max(world, ctx)
}

// --- Abilities, classes and state -------------------------------------------------------------

/// `HasAbility(creature, ability id)` / `AddAbility` / `RemoveAbility` (one handler, 0x669ab0): the ability id
/// must be above 0, the creature must exist and the Abilities sheet (M2DA 1) must have a row for the id
/// (its `AbilityType`, column hash 0xe1a8f4ea); otherwise Has answers 0 and the others do nothing. Add and
/// Remove also do nothing for an ability whose `AbilityType` is 4. The routine's lookup (0xa2ccc0) fails with
/// no sheet as with no row, so a creature owns nothing without the sheet.
fn can_change_ability(world: &mut World, ability: i32) -> bool {
    if ability <= 0 {
        return false;
    }
    match super::funcs_m2da::ability_lookup(world, ability) {
        super::funcs_m2da::AbilityLookup::NoSheet => false,
        super::funcs_m2da::AbilityLookup::Missing => false,
        super::funcs_m2da::AbilityLookup::Type(kind) => kind != 4,
    }
}

fn has_ability(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    use super::funcs_m2da::{ability_lookup, AbilityLookup};
    let kind = ability_lookup(world, ability);
    let has = match (object_param(world, ctx, 0), kind) {
        (Some(id), AbilityLookup::Type(4)) if world.ensure_creature(id) => {
            world.item_abilities_for(id).binary_search(&ability).is_ok()
        }
        (Some(id), AbilityLookup::Type(_)) if ability > 0 => world
            .rules
            .creatures
            .get(&id)
            .is_some_and(|c| c.abilities.contains(&ability)),
        _ => false,
    };
    ctx.ret = Variable::Int(has as i32);
    Ok(())
}

fn add_ability(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    if std::env::var_os("DAO_PLOT_LOG").is_some() {
        eprintln!(
            "[ability] AddAbility {ability} to {:?} in {}",
            ctx.params[0],
            world.script_stack.last().map_or("?", String::as_str)
        );
    }
    let usable = can_change_ability(world, ability);
    if let Some(id) = object_param(world, ctx, 0).filter(|_| usable) {
        if let Some(creature) = creature_mut(world, id) {
            if !creature.abilities.contains(&ability) {
                creature.abilities.push(ability);
            }
        }
    }
    Ok(())
}

fn remove_ability(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[1].as_int()?;
    let usable = can_change_ability(world, ability);
    if let Some(id) = object_param(world, ctx, 0).filter(|_| usable) {
        let owned = creature_mut(world, id).is_some_and(|c| c.abilities.contains(&ability));
        if owned {
            let item_ability = matches!(
                super::funcs_m2da::ability_lookup(world, ability),
                super::funcs_m2da::AbilityLookup::Type(4)
            );
            remove_owned_ability(world, id, ability, item_ability);
        }
    }
    Ok(())
}

/// 0x71ef00 removes learned quickbar shortcuts and 0x71e0d0 cancels queued
/// UseAbility commands whose integer parameter 0 is the removed ability.
fn remove_owned_ability(world: &mut World, id: ObjectId, ability: i32, item_ability: bool) {
    if let Some(creature) = world.rules.creatures.get_mut(&id) {
        creature.abilities.retain(|&a| a != ability);
    }
    if !item_ability {
        for slot in 0..crate::quickbar::QUICK_SLOTS {
            let key = (id, slot);
            if world.game.quickslots.get(&key) == Some(&ability) {
                world.game.quickslots.insert(key, 0);
                world.game.quick_items.remove(&key);
            }
        }
    }
    for command in world.command_queue(id) {
        let matches = matches!(&command.borrow().body,
            crate::actions::Body::Ability(usage) if usage.ability == ability);
        if matches {
            world.cancel_command(id, &command);
        }
    }
}

/// `CharGen_ClearAbilityList(creature, kind = 0)` (0x66a0d0, pass 471). The handler needs a creature (0x5d58c0) and
/// then calls 0x71f160 on the creature's ability component (`creature+0x7d0`): a kind of 0 empties the lists of kinds
/// 1, 2 and 3, a kind of 1 to 3 empties that list, any other kind (4 and up, negative) does nothing, and kind 4 (item
/// abilities) is never emptied. The lists are the creature's abilities by `AbilityType` (talents 1, spells 2, skills
/// 3: `AddAbility` stores an ability in the list of its sheet type, 0x71eac0 through 0x719990). Each entry goes
/// through the removal 0x71ef00, the one `RemoveAbility` uses: the ability's passive property modifiers are taken
/// back (0x71b600; the port reads them off the list), its quickbar slots are cleared, and the commands that use it
/// are cancelled (0x71e0d0). It does not remove effects: the modal sustains the abilities applied stay until their
/// own scripts remove them. The scripts that call it (the class scripts, `sys_chargen`, `player_core`,
/// `creature_core`, traps) clear all three kinds in a row before they grant the abilities again.
fn char_gen_clear_ability_list(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let kind = ctx.params[1].as_int()?;
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let kinds: &[i32] = match kind {
        0 => &[1, 2, 3],
        1 => &[1],
        2 => &[2],
        3 => &[3],
        _ => return Ok(()),
    };
    if !world.ensure_creature(id) {
        return Ok(());
    }
    let owned = world
        .rules
        .creatures
        .get(&id)
        .map(|c| c.abilities.clone())
        .unwrap_or_default();
    let cleared: Vec<i32> = owned
        .into_iter()
        .filter(|&ability| {
            matches!(
                super::funcs_m2da::ability_lookup(world, ability),
                super::funcs_m2da::AbilityLookup::Type(t) if kinds.contains(&t)
            )
        })
        .collect();
    for ability in cleared {
        remove_owned_ability(world, id, ability, false);
    }
    Ok(())
}

fn get_class_rank(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let class = ctx.params[1].as_int()?;
    let rank = match object_param(world, ctx, 0) {
        Some(id) => world
            .rules
            .creatures
            .get(&id)
            .and_then(|c| c.class_ranks.get(&class).copied())
            .unwrap_or(0),
        None => 0,
    };
    ctx.ret = Variable::Int(rank);
    Ok(())
}

fn set_class_rank(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let class = ctx.params[1].as_int()?;
    let rank = ctx.params[2].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(creature) = creature_mut(world, id) {
            creature.class_ranks.insert(class, rank);
        }
    }
    Ok(())
}

/// Marks the object dead or alive, for IsDead. It does not change the health.
fn set_dead(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.script.state.mark_dead(id, flag != 0);
    }
    Ok(())
}

fn set_attack_duration(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let seconds = ctx.params[1].as_float()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(creature) = creature_mut(world, id) {
            creature.attack_duration = Some(seconds.max(0.0));
        }
    }
    Ok(())
}

/// `SetAimLoopDuration(attacker, seconds)`: the aim time before a ranged attack's shot. The exe
/// writes it to the attack record's +0x60 (routine 394 and 353 share handler 0x659d30).
fn set_aim_loop_duration(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let seconds = ctx.params[1].as_float()?;
    if let Some(id) = object_param(world, ctx, 0) {
        if let Some(creature) = creature_mut(world, id) {
            creature.aim_loop_duration = Some(seconds.max(0.0));
        }
    }
    Ok(())
}

/// `SignalDamage(target, attacker)` (handler 0x662310, pass 478): sends no event. The exe registers the target with the
/// on-screen damage feedback (`0x63fb80` makes a type-5 entry of the registry at 0xc343c0; its update `0x765210` counts a
/// display timer down, projects the creature's position and updates a UI list, and posts nothing to the game). All 49
/// callers (rules_core's damage helper and its copies in talent_*, spell_*, trap_* and others) signal DAMAGED themselves
/// right after the call, with Event(2) and SignalEvent, so the port's old DAMAGED from here dispatched it twice.
/// Damage that changes health in the port's own code goes through [`World::damage_creature`].
fn signal_damage(_world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    Ok(())
}

// --- Effects ----------------------------------------------------------------------------------

/// `Engine_ApplyEffectOnObject(duration type, effect, target, seconds, creator, ability ID)`.
///
/// The target must be a creature. A death effect kills it and is not kept, as the engine does
/// (decompiled). An instant effect is applied once: heal restores float 0 health and damage
/// deals float 0 damage. Any other effect is kept under the target's effect set, and its
/// duration type, flags and handle are recorded on the effect (see the effects module). The
/// flags are kept, not read: the engine's meaning for them is not known.
fn apply_effect_on_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let raw_duration = ctx.params[0].as_int()?;
    let duration = DurationType::from_script(raw_duration);
    let seconds = ctx.params[3].as_float()?;
    let creator = ctx.params[4].as_object()?;
    let ability = ctx.params[5].as_int()?;
    let Some(target) = object_param(world, ctx, 2) else {
        return Ok(());
    };
    let Some(cell) = effect_cell(&ctx.params[1]) else {
        return Ok(());
    };
    apply_effect_to(
        world,
        target,
        &ctx.params[1],
        cell,
        (duration, raw_duration, seconds, creator, ability),
    );
    Ok(())
}

/// `Engine_ApplyEffectOnParty(duration type, effect, seconds, creator, ability id, skip creator)` (0x672200): the
/// effect applied to each party member (each gets a copy in the engine), as [`apply_effect_on_object`] applies it
/// to one. A non-zero last argument leaves out the member that is the creator. The effect's applied link is the
/// last member's.
fn apply_effect_on_party(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let raw_duration = ctx.params[0].as_int()?;
    let duration = DurationType::from_script(raw_duration);
    let seconds = ctx.params[2].as_float()?;
    let creator = ctx.params[3].as_object()?;
    let ability = ctx.params[4].as_int()?;
    let skip_creator = ctx.params[5].as_int()? != 0;
    let Some(cell) = effect_cell(&ctx.params[1]) else {
        return Ok(());
    };
    for target in world.party_members() {
        if skip_creator && target == creator {
            continue;
        }
        apply_effect_to(
            world,
            target,
            &ctx.params[1],
            cell,
            (duration, raw_duration, seconds, creator, ability),
        );
    }
    Ok(())
}

/// The damage an impact (1024) or damage (1013) effect carries once the creator's native bonuses are in. Nothing in the
/// scripts reads them (11 disassembled `rules_core` and spell scripts, pass 775 audit), so the exe must, or no one does;
/// GUESSED (the port's reading): an impact from a weapon that carries "+2 damage vs darkspawn / spirits / Fade creatures"
/// (1511, 1513, 1514) adds the property's amount against a target of that race; a damage effect whose type (integer 0, a
/// `damagetypes` row) has an elemental bonus (properties 55 to 59, a staff's "+2.5% per power") grows by that percent.
fn damage_bonus(
    world: &World,
    effect: &Effect,
    creator: ObjectId,
    target: ObjectId,
    amount: f32,
) -> f32 {
    use crate::rules::items::ELEMENT_BONUSES;
    match effect.kind {
        1024 => {
            let race = world.rules.creatures.get(&target).map_or(0, |c| c.race);
            let weapon = effect.objects.get(&0).copied();
            let flat = weapon
                .and_then(|w| world.rules.items.get(&w))
                .map_or(0.0, |item| item.damage_vs_race(race));
            amount + flat
        }
        DAMAGE => {
            let kind = effect.integers.get(&0).copied().unwrap_or(-1);
            let percent = ELEMENT_BONUSES
                .iter()
                .find(|(row, _)| *row == kind)
                .map_or(0.0, |(_, prop)| world.rules.value(creator, *prop));
            amount * (1.0 + percent / 100.0)
        }
        _ => amount,
    }
}

/// Apply one effect to `target`, as Engine_ApplyEffectOnObject describes.
fn apply_effect_to(
    world: &mut World,
    target: ObjectId,
    handle_value: &Variable,
    cell: &RefCell<Effect>,
    (duration, raw_duration, seconds, creator, ability): (DurationType, i32, f32, ObjectId, i32),
) {
    // The setter 0x65c760 stores the sixth argument as the effect's ability id (+0x44), whatever
    // SetEffectAbilityID wrote before.
    {
        let mut effect = cell.borrow_mut();
        effect.ability_id = ability;
        effect.creator = creator;
        effect.duration_type = DurationType::engine_value(raw_duration);
    }
    let (kind, spec) = {
        let effect = cell.borrow();
        let mut spec = EffectSpec::new(effect.kind, duration, seconds, creator);
        spec.integers = effect.integers.clone();
        spec.floats = effect.floats.clone();
        spec.payload = effect.payload.clone();
        spec.objects = effect.objects.clone();
        spec.flags = effect.flags;
        spec.ability_id = effect.ability_id;
        // The value the engine keeps (0x65c760: 1 to 4 and 6 stay): a save writes it, and the script removers read it.
        spec.engine_duration = DurationType::engine_value(raw_duration);
        (effect.kind, spec)
    };
    if kind == 5 {
        let application = crate::aoe::Application {
            creator,
            ability,
            seconds,
            duration_type: spec.engine_duration,
        };
        let Some(zone) = world.create_object_aoe(&cell.borrow(), target, application) else {
            return;
        };
        if world
            .object(target)
            .is_some_and(|o| o.object_type == crate::world::object_type::CREATURE)
        {
            let mut spec = spec;
            spec.objects.insert(0, zone);
            let (_, handle) = world.apply_effect(target, spec);
            let Some(handle) = handle else {
                world.destroy_object(zone);
                return;
            };
            let mut effect = cell.borrow_mut();
            effect.objects.insert(0, zone);
            effect.applied = Some((target, handle));
        }
        world.refresh_aoe_members(zone);
        return;
    }
    if kind == DEATH {
        world.apply_death_effect(target, creator);
        return;
    }
    // EFFECT_TYPE_SCREEN_SHAKE (6): the ability scripts build it from a `screenshake` row's frequencies and amplitudes
    // (floats 0 to 3); it shakes the camera and stays on no creature (pass 772)
    if kind == crate::rules::combat::SCREEN_SHAKE {
        world.screen_shake_effect(creator, target, &spec.floats);
        return;
    }
    // A creature type immune to the effect (`effect_immunities`: the golems to sleep and fear, the Archdemon to stun ...)
    // takes nothing and floats "Immune!" (`ui_messages` 8)
    if world.effect_immune(target, kind) {
        world.ui_message(target, 8);
        return;
    }
    // rules_core's APPLY_EFFECT owns the ward check, including a self-cast and its
    // "Spell Immunity" feedback. Mirror the branch when no creature script will run.
    if !world.effect_script_runs(EventType::APPLY_EFFECT, target)
        && world.spell_warded(target, ability)
    {
        world.push_visual_request(target, 1556, 0.0);
        world.ui_message(target, 31);
        return;
    }
    // Friendly fire: an area hit that catches an ally deals the difficulty's share of its damage (1 for a hostile
    // target). The creature's APPLY_EFFECT script reads the amount from the effect, so it sees the share too; the
    // effect keeps its own amount afterwards, as an effect applied to the next creature must not inherit it.
    let amount = cell.borrow().floats.get(&0).copied();
    let share = match (kind, amount) {
        // The caster is not hurt by its own area spell (Fireball's sphere takes in the caster, who stood in the blast and took
        // the ally's share while a party ally 1 m off took none, passes 573, 638, 711). Pass 734, GUESSED: the original's
        // rule for the caster was not found; a blood-magic cost (creator = target, no area ability) still lands.
        (DAMAGE, Some(_))
            if creator == target
                && ability > 0
                && world.ability_row(ability, "AOE_Type") as i32 != 0 =>
        {
            0.0
        }
        (DAMAGE, Some(_)) => world.friendly_fire_share(creator, target),
        _ => 1.0,
    };
    let mut spec = spec;
    // The native damage bonuses (GUESSED, see `damage_bonus`): the weapon's "vs darkspawn" and an element's staff bonus
    let boosted = amount.map(|a| damage_bonus(world, &cell.borrow(), creator, target, a));
    if let Some(boosted) = boosted.filter(|b| Some(*b) != amount || share != 1.0) {
        cell.borrow_mut().floats.insert(0, boosted * share);
        spec.floats.insert(0, boosted * share);
    }
    // The creature's script sees the effect first (APPLY_EFFECT) and can reject it.
    // The stealth skill's slow-down (`skill_stealth` 0x1117, ability 100075, a type 9 effect) is one `rules_core`'s APPLY_EFFECT
    // branch vetoes (types 4, 9 and 10), so with the event sent a sneaking hero walked at full speed. The exe sends the event only
    // when the effect list's byte at +4 is set (0x79fe90; its writer is not found). Pass 734, GUESSED: that byte is clear for
    // the sneak, so the event is not sent for it and the factor applies; every other effect is sent as before.
    // Engine integer 2 = 1 with engine vector 2 (the blasts and the howl, pass 784): the target is shoved away from the point
    let shove = (spec.payload.engine.integers.get(&2) == Some(&1))
        .then(|| spec.payload.engine.vectors.get(&2).copied())
        .flatten();
    let sneak = kind == MOVEMENT_SPEED && spec.ability_id == STEALTH_ABILITY;
    // GUESSED: these authored paralysis effects also omit the unknown apply-event flag.
    // rules_core rejects type 8 when sent this event, although both glyph scripts explicitly apply it.
    let glyph_paralysis = kind == 8 && matches!(ability, 11001 | 90173);
    let seen = sneak
        || glyph_paralysis
        || world.fire_effect_event(EventType::APPLY_EFFECT, target, creator, handle_value);
    let result = seen.then(|| world.apply_effect(target, spec));
    if let Some(amount) = amount {
        cell.borrow_mut().floats.insert(0, amount);
    }
    let Some((applied, handle)) = result else {
        return;
    };
    let mut effect = cell.borrow_mut();
    effect.duration_type = DurationType::engine_value(raw_duration);
    if applied == Applied::Rejected {
        effect.applied = None;
    } else if let Some(origin) = shove {
        world.shove_from(target, origin, crate::actions::SHOVE);
    }
    if let Some(handle) = handle {
        effect.applied = Some((target, handle));
    }
}

/// `RemoveEffect(obj, effect)`: remove the effect from the object it was applied to.
fn remove_effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let Some(id) = object_param(world, ctx, 0) else {
        return Ok(());
    };
    let Some(cell) = effect_cell(&ctx.params[1]) else {
        return Ok(());
    };
    // A trap's area effect (kind 5, read back from `GetEffects` with no applied link) is the zone anchored to the placeable:
    // the fired trap's script removes it, and the zone goes (pass 786).
    if cell.borrow().kind == 5 && cell.borrow().applied.is_none() {
        let (ability, creator) = {
            let effect = cell.borrow();
            (effect.ability_id, effect.creator)
        };
        world.remove_anchored_zones(id, ability, creator);
        return Ok(());
    }
    // The applied link stays, so IsEffectValid reads the removal from the creature's effects.
    let applied = cell.borrow().applied;
    if let Some((target, handle)) = applied {
        if target == id {
            // 0x674590 skips duration types 5 and 6 itself, and the walker it calls (0x7a0c90) skips 4 as well.
            let removed = world.rules.creatures.get_mut(&id).is_some_and(|creature| {
                creature
                    .effects
                    .get(handle)
                    .is_some_and(|e| !e.spec.is_item_bound())
                    && creature.effects.remove(handle)
            });
            if removed {
                let creator = cell.borrow().creator;
                let value = ctx.params[1].clone();
                world.fire_effect_event(EventType::REMOVE_EFFECT, id, creator, &value);
            }
        }
    }
    Ok(())
}

/// `RemoveAllEffects(object, keep item effects = 1, death = 0)` (0x673ab0): removes the effects of the object,
/// except that a non-zero second argument keeps the effects whose ability id lies strictly between 500000
/// and 500100 (the effects items grant, predicate 0x651850) and a non-zero third argument removes only effects
/// whose type has `IgnoreDeath` 0 in the effects table (predicate 0x651830).
fn remove_all_effects(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let keep_item_effects = ctx.params[1].as_int()? != 0;
    let death = ctx.params[2].as_int()? != 0;
    if let Some(id) = object_param(world, ctx, 0) {
        let ignoring: Vec<i32> = {
            let tables = world.rules.tables();
            world
                .rules
                .creatures
                .get(&id)
                .map(|c| {
                    c.effects
                        .active()
                        .iter()
                        .map(|e| e.spec.kind)
                        .filter(|&k| tables.effect(k).is_some_and(|d| d.ignore_death))
                        .collect()
                })
                .unwrap_or_default()
        };
        // Each effect taken off fires REMOVE_EFFECT (the exe's bulk removal, 0x7a0c90).
        super::funcs_effects::remove_effects_firing(world, id, |e| {
            let item_effect = e.spec.ability_id > 500_000 && e.spec.ability_id < 500_100;
            let ignores_death = ignoring.contains(&e.spec.kind);
            !(keep_item_effects && item_effect) && !(death && ignores_death)
        });
    }
    Ok(())
}

/// `HasDeathEffect(creature, flag = 0)` (0x668a20 case 326 -> 0x79f4a0): true while the creature carries the death
/// effect the engine keeps (an effect of duration type 6 that is not marked removed); with a flag above 0 the
/// effect's engine integer 3 must also be 1 (not modelled). The port has no kept death effect (applying
/// one kills at once), so a creature counts when it is dead (IsDead's test) or an effect of the death type is on it.
fn has_death_effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.params[1].as_int()?;
    let found = match object_param(world, ctx, 0).filter(|&id| is_creature(world, id)) {
        Some(id) => {
            world.script.state.is_dead(id)
                || world.rules.creatures.get(&id).is_some_and(|c| {
                    c.effects.has_kind(DEATH)
                        || c.current.get(&HEALTH).is_some_and(|health| *health <= 0.0)
                })
        }
        None => false,
    };
    ctx.ret = Variable::Int(found as i32);
    Ok(())
}

/// `IsEffectValid(effect)` (0x65d290): false for a null effect and for one of type 0; otherwise valid unless
/// the engine marked it removed (+0x48), which the port reads from the creature it was applied to.
fn is_effect_valid(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let valid = match effect_cell(&ctx.params[0]) {
        Some(cell) if cell.borrow().kind == 0 => false,
        Some(cell) => match cell.borrow().applied {
            Some((target, handle)) => world
                .rules
                .creatures
                .get(&target)
                .is_some_and(|c| c.effects.get(handle).is_some()),
            None => true,
        },
        None => false,
    };
    ctx.ret = Variable::Int(valid as i32);
    Ok(())
}

/// Reads a field of an effect handle, or the default for a null handle.
fn with_effect<T>(
    ctx: &FunctionContext<'_>,
    default: T,
    read: impl Fn(&super::funcs_effect::Effect) -> T,
) -> T {
    match effect_cell(&ctx.params[0]) {
        Some(cell) => read(&cell.borrow()),
        None => default,
    }
}

/// The effect getters answer -1 for a null effect handle (handler 0x65c270 starts at -1 and only a live effect
/// changes it; an object-valued getter answers OBJECT_INVALID).
fn get_effect_type(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(with_effect(ctx, -1, |e| e.kind));
    Ok(())
}

fn get_effect_creator(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(with_effect(ctx, ObjectId::INVALID, |e| e.creator));
    Ok(())
}

/// The handle an applied effect was kept under, or 0.
fn get_effect_id(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = with_effect(ctx, -1, |e| e.applied.map_or(0, |(_, h)| h as i32));
    ctx.ret = Variable::Int(id);
    Ok(())
}

fn get_effect_duration_type(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(with_effect(ctx, -1, |e| e.duration_type));
    Ok(())
}

fn get_effect_integer(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    // Handler 0x651270: a null effect gives -1; an index the effect does not hold gives 0.
    ctx.ret = Variable::Int(with_effect(ctx, -1, |e| {
        e.integers.get(&index).copied().unwrap_or(0)
    }));
    Ok(())
}

fn get_effect_float(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    ctx.ret = Variable::Float(with_effect(ctx, -1.0, |e| {
        e.floats.get(&index).copied().unwrap_or(0.0)
    }));
    Ok(())
}

fn get_effect_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    ctx.ret = Variable::Object(with_effect(ctx, ObjectId::INVALID, |e| {
        // The native object array grows with zeroes (0xa5b950, 0x63d330).
        // Beyond the array 0xa5a2b0 instead returns the invalid object.
        e.objects.get(&index).copied().unwrap_or_else(|| {
            if index >= 0 && e.objects.keys().any(|&slot| slot > index) {
                ObjectId(0)
            } else {
                ObjectId::INVALID
            }
        })
    }));
    Ok(())
}

fn set_effect_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_object()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().objects.insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

fn get_effect_string(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = with_effect(ctx, String::new(), |e| {
        e.payload.strings.get(&index).cloned().unwrap_or_default()
    });
    ctx.ret = Variable::String(value);
    Ok(())
}

fn set_effect_string(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_str()?.to_string();
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().payload.strings.insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::effects::{DAMAGE, MODIFY_PROPERTY};
    use crate::rules::tables::testing::table;
    use crate::rules::tables::{Tables, ATTACK, CURRENT_CLASS};
    use crate::rules::{Rules, PROPERTY_TOTAL};
    use crate::script::host::testing::invoke;

    /// A world with a warrior's health and attack, and one warrior PC.
    pub(super) fn warrior_world() -> (World, ObjectId) {
        let tables = Tables::from_source(|name| match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n\
                 1 Strength ATTRIBUTE 0 1000\n\
                 2 Dexterity ATTRIBUTE 0 1000\n\
                 7 Health DEPLETABLE 1 9999\n\
                 8 Mana DEPLETABLE 0 9999\n\
                 9 Attack ATTRIBUTE 0 1000\n\
                 15 Level SIMPLE 1 25\n",
            )),
            "cla_data" => Some(table(
                "2DA V2.0\n\n  ID Label BaseHealth BaseAttack\n 1 Warrior 100 60\n",
            )),
            "effects" => Some(table(
                "2DA V2.0\n\n  ID Label AllowPermanent AllowInstant AllowTemp\n\
                 7 DEATH 1 1 0\n\
                 1012 MODIFY 1 0 1\n\
                 1013 DAMAGE 0 1 0\n",
            )),
            _ => None,
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, CURRENT_CLASS, 1.0);
        (world, pc)
    }

    /// 0x66d120 answers the property class's constant: Attribute 1, Simple 2, Depletable 3 (the scripts test `== 3`
    /// before they set a pool's current), 0 for no creature or no property. The port had Depletable 2 and Simple 3.
    #[test]
    fn get_creature_property_type_is_the_engine_class_constant() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        let get = |h: &mut DaHost<'_>, o: ObjectId, prop: i32| {
            invoke(
                h,
                "GetCreaturePropertyType",
                vec![Variable::Object(o), Variable::Int(prop)],
            )
        };
        assert_eq!(get(&mut h, pc, 1), Variable::Int(1), "Strength: attribute");
        assert_eq!(get(&mut h, pc, 7), Variable::Int(3), "Health: depletable");
        assert_eq!(get(&mut h, pc, 15), Variable::Int(2), "Level: simple");
        assert_eq!(get(&mut h, pc, 999), Variable::Int(0), "no such property");
        assert_eq!(get(&mut h, ObjectId::INVALID, 7), Variable::Int(0));
    }

    fn make_effect(h: &mut DaHost<'_>, kind: i32) -> Variable {
        invoke(h, "Effect", vec![Variable::Int(kind)])
    }

    #[test]
    fn script_property_selectors_keep_the_current_and_modifier_distinct() {
        let (mut world, pc) = warrior_world();
        world.rules.add_modifier(pc, ATTACK, 3.5);
        world.rules.add_modifier(pc, HEALTH, -4.5);
        world.rules.set_current(pc, HEALTH, 32.0);
        world.rules.set_base(pc, crate::rules::tables::LEVEL, 2.0);
        let mut host = DaHost::dao(&mut world);
        for (property, expected) in [
            (ATTACK, [63.5, 60.0, -1.0, 3.5]),
            (HEALTH, [95.5, 100.0, 32.0, -4.5]),
            (crate::rules::tables::LEVEL, [2.0, 2.0, -1.0, 0.0]),
            (999, [0.0; 4]),
        ] {
            for (sub, value) in (1..=4).zip(expected) {
                let args = vec![
                    Variable::Object(pc),
                    Variable::Int(property),
                    Variable::Int(sub),
                ];
                assert_eq!(
                    invoke(&mut host, "GetCreatureProperty", args.clone()),
                    Variable::Float(value)
                );
                assert_eq!(
                    invoke(&mut host, "GetCreatureAttribute", args),
                    Variable::Int(value as i32)
                );
            }
        }
    }

    #[test]
    fn script_property_writes_follow_the_property_class() {
        let (mut world, pc) = warrior_world();
        let mut host = DaHost::dao(&mut world);
        let write = |host: &mut DaHost<'_>, name, prop, sub, value| {
            invoke(
                host,
                name,
                vec![
                    Variable::Object(pc),
                    Variable::Int(prop),
                    Variable::Float(value),
                    Variable::Int(sub),
                ],
            );
        };
        let check = |host: &mut DaHost<'_>, prop, expected: [f32; 4]| {
            for (sub, value) in (1..=4).zip(expected) {
                assert_eq!(
                    invoke(
                        host,
                        "GetCreatureProperty",
                        vec![
                            Variable::Object(pc),
                            Variable::Int(prop),
                            Variable::Int(sub)
                        ]
                    ),
                    Variable::Float(value),
                    "property {prop}, selector {sub}"
                );
            }
        };
        let set = "SetCreatureProperty";
        let update = "UpdateCreatureProperty";
        let level = crate::rules::tables::LEVEL;
        write(&mut host, set, level, 1, 8.0);
        for sub in [0, 3, 4, 5] {
            write(&mut host, set, level, sub, 18.0);
        }
        for sub in 0..=5 {
            write(&mut host, update, level, sub, 18.0);
        }
        check(&mut host, level, [8.0, 8.0, -1.0, 0.0]);
        write(&mut host, set, level, 2, 50.0);
        check(&mut host, level, [25.0, 50.0, -1.0, 0.0]);
        write(&mut host, set, ATTACK, 4, 8.0);
        write(&mut host, set, ATTACK, 4, -5.0);
        write(&mut host, update, ATTACK, 4, 2.5);
        write(&mut host, update, ATTACK, 3, 20.0);
        write(&mut host, set, ATTACK, 3, 40.0);
        check(&mut host, ATTACK, [57.5, 60.0, -1.0, -2.5]);
        for sub in 0..=5 {
            write(&mut host, set, 999, sub, 10.0);
            write(&mut host, update, 999, sub, 20.0);
        }
        check(&mut host, 999, [0.0; 4]);

        // Raising an untouched, full pool keeps its previous current. Both kinds of maximum
        // reduction clamp the current permanently, even if a later write restores that maximum.
        write(&mut host, set, HEALTH, 1, 110.0);
        check(&mut host, HEALTH, [110.0, 110.0, 100.0, 0.0]);
        write(&mut host, set, HEALTH, 4, -30.0);
        write(&mut host, update, HEALTH, 4, 40.0);
        check(&mut host, HEALTH, [120.0, 110.0, 80.0, 10.0]);
        write(&mut host, set, HEALTH, 2, 50.0);
        write(&mut host, set, HEALTH, 2, 70.0);
        check(&mut host, HEALTH, [80.0, 70.0, 60.0, 10.0]);
        write(&mut host, update, HEALTH, 3, -100.0);
        check(&mut host, HEALTH, [80.0, 70.0, 0.0, 10.0]);
        write(&mut host, set, HEALTH, 3, 200.0);
        check(&mut host, HEALTH, [80.0, 70.0, 80.0, 10.0]);
        invoke(
            &mut host,
            "Engine_SetImmortal",
            vec![Variable::Object(pc), Variable::Int(1)],
        );
        write(&mut host, set, HEALTH, 3, -100.0);
        check(&mut host, HEALTH, [80.0, 70.0, 1.0, 10.0]);
        invoke(
            &mut host,
            "Engine_SetImmortal",
            vec![Variable::Object(pc), Variable::Int(0)],
        );
        write(&mut host, update, HEALTH, 3, -2.0);
        check(&mut host, HEALTH, [80.0, 70.0, 0.0, 10.0]);
    }

    #[test]
    fn a_pool_write_reclamps_the_stored_current_and_reports_depletion_once() {
        let (mut world, pc) = warrior_world();
        world.rules.restore_current(pc, HEALTH, 125.0);
        world.rules.set_base(pc, MANA_STAMINA, 50.0);
        let mut host = DaHost::dao(&mut world);
        let write = |host: &mut DaHost<'_>, name, prop, sub, value| {
            invoke(
                host,
                name,
                vec![
                    Variable::Object(pc),
                    Variable::Int(prop),
                    Variable::Float(value),
                    Variable::Int(sub),
                ],
            );
        };
        let get = |host: &mut DaHost<'_>, prop| {
            invoke(
                host,
                "GetCreatureProperty",
                vec![Variable::Object(pc), Variable::Int(prop), Variable::Int(3)],
            )
        };
        assert_eq!(get(&mut host, HEALTH), Variable::Float(125.0));
        write(&mut host, "SetCreatureProperty", HEALTH, 2, 130.0);
        assert_eq!(get(&mut host, HEALTH), Variable::Float(125.0));
        write(&mut host, "SetCreatureProperty", MANA_STAMINA, 4, -50.0);
        write(&mut host, "UpdateCreatureProperty", MANA_STAMINA, 4, 10.0);
        write(&mut host, "UpdateCreatureProperty", MANA_STAMINA, 3, -10.0);
        assert_eq!(get(&mut host, MANA_STAMINA), Variable::Float(0.0));
        assert_eq!(world.rules.depleted, vec![pc]);
    }

    #[test]
    fn set_and_get_a_property_round_trip() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetCreatureProperty",
            vec![
                Variable::Object(pc),
                Variable::Int(ATTACK),
                Variable::Float(75.0),
                Variable::Int(PROPERTY_BASE),
            ],
        );
        let got = invoke(
            &mut h,
            "GetCreatureProperty",
            vec![
                Variable::Object(pc),
                Variable::Int(ATTACK),
                Variable::Int(PROPERTY_TOTAL),
            ],
        );
        assert_eq!(got, Variable::Float(75.0));
    }

    #[test]
    fn health_reads_from_the_class_and_is_clamped_by_damage() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetHealth", vec![Variable::Object(pc)]),
            Variable::Int(100)
        );
        invoke(
            &mut h,
            "SetCreatureProperty",
            vec![
                Variable::Object(pc),
                Variable::Int(HEALTH),
                Variable::Float(30.0),
                Variable::Int(PROPERTY_CURRENT),
            ],
        );
        assert_eq!(
            invoke(&mut h, "GetHealth", vec![Variable::Object(pc)]),
            Variable::Int(30)
        );
        assert_eq!(
            invoke(
                &mut h,
                "Deprecated_GetMaxHealth",
                vec![Variable::Object(pc)]
            ),
            Variable::Int(100)
        );
    }

    #[test]
    fn an_applied_modifier_changes_the_value_until_it_is_removed() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        let effect = make_effect(&mut h, MODIFY_PROPERTY);
        invoke(
            &mut h,
            "SetEffectInteger",
            vec![effect.clone(), Variable::Int(0), Variable::Int(1)],
        );
        invoke(
            &mut h,
            "SetEffectFloat",
            vec![effect.clone(), Variable::Int(0), Variable::Float(10.0)],
        );
        invoke(
            &mut h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(3),
                effect.clone(),
                Variable::Object(pc),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(0),
            ],
        );
        let strength = |h: &mut DaHost<'_>| {
            invoke(
                h,
                "GetCreatureProperty",
                vec![
                    Variable::Object(pc),
                    Variable::Int(1),
                    Variable::Int(PROPERTY_TOTAL),
                ],
            )
        };
        assert_eq!(strength(&mut h), Variable::Float(20.0));
        assert_eq!(
            invoke(&mut h, "IsEffectValid", vec![effect.clone()]),
            Variable::Int(1)
        );
        invoke(
            &mut h,
            "RemoveEffect",
            vec![Variable::Object(pc), effect.clone()],
        );
        assert_eq!(strength(&mut h), Variable::Float(10.0));
        assert_eq!(
            invoke(&mut h, "IsEffectValid", vec![effect]),
            Variable::Int(0)
        );
    }

    #[test]
    fn applying_an_effect_updates_the_shared_handle_creator_and_duration() {
        let (mut world, pc) = warrior_world();
        let mut host = DaHost::dao(&mut world);
        let effect = make_effect(&mut host, MODIFY_PROPERTY);
        invoke(
            &mut host,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(3),
                effect.clone(),
                Variable::Object(pc),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(10601),
            ],
        );
        assert_eq!(
            invoke(&mut host, "GetEffectCreator", vec![effect.clone()]),
            Variable::Object(pc)
        );
        assert_eq!(
            invoke(&mut host, "GetEffectDurationType", vec![effect.clone()]),
            Variable::Int(3)
        );
        assert_eq!(
            invoke(&mut host, "GetEffectAbilityID", vec![effect]),
            Variable::Int(10601)
        );
    }

    #[test]
    fn a_death_effect_kills_the_target_and_is_not_kept() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        let death = make_effect(&mut h, DEATH);
        invoke(
            &mut h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(1),
                death,
                Variable::Object(pc),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(0),
            ],
        );
        assert_eq!(
            invoke(&mut h, "IsDead", vec![Variable::Object(pc)]),
            Variable::Int(1)
        );
        drop(h);
        assert!(world.rules.creatures[&pc].effects.active().is_empty());
    }

    /// Pass 765: `effect_death_h` (rules_core 0x9884) does not kill a plot creature, and a killer with DEATH_BLOW (3021)
    /// gains a fifth of the victim's maximum health.
    #[test]
    fn a_death_effect_spares_plot_and_a_death_blow_feeds_the_killer() {
        use crate::rules::tables::{HEALTH, MANA_STAMINA};
        let (mut world, pc) = warrior_world();
        let foe = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "gen_foe",
        ));
        assert!(world.ensure_creature(foe));
        world.rules.set_base(foe, HEALTH, 100.0);
        world.rules.set_current(foe, HEALTH, 100.0);
        world.object_mut(foe).expect("foe").overrides.plot = Some(true);
        assert!(!world.apply_death_effect(foe, pc), "a plot creature lives");
        assert!(!world.is_down(foe));
        world.object_mut(foe).expect("foe").overrides.plot = Some(false);
        world
            .rules
            .creatures
            .get_mut(&pc)
            .expect("pc")
            .abilities
            .push(3021);
        world.rules.tables.properties.insert(
            MANA_STAMINA,
            crate::rules::tables::PropertyDef {
                id: MANA_STAMINA,
                label: String::new(),
                kind: crate::rules::tables::PropertyKind::Depletable,
                min: 0.0,
                max: 9999.0,
                engine_link: 0,
            },
        );
        world.rules.set_base(pc, MANA_STAMINA, 100.0);
        world.rules.set_current(pc, MANA_STAMINA, 0.0);
        assert!(world.apply_death_effect(foe, pc));
        assert!(world.is_down(foe));
        assert_eq!(world.rules.current(pc, MANA_STAMINA), 20.0);
    }

    #[test]
    fn friendly_fire_cuts_an_area_damage_that_catches_an_ally() {
        use crate::rules::tables::DifficultyDef;
        use crate::rules::tables::CURRENT_CLASS as CLASS;
        let (mut world, pc) = warrior_world();
        let ally = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "gen_ally",
        ));
        assert!(world.ensure_creature(ally));
        world.rules.set_base(ally, CLASS, 1.0);
        // Normal (the unset difficulty) takes half of the damage an ally catches; the caster's own hit is not cut.
        world.rules.tables.difficulties = [(1, 0.5)]
            .into_iter()
            .map(|(id, friendly_fire)| {
                (
                    id,
                    DifficultyDef {
                        friendly_fire,
                        ..Default::default()
                    },
                )
            })
            .collect();
        let mut h = DaHost::dao(&mut world);
        let health =
            |h: &mut DaHost<'_>, o: ObjectId| invoke(h, "GetHealth", vec![Variable::Object(o)]);
        let before = health(&mut h, ally);
        let damage = make_effect(&mut h, DAMAGE);
        invoke(
            &mut h,
            "SetEffectFloat",
            vec![damage.clone(), Variable::Int(0), Variable::Float(20.0)],
        );
        invoke(
            &mut h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(1),
                damage,
                Variable::Object(ally),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(0),
            ],
        );
        let (Variable::Int(before), Variable::Int(after)) = (before, health(&mut h, ally)) else {
            panic!("GetHealth answers an int");
        };
        assert_eq!(before - after, 10, "20 damage at a 0.5 share");
    }

    #[test]
    fn an_instant_damage_effect_lowers_health_once() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        let damage = make_effect(&mut h, DAMAGE);
        invoke(
            &mut h,
            "SetEffectFloat",
            vec![damage.clone(), Variable::Int(0), Variable::Float(25.0)],
        );
        invoke(
            &mut h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(1),
                damage,
                Variable::Object(pc),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(0),
            ],
        );
        assert_eq!(
            invoke(&mut h, "GetHealth", vec![Variable::Object(pc)]),
            Variable::Int(75)
        );
    }

    /// A staff's elemental bonus (property 55, fire: damage type 2) grows the creator's fire damage by that percent; a
    /// damage effect of another type is not changed (GUESSED mapping, see `damage_bonus`).
    #[test]
    fn an_elemental_bonus_grows_the_damage_of_its_type() {
        let (mut world, pc) = warrior_world();
        world.rules.add_modifier(pc, 55, 50.0);
        let mut h = DaHost::dao(&mut world);
        let mut loss = |kind: i32| {
            let before = invoke(&mut h, "GetHealth", vec![Variable::Object(pc)]);
            let damage = make_effect(&mut h, DAMAGE);
            invoke(
                &mut h,
                "SetEffectFloat",
                vec![damage.clone(), Variable::Int(0), Variable::Float(20.0)],
            );
            invoke(
                &mut h,
                "SetEffectInteger",
                vec![damage.clone(), Variable::Int(0), Variable::Int(kind)],
            );
            invoke(
                &mut h,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(1),
                    damage,
                    Variable::Object(pc),
                    Variable::Float(0.0),
                    Variable::Object(pc),
                    Variable::Int(0),
                ],
            );
            let after = invoke(&mut h, "GetHealth", vec![Variable::Object(pc)]);
            match (before, after) {
                (Variable::Int(b), Variable::Int(a)) => b - a,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(loss(2), 30, "fire +50%");
        assert_eq!(loss(3), 20, "cold has no bonus");
    }

    #[test]
    fn equipping_an_item_gives_its_bonus_and_unequipping_takes_it_away() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        let item = invoke(
            &mut h,
            "CreateItemOnObject",
            vec![
                Variable::String("sword".into()),
                Variable::Object(pc),
                Variable::Int(1),
                Variable::String("sword_tag".into()),
            ],
        );
        let item_id = item.as_object().unwrap();
        let count = |h: &mut DaHost<'_>| {
            invoke(
                h,
                "CountItemsByTag",
                vec![Variable::Object(pc), Variable::String("sword_tag".into())],
            )
        };
        assert_eq!(count(&mut h), Variable::Int(1));
        drop(h);
        // Give the item a Strength bonus, then equip it.
        if let Some(i) = world.rules.items.get_mut(&item_id) {
            i.properties.push(crate::rules::items::ItemProperty {
                effect: MODIFY_PROPERTY,
                int0: 1,
                float0: 4.0,
                ..Default::default()
            });
        }
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "EquipItem",
                vec![Variable::Object(pc), item.clone(), Variable::Int(3)],
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetItemInEquipSlot",
                vec![Variable::Int(3), Variable::Object(pc)],
            ),
            Variable::Object(item_id)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetCreatureProperty",
                vec![Variable::Object(pc), Variable::Int(1), Variable::Int(1)],
            ),
            Variable::Float(14.0)
        );
        assert_eq!(
            invoke(&mut h, "UnequipItem", vec![Variable::Object(pc), item],),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetCreatureProperty",
                vec![Variable::Object(pc), Variable::Int(1), Variable::Int(1)],
            ),
            Variable::Float(10.0)
        );
    }

    /// Ownership needs a row in the abilities sheet (`abi_base`): talent 708 has one and is owned once
    /// added, 99999 has none and is not added, and the term of FUN_00719990 is the row's `AbilityType` (1 for a
    /// talent), 0 without a row, and the given type otherwise. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ability_is_owned_only_with_a_row_in_the_sheet() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = crate::world::World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        for ability in [708, 99999] {
            invoke(
                &mut h,
                "AddAbility",
                vec![
                    Variable::Object(pc),
                    Variable::Int(ability),
                    Variable::Int(1),
                ],
            );
        }
        let has = |h: &mut DaHost<'_>, ability: i32| {
            invoke(
                h,
                "HasAbility",
                vec![Variable::Object(pc), Variable::Int(ability)],
            )
        };
        assert_eq!(has(&mut h, 708), Variable::Int(1));
        assert_eq!(has(&mut h, 99999), Variable::Int(0));
        drop(h);
        assert_eq!(
            crate::script::funcs_m2da::ability_type_term(&mut world, 708, 0),
            1
        );
        assert_eq!(
            crate::script::funcs_m2da::ability_type_term(&mut world, 99999, 0),
            0
        );
        assert_eq!(
            crate::script::funcs_m2da::ability_type_term(&mut world, 99999, 3),
            3
        );
    }

    /// A warrior with abilities of every sheet type: talent 100 and 101 (type 1), spell 200 (2), skill 300 (3), item
    /// ability 400 (4) and 500 (no row, so no list). `CharGen_ClearAbilityList` (0x66a0d0 -> 0x71f160) empties the
    /// lists of the kind it is given (0 is kinds 1 to 3, never 4; other kinds do nothing) and only those.
    /// Run on the old code (a no-op): every ability stayed.
    #[test]
    fn clearing_the_ability_list_empties_the_kinds_given_and_no_other() {
        let owned = [100, 101, 200, 300, 400, 500];
        let run = |kind: Option<i32>| {
            let (mut world, pc) = warrior_world();
            world
                .script
                .twodas
                .preset("m2da_", table("2DA V2.0\n\n  ID Worksheet\n 1 abi_base\n"));
            world.script.twodas.preset(
                "abi_base",
                table(
                    "2DA V2.0\n\n  ID [3785946346]\n\
                     100 1\n101 1\n200 2\n300 3\n400 4\n",
                ),
            );
            world.rules.creatures.entry(pc).or_default().abilities = owned.to_vec();
            // Place the talent twice and the item ability once, as an actual quickbar permits.
            world.set_quickslot(pc, 1, 100);
            world.set_quickslot(pc, 7, 100);
            world.set_quick_item(pc, 8, 400, "poultice");
            let mut args = vec![Variable::Object(pc)];
            args.extend(kind.map(Variable::Int));
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "CharGen_ClearAbilityList", args);
            drop(h);
            let expected = if kind.is_none() || matches!(kind, Some(0 | 1)) {
                0
            } else {
                100
            };
            assert_eq!(world.game.quickslots[&(pc, 1)], expected);
            assert_eq!(world.game.quickslots[&(pc, 7)], expected);
            assert_eq!(world.game.quick_items[&(pc, 8)].resref, "poultice");
            world.rules.creatures[&pc].abilities.clone()
        };
        assert_eq!(run(Some(1)), vec![200, 300, 400, 500], "talents only");
        assert_eq!(run(Some(2)), vec![100, 101, 300, 400, 500], "spells only");
        assert_eq!(run(Some(3)), vec![100, 101, 200, 400, 500], "skills only");
        assert_eq!(run(None), vec![400, 500], "kind 0: talents, spells, skills");
        assert_eq!(run(Some(0)), vec![400, 500]);
        assert_eq!(
            run(Some(4)),
            owned.to_vec(),
            "item abilities are never cleared"
        );
        assert_eq!(
            run(Some(18)),
            owned.to_vec(),
            "an unknown kind does nothing"
        );
        assert_eq!(run(Some(-1)), owned.to_vec());
    }

    #[test]
    fn abilities_and_class_ranks_are_kept_per_creature() {
        let (mut world, pc) = warrior_world();
        let mut h = DaHost::dao(&mut world);
        // No abilities sheet in this world: the routine's row lookup fails, so nothing is added or owned
        // (the row rule is checked with the install in `an_ability_is_owned_only_with_a_row_in_the_sheet`).
        invoke(
            &mut h,
            "AddAbility",
            vec![Variable::Object(pc), Variable::Int(42), Variable::Int(1)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "HasAbility",
                vec![Variable::Object(pc), Variable::Int(42)]
            ),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "RemoveAbility",
            vec![Variable::Object(pc), Variable::Int(42)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "HasAbility",
                vec![Variable::Object(pc), Variable::Int(42)]
            ),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "SetClassRank",
            vec![Variable::Object(pc), Variable::Int(1), Variable::Int(3)],
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetClassRank",
                vec![Variable::Object(pc), Variable::Int(1)]
            ),
            Variable::Int(3)
        );
    }

    #[test]
    fn the_party_gets_the_effect_and_nobody_else() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        world.set_party(vec![pc]);
        {
            let mut h = DaHost::dao(&mut world);
            let effect = invoke(&mut h, "Effect", vec![Variable::Int(2)]);
            invoke(
                &mut h,
                "Engine_ApplyEffectOnParty",
                vec![
                    Variable::Int(3),
                    effect,
                    Variable::Float(0.0),
                    Variable::Object(ObjectId::INVALID),
                    Variable::Int(3),
                    Variable::Int(0),
                ],
            );
        }
        assert_eq!(world.rules.creatures[&pc].effects.active().len(), 1);
        // The fifth argument is the effect's ability id.
        assert_eq!(
            world.rules.creatures[&pc].effects.active()[0]
                .spec
                .ability_id,
            3
        );
        assert!(world
            .rules
            .creatures
            .get(&other)
            .is_none_or(|c| c.effects.active().is_empty()));
    }

    /// All 49 callers of SignalDamage (rules_core's damage helper and its copies) signal DAMAGED themselves right
    /// after the call (JSR to the routine that builds Event(2) and calls SignalEvent). The exe's handler (0x662310)
    /// only registers the target with the on-screen damage feedback, so the port's routine sends nothing: a second
    /// DAMAGED from here would run the target's DAMAGED handler twice for one hit.
    #[test]
    fn signal_damage_sends_no_event() {
        let (mut world, pc) = warrior_world();
        let foe = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SignalDamage",
                vec![Variable::Object(pc), Variable::Object(foe)],
            );
        }
        world.tick(0.1);
        assert!(
            !world
                .dispatched
                .iter()
                .any(|&(_, kind)| kind == EventType::DAMAGED),
            "SignalDamage dispatched DAMAGED: {:?}",
            world.dispatched
        );
    }
}

#[cfg(test)]
mod engine_default_tests {
    use super::*;
    use crate::script::host::testing::invoke;

    fn call(world: &mut World, name: &str, args: Vec<Variable>) -> Variable {
        let mut h = DaHost::dao(world);
        invoke(&mut h, name, args)
    }

    /// Handler 0x66d0e0 starts the result at -1.0 and keeps it unless a creature answers.
    #[test]
    fn get_creature_property_defaults_to_minus_one() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        let get = |h: &mut DaHost<'_>, o: ObjectId, sub: i32| {
            invoke(
                h,
                "GetCreatureProperty",
                vec![Variable::Object(o), Variable::Int(1), Variable::Int(sub)],
            )
        };
        assert_eq!(get(&mut h, ObjectId::INVALID, 1), Variable::Float(-1.0));
        assert_eq!(get(&mut h, pc, 0), Variable::Float(-1.0));
        assert_eq!(get(&mut h, pc, 5), Variable::Float(-1.0));
    }

    /// Handler 0x655090: degrees either way, the flag only mirrors y, a missing object gives -1.0.
    #[test]
    fn get_facing_flag_mirrors_instead_of_converting_to_radians() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        call(
            &mut world,
            "SetFacing",
            vec![Variable::Object(pc), Variable::Float(30.0)],
        );
        let get = |w: &mut World, flag: i32| match call(
            w,
            "GetFacing",
            vec![Variable::Object(pc), Variable::Int(flag)],
        ) {
            Variable::Float(v) => v,
            other => panic!("{other:?}"),
        };
        assert!((get(&mut world, 1) - 30.0).abs() < 1e-3);
        assert!((get(&mut world, 0) - 150.0).abs() < 1e-3);
        assert_eq!(
            call(
                &mut world,
                "GetFacing",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Float(-1.0)
        );
    }

    #[test]
    fn creature_rank_and_party_follow_the_handlers() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        assert_eq!(
            call(
                &mut world,
                "GetCreatureRank",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Int(0)
        );
        assert_eq!(
            call(&mut world, "GetParty", vec![Variable::Object(pc)]),
            Variable::Object(ObjectId::INVALID)
        );
    }

    /// Both writers ignore selectors outside the supported range.
    #[test]
    fn property_writes_ignore_unknown_sub_properties() {
        let (mut world, pc) = super::tests::warrior_world();
        let write = |w: &mut World, name: &str, sub: i32| {
            call(
                w,
                name,
                vec![
                    Variable::Object(pc),
                    Variable::Int(1),
                    Variable::Float(7.0),
                    Variable::Int(sub),
                ],
            )
        };
        let get = |w: &mut World| {
            call(
                w,
                "GetCreatureProperty",
                vec![Variable::Object(pc), Variable::Int(1), Variable::Int(2)],
            )
        };
        write(&mut world, "SetCreatureProperty", 2);
        assert_eq!(get(&mut world), Variable::Float(7.0));
        write(&mut world, "SetCreatureProperty", 9);
        write(&mut world, "UpdateCreatureProperty", 2);
        assert_eq!(get(&mut world), Variable::Float(7.0));
    }

    /// The stun (effect 1027, rules_core case 33) takes Dexterity by UpdateCreatureProperty(-1000, sub 4) and case 34
    /// gives it back with +1000. The exe's writer for sub 4 (0x71a800, vtable +0x1c) moves the property, not its base,
    /// so the base stays 20 and the total goes 20 -> -980 -> 20. Before the fix sub 4 added to the base (-980 stuck).
    #[test]
    fn update_sub4_on_an_attribute_moves_the_modifier_and_the_base_stays() {
        const DEX: i32 = 2;
        let (mut world, pc) = super::tests::warrior_world();
        let base = world.rules.base(pc, DEX);
        assert_eq!(base + world.rules.modifier(pc, DEX), base);
        let update = |w: &mut World, delta: f32| {
            call(
                w,
                "UpdateCreatureProperty",
                vec![
                    Variable::Object(pc),
                    Variable::Int(DEX),
                    Variable::Float(delta),
                    Variable::Int(PROPERTY_MAX),
                ],
            );
        };
        update(&mut world, -1000.0);
        assert_eq!(world.rules.base(pc, DEX), base, "the base is not written");
        assert_eq!(world.rules.modifier(pc, DEX), -1000.0);
        assert_eq!(
            world.rules.base(pc, DEX) + world.rules.modifier(pc, DEX),
            base - 1000.0
        );
        update(&mut world, 1000.0);
        assert_eq!(world.rules.base(pc, DEX), base);
        assert_eq!(world.rules.modifier(pc, DEX), 0.0);
        assert_eq!(
            world.rules.base(pc, DEX) + world.rules.modifier(pc, DEX),
            base
        );
    }

    /// Handler 0x673630: the sixth argument of CreateItemOnObject is the droppable flag.
    #[test]
    fn created_items_take_the_droppable_flag() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let make = |w: &mut World, flag: Option<i32>| {
            let mut args = vec![
                Variable::String("sword".into()),
                Variable::Object(pc),
                Variable::Int(1),
                Variable::String("t".into()),
                Variable::Int(0),
            ];
            args.extend(flag.map(Variable::Int));
            call(w, "CreateItemOnObject", args)
        };
        let item = make(&mut world, Some(0));
        assert_eq!(
            call(&mut world, "IsItemDroppable", vec![item]),
            Variable::Int(0)
        );
        let item = make(&mut world, None);
        assert_eq!(
            call(&mut world, "IsItemDroppable", vec![item]),
            Variable::Int(1)
        );
    }

    #[test]
    fn effect_object_values_and_by_creator_queries() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let effect = call(&mut world, "Effect", vec![Variable::Int(4)]);
        // The engine setters write a second block that GetEffectObject never reads.
        call(
            &mut world,
            "SetEffectEngineObject",
            vec![effect.clone(), Variable::Int(2), Variable::Object(pc)],
        );
        assert_eq!(
            call(
                &mut world,
                "GetEffectObject",
                vec![effect.clone(), Variable::Int(2)]
            ),
            Variable::Object(ObjectId::INVALID)
        );
        call(
            &mut world,
            "SetEffectObject",
            vec![effect.clone(), Variable::Int(2), Variable::Object(pc)],
        );
        assert_eq!(
            call(
                &mut world,
                "GetEffectObject",
                vec![effect, Variable::Int(2)]
            ),
            Variable::Object(pc)
        );
        // Nothing applied, so the creator's area holds no effects; a missing creator has no area at all.
        for creator in [pc, ObjectId::INVALID] {
            let Variable::Array(found) = call(
                &mut world,
                "GetEffectsByCreator",
                vec![
                    Variable::Object(creator),
                    Variable::Int(0),
                    Variable::Int(0),
                ],
            ) else {
                panic!("an array");
            };
            assert!(found.borrow().is_empty());
        }
    }

    #[test]
    fn reaction_override_and_follower_state_are_kept() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        call(
            &mut world,
            "SetFollowerState",
            vec![Variable::Object(pc), Variable::Int(7)],
        );
        assert_eq!(
            call(&mut world, "GetFollowerState", vec![Variable::Object(pc)]),
            Variable::Int(7)
        );
        call(
            &mut world,
            "SetReactionOverride",
            vec![Variable::Object(pc), Variable::Int(2)],
        );
        assert_eq!(world.game().int(pc, "ReactionOverride"), 2);
        call(&mut world, "ResetReaction", vec![Variable::Object(pc)]);
        assert_eq!(world.game().int(pc, "ReactionOverride"), 0);
    }

    /// Handler 0x65a3a0: IsDead is `health <= 0`.
    #[test]
    fn a_creature_with_no_health_is_dead() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let dead = |w: &mut World| call(w, "IsDead", vec![Variable::Object(pc)]);
        assert_eq!(dead(&mut world), Variable::Int(0));
        world
            .rules
            .creatures
            .entry(pc)
            .or_default()
            .current
            .insert(crate::rules::tables::HEALTH, 0.0);
        assert_eq!(dead(&mut world), Variable::Int(1));
    }

    /// Routines whose handler looks the object up as one kind (creature, item, placeable) and otherwise keeps its
    /// initial value: each must answer that value for an object of another kind and for an invalid object.
    /// The table is generated from the handlers (kind of the first lookup, initial value).
    const KIND_PROBES: &[(&str, &str, &str, &str, &str)] = &[
        ("GetObjectType", "Int", "raw", "0", "o"),
        ("IsDestroyable", "Int", "data", "0", "o"),
        ("IsPlot", "Int", "data", "0", "o"),
        ("IsImmortal", "Int", "data", "0", "o"),
        ("GetThreatEnemy", "Object", "creature", "INV", "o,i"),
        ("GetThreatValueByIndex", "Float", "creature", "0.0", "o,i"),
        (
            "GetThreatValueByObjectID",
            "Float",
            "creature",
            "0.0",
            "o,o",
        ),
        ("GetCreatureGender", "Int", "raw", "-1", "o"),
        ("GetCreatureRacialType", "Int", "raw", "-1", "o"),
        ("IsAbilityAvailable", "Int", "creature", "0", "o,i"),
        ("TriggerPerception", "Int", "creature", "0", "o,o"),
        ("GetStoreMaxBuyPrice", "Int", "data", "-1", "o"),
        ("ClearAllCommands", "Int", "data", "0", "o,i"),
        ("GetActiveWeaponSet", "Int", "creature", "0", "o"),
        ("GetCreatureGoreLevel", "Float", "creature", "0.0", "o"),
        ("GetItemHeraldry", "Int", "item", "0", "o"),
        ("HasConversation", "Int", "data", "0", "o"),
        ("GetItemAttackRating", "Float", "item", "0.0", "o"),
        ("GetBaseItemType", "Int", "item", "0", "o"),
        ("GetPlaceableAction", "Int", "placeable", "0", "o"),
        ("GetPlaceableAutoRemoveKey", "Int", "placeable", "0", "o"),
        ("GetPlaceableKeyRequired", "Int", "placeable", "0", "o"),
        ("GetPlaceablePickLockLevel", "Int", "placeable", "0", "o"),
        ("GetPlaceableTreasureRank", "Int", "placeable", "0", "o"),
        ("GetPlaceableTreasureCategory", "Int", "placeable", "0", "o"),
        ("GetCreatureBodyBag", "Object", "creature", "INV", "o"),
        ("GetCreatureTreasureCategory", "Int", "creature", "0", "o"),
        ("GetClassRank", "Int", "creature", "0", "o,i"),
        ("GetPackage", "Int", "creature", "0", "o"),
        ("GetPackageAI", "Int", "creature", "0", "o"),
        ("GetCanDiePermanently", "Int", "creature", "0", "o"),
        ("GetCombatantType", "Int", "creature", "0", "o"),
        ("GetItemStat", "Float", "item", "0.0", "o,i"),
        ("IsHumanoid", "Int", "data", "0", "o"),
        ("CheckLineOfSightObject", "Int", "raw", "0", "o,o"),
        ("GetNameStrref", "Int", "data", "0", "o"),
        ("GetItemMaterialType", "Int", "item", "0", "o"),
        ("GetItemMaterialProgression", "Int", "item", "0", "o"),
        ("GetCreatureMoney", "Int", "creature", "0", "o"),
        ("GetQuickslot", "Int", "creature", "0", "o,i"),
        ("GetCanLevelUp", "Int", "creature", "0", "o"),
        ("GetAutoLevelUp", "Int", "creature", "0", "o"),
        ("GetItemValue", "Int", "item", "0", "o"),
        ("IsItemIrremovable", "Int", "item", "0", "o"),
        ("IsItemIndestructible", "Int", "item", "0", "o"),
        ("GetMaxInventorySize", "Int", "creature", "-1", "o"),
        ("GetBackgroundDefaultsIndex", "Int", "creature", "-1", "o"),
        ("GetThreatTableSize", "Int", "creature", "0", "o"),
        ("GetCreaturePropertyType", "Int", "creature", "0", "o,i"),
        ("GetCommandQueueSize", "Int", "data", "0", "o"),
        ("IsModalAbilityActive", "Int", "creature", "0", "o,i"),
    ];

    #[test]
    fn handler_defaults_for_wrong_kind_and_invalid_objects() {
        use crate::world::{object_type, Object};
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let item = world.create_item(pc, "sword", "t", 1).unwrap();
        let placeable = world.insert(Object::new(object_type::PLACEABLE, "plc"));
        let mut bad = Vec::new();
        for &(name, ret, kind, expect, args) in KIND_PROBES {
            let mut targets = vec![ObjectId::INVALID];
            match kind {
                "creature" => targets.extend([placeable, item]),
                "item" => targets.extend([pc, placeable]),
                "placeable" => targets.extend([pc, item]),
                _ => {}
            }
            for target in targets {
                let params: Vec<Variable> = args
                    .split(',')
                    .map(|a| match a {
                        "o" => Variable::Object(target),
                        "f" => Variable::Float(0.0),
                        "v" => Variable::Vector([0.0; 3]),
                        "n" => Variable::EngineType(None),
                        _ => Variable::Int(0),
                    })
                    .collect();
                let want = match (ret, expect) {
                    ("Object", _) => Variable::Object(ObjectId::INVALID),
                    ("Float", e) => Variable::Float(e.parse().unwrap()),
                    (_, e) => Variable::Int(e.parse().unwrap()),
                };
                let got = call(&mut world, name, params);
                if got != want {
                    bad.push(format!("{name}({target:?}): {got:?}, want {want:?}"));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;
    use crate::chargen::POOL_ATTRIBUTES;
    use crate::rules::tables::{Tables, EXPERIENCE, LEVEL};
    use crate::rules::{level_points, LevelPoints, Rules};

    /// Experience thresholds of rows 0..4 (the first rows of `exptable`).
    fn world_with_thresholds() -> World {
        let mut world = crate::world::test_world();
        let tables = Tables {
            xp_for_level: vec![0, 1, 2001, 4501, 7501],
            ..Default::default()
        };
        world.rules = Rules::for_tests(tables);
        world
    }

    /// A script's XP write (the reward code) stores the value and nothing else: the reward code grants
    /// the points and sets CanLevelUp itself, and Level only rises when the level-up is finished.
    #[test]
    fn a_script_writing_experience_does_not_change_the_level() {
        let mut world = world_with_thresholds();
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, LEVEL, 1.0);
        write_property(&mut world, pc, EXPERIENCE, PROPERTY_BASE, 2001.0);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 1);
        assert_eq!(world.game.int(pc, "CanLevelUp"), 0);
        assert_eq!(world.rules.base(pc, POOL_ATTRIBUTES), 0.0);
    }

    /// Pass 751: the hero's level becoming due sends PLAYER_LEVEL_UP (24) to `sys_chargen`, the hero as event object 0;
    /// a companion's does not.
    #[test]
    fn the_heros_level_up_sends_player_level_up_to_sys_chargen() {
        let mut world = world_with_thresholds();
        let pc = world.create_fake_pc();
        let ally = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world.rules.set_base(pc, LEVEL, 1.0);
        world.rules.set_base(ally, LEVEL, 1.0);
        world.set_experience(ally, 2001.0);
        while let Some(signal) = world.queue.pop_signal() {
            assert_ne!(signal.event.event_type, EventType::PLAYER_LEVEL_UP);
        }
        world.set_experience(pc, 2001.0);
        let mut seen = false;
        while let Some(signal) = world.queue.pop_signal() {
            if signal.event.event_type == EventType::PLAYER_LEVEL_UP {
                assert_eq!(signal.script.as_deref(), Some("sys_chargen"));
                seen = true;
            }
        }
        assert!(seen);
    }

    /// The debug `play xp` path: the XP threshold of the next level makes the level-up due, with its
    /// points granted once. Finishing raises the level by one, and a larger award leaves the next
    /// level due at once.
    #[test]
    fn experience_makes_the_level_up_due_until_it_is_finished() {
        let mut world = world_with_thresholds();
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, LEVEL, 1.0);
        world.set_experience(pc, 1500.0);
        assert_eq!(world.game.int(pc, "CanLevelUp"), 0);
        world.set_experience(pc, 2001.0);
        assert_eq!(
            world.rules.base(pc, LEVEL) as i32,
            1,
            "the level waits for the finish"
        );
        assert_eq!(world.game.int(pc, "CanLevelUp"), 1);
        assert_eq!(world.rules.base(pc, POOL_ATTRIBUTES), 3.0);
        assert!(world
            .party_alerts()
            .iter()
            .any(|a| a.kind == crate::alerts::ALERT_LEVEL_UP && a.object == pc));
        // Writing it again grants nothing more while the level-up is pending.
        world.set_experience(pc, 2100.0);
        assert_eq!(world.rules.base(pc, POOL_ATTRIBUTES), 3.0);

        world.finish_level_up(pc);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 2);
        assert_eq!(world.game.int(pc, "CanLevelUp"), 0);
        // Finishing again does nothing: there is no level-up pending.
        world.finish_level_up(pc);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 2);
    }

    #[test]
    fn a_large_award_leaves_the_next_level_due_after_the_finish() {
        let mut world = world_with_thresholds();
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, LEVEL, 1.0);
        world.set_experience(pc, 5000.0);
        assert_eq!(world.game.int(pc, "CanLevelUp"), 1);
        world.finish_level_up(pc);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 2);
        assert_eq!(
            world.game.int(pc, "CanLevelUp"),
            1,
            "XP 5000 reaches level 3 (4501)"
        );
        assert_eq!(
            world.rules.base(pc, POOL_ATTRIBUTES),
            6.0,
            "one grant per level"
        );
        world.finish_level_up(pc);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 3);
        assert_eq!(world.game.int(pc, "CanLevelUp"), 0, "7501 is not reached");
    }

    #[test]
    fn the_level_stops_at_the_cap() {
        let mut world = world_with_thresholds();
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, LEVEL, 4.0);
        world.set_experience(pc, 1e9);
        assert_eq!(
            world.game.int(pc, "CanLevelUp"),
            0,
            "no level above the cap"
        );
        world.finish_level_up(pc);
        assert_eq!(world.rules.base(pc, LEVEL) as i32, 4);
    }

    #[test]
    fn a_level_gives_attribute_points_and_talent_and_skill_points_by_its_class_rate() {
        use crate::rules::tables::ClassDef;
        let warrior = ClassDef {
            levels_per_ability: 1,
            levels_per_skill: 3,
            ..Default::default()
        };
        assert_eq!(
            level_points(Some(&warrior), 2),
            LevelPoints {
                attributes: 3,
                talents: 1,
                skills: 0
            }
        );
        assert_eq!(
            level_points(Some(&warrior), 3),
            LevelPoints {
                attributes: 3,
                talents: 1,
                skills: 1
            }
        );
        // A class with no rate gets none of that kind; a creature with no class row gets no talents.
        let none = ClassDef::default();
        assert_eq!(
            level_points(Some(&none), 3),
            LevelPoints {
                attributes: 3,
                talents: 0,
                skills: 0
            }
        );
        assert_eq!(
            level_points(None, 3),
            LevelPoints {
                attributes: 3,
                talents: 0,
                skills: 0
            }
        );
    }

    #[test]
    fn healing_modifier_follows_the_difficulty_row() {
        use crate::rules::tables::DifficultyDef;
        let mut world = world_with_thresholds();
        world.rules.tables.difficulties = [(0, 1.75), (1, 1.0), (2, 0.85)]
            .into_iter()
            .map(|(id, healing_modifier)| {
                (
                    id,
                    DifficultyDef {
                        healing_modifier,
                        ..Default::default()
                    },
                )
            })
            .collect();
        // Unset means Normal, as the options default is.
        assert_eq!(world.healing_modifier(), 1.0);
        world
            .game
            .set_int(crate::game_state::GLOBAL, "Difficulty", 0);
        assert_eq!(world.healing_modifier(), 1.75);
        world
            .game
            .set_int(crate::game_state::GLOBAL, "Difficulty", 2);
        assert_eq!(world.healing_modifier(), 0.85);
    }

    #[test]
    fn an_injury_lowers_its_property_permanently() {
        use crate::rules::tables::{InjuryDef, CUNNING};
        let mut world = world_with_thresholds();
        world.rules.tables.injuries.insert(
            1,
            InjuryDef {
                label: "Cracked Skull".into(),
                auto_apply: true,
                effect: 1012,
                property: CUNNING,
                amount: -5.0,
            },
        );
        world.rules.tables.injuries.insert(
            14,
            InjuryDef {
                effect: 2004,
                ..Default::default()
            },
        );
        let pc = world.create_fake_pc();
        world.rules.set_base(pc, CUNNING, 12.0);
        assert!(world.add_injury(pc, 1));
        assert_eq!(world.rules.value(pc, CUNNING), 7.0);
        // The CUT row's effect is not decoded, and a missing row is not an injury.
        assert!(!world.add_injury(pc, 14));
        assert!(!world.add_injury(pc, 99));
        assert_eq!(world.rules.value(pc, CUNNING), 7.0);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn injuries_table_matches_the_install() {
        use crate::rules::tables::{Tables, CUNNING};
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&dir).expect("indexing the install");
        let tables = Tables::load(&rm);
        // Row 0 is the INVALID_GUI placeholder; rows 1..=14 are the injuries (14 is CUT).
        assert_eq!(tables.injuries.len(), 15);
        let skull = &tables.injuries[&1];
        assert_eq!(
            (skull.effect, skull.property, skull.amount),
            (1012, CUNNING, -5.0)
        );
        assert_eq!(tables.injuries[&14].effect, 2004);
    }
}
