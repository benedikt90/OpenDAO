//! Command routines: the Command* builders, the queue routines (AddCommand, ClearAllCommands,
//! GetCurrentCommand and the rest), the command accessors, facing, and the attack and use
//! queries. The queue and what the commands do are in [`crate::actions`].
//!
//! A Command* routine builds a command and returns it; AddCommand queues it. The routine's
//! arguments are kept on the command in the slots the engine's builder uses (GetCommandInt,
//! GetCommandFloat, GetCommandObject read them; the layouts are in `NOTES.md`, "Deep
//! verification: commands and AI"). The builders accept any object id, existing or not, as the
//! engine does (handlers 0x66e710 and the others only pop it); the command then fails when it runs.

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::actions::{
    command_of, command_value, location_of, new_command, Body, Command, CommandType, Goal, Handle,
    Location,
};
use crate::facing;
use crate::physics::Vec3;
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("CommandMoveToLocation", command_move_to_location),
    ("CommandMoveToObject", command_move_to_object),
    ("CommandMoveAwayFromObject", command_move_away_from_object),
    (
        "CommandMoveToMultiLocations",
        command_move_to_multi_locations,
    ),
    ("CommandFly", command_fly),
    ("CommandWait", command_wait),
    ("CommandPlayAnimation", command_play_animation),
    ("CommandAttack", command_attack),
    ("CommandJumpToObject", command_jump_to_object),
    ("CommandJumpToLocation", command_jump_to_location),
    ("CommandUseObject", command_use_object),
    ("CommandUseAbility", command_use_ability),
    ("CommandStartConversation", command_start_conversation),
    ("CommandEquipItem", command_equip_item),
    ("CommandUnequipItem", command_unequip_item),
    ("CommandDeathBlow", command_death_blow),
    ("CommandSheatheWeapons", command_sheathe_weapons),
    ("CommandUnsheatheWeapons", command_unsheathe_weapons),
    ("CommandSwitchWeaponSet", command_switch_weapon_set),
    ("CommandTurn", command_turn),
    ("AddCommand", add_command),
    ("RemoveCommand", remove_command),
    ("RemoveCommandByIndex", remove_command_by_index),
    ("ClearAllCommands", clear_all_commands),
    ("ClearCurrentCommand", clear_current_command),
    ("GetCurrentCommand", get_current_command),
    ("GetCommandByIndex", get_command_by_index),
    ("GetCommandQueueSize", get_command_queue_size),
    ("GetPreviousCommand", get_previous_command),
    ("GetCommandType", get_command_type),
    ("GetCommandPriority", get_command_priority),
    ("GetCommandIsPlayerIssued", get_command_is_player_issued),
    ("GetCommandInt", get_command_int),
    ("SetCommandInt", set_command_int),
    ("GetCommandFloat", get_command_float),
    ("SetCommandFloat", set_command_float),
    ("GetCommandObject", get_command_object),
    ("SetCommandObject", set_command_object),
    ("SetCommandResult", set_command_result),
    ("GetFacing", get_facing),
    ("SetFacing", set_facing),
    ("SetFacingPosition", set_facing_position),
    ("SetFacingObject", set_facing_object),
    ("PlayAdditiveAnimation", play_additive_animation),
    ("GetAttackTarget", get_attack_target),
    ("IsMoving", is_moving),
    ("InteractWithObject", interact_with_object),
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

/// A new command for `body`, with `fill` setting the slots the engine's builder sets.
fn command(ty: CommandType, body: Body, fill: impl FnOnce(&mut Command)) -> Variable {
    let handle = new_command(ty, body);
    fill(&mut handle.borrow_mut());
    command_value(&handle)
}

/// The object in parameter `n`, whether or not it exists (the engine's builders pop the id and
/// leave the check to the command).
fn raw_object(ctx: &FunctionContext<'_>, n: usize) -> Result<ObjectId, Error> {
    ctx.params[n].as_object()
}

/// The null command handle.
fn null_command() -> Variable {
    Variable::EngineType(None)
}

/// The command in parameter `n`, if it is one.
fn command_param(ctx: &FunctionContext<'_>, n: usize) -> Option<Handle> {
    ctx.params.get(n).and_then(command_of)
}

/// The location in parameter `n`, if it is one.
fn location_param(ctx: &FunctionContext<'_>, n: usize) -> Option<Location> {
    ctx.params.get(n).and_then(location_of)
}

/// Run `f` on the command in parameter `n`, if there is one.
fn with_command<T>(
    ctx: &FunctionContext<'_>,
    n: usize,
    default: T,
    f: impl FnOnce(&mut Command) -> T,
) -> T {
    match command_param(ctx, n) {
        Some(handle) => f(&mut handle.borrow_mut()),
        None => default,
    }
}

/// The command's own values after the first, returned as the same handle (the Set* routines that
/// return a command).
fn same_command(ctx: &mut FunctionContext<'_>) {
    ctx.ret = ctx.params.first().cloned().unwrap_or(null_command());
}

fn point_of(location: Location) -> Vec3 {
    location.position
}

/// `CommandMoveToLocation(location, bRun = 1, arg3 = 0)`, handler 0x66f080: type 20, run flag in
/// the flag slot 1, the third argument in flag slot 10 (read by the walk, not decoded), position
/// and orientation of the location as vectors 0 and 1.
fn command_move_to_location(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = match location_param(ctx, 0) {
        Some(location) => {
            let fast = ctx.params[1].as_int()? != 0;
            let direction = super::funcs_query::location_of(&ctx.params[0]).map_or_else(
                || facing::script_direction(location.facing, true),
                |location| location.orientation,
            );
            command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point(point_of(location))],
                    fast,
                    straight: false,
                },
                |cmd| cmd.set_arrival_direction(direction),
            )
        }
        None => null_command(),
    };
    Ok(())
}

/// `CommandMoveToObject(target, bRun = 1, fRange = 0, arg4 = 0, fMax = 0)`, handler 0x66f260:
/// type 21, object slot 0 the target, float slot 1 the range and float slot 0 the larger of
/// the range and the fifth argument.
fn command_move_to_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    let fast = ctx.params[1].as_int()? != 0;
    let range = ctx.params[2].as_float()?;
    let longest = ctx.params[4].as_float()?.max(range);
    ctx.ret = command(
        CommandType::MoveToObject,
        Body::Walk {
            goals: vec![Goal::Object {
                target,
                range: range.max(0.0),
            }],
            fast,
            straight: false,
        },
        |c| {
            c.objects.insert(0, target);
            c.floats.insert(0, longest);
            c.floats.insert(1, range);
        },
    );
    Ok(())
}

/// `CommandMoveAwayFromObject(target, fDistance, bRun = 1)`, handler 0x66f430: type 16, object
/// slot 0, float slots 0, 1 and 4 hold 0.5, 0 and the distance.
fn command_move_away_from_object(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    let distance = ctx.params[1].as_float()?;
    let fast = ctx.params[2].as_int()? != 0;
    ctx.ret = command(
        CommandType::MoveAwayFromObject,
        Body::Walk {
            goals: vec![Goal::Away {
                target,
                distance: distance.max(0.0),
            }],
            fast,
            straight: false,
        },
        |c| {
            c.objects.insert(0, target);
            c.floats.insert(0, 0.5);
            c.floats.insert(1, 0.0);
            c.floats.insert(4, distance);
        },
    );
    Ok(())
}

fn command_move_to_multi_locations(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let array = ctx.params[0].as_array()?.clone();
    let goals: Vec<Goal> = array
        .borrow()
        .iter()
        .filter_map(location_of)
        .map(|location| Goal::Point(point_of(location)))
        .collect();
    ctx.ret = if goals.is_empty() {
        null_command()
    } else {
        let fast = ctx.params[1].as_int()? != 0;
        command(
            CommandType::MoveToMultiLocations,
            Body::Walk {
                goals,
                fast,
                straight: false,
            },
            |_| {},
        )
    };
    Ok(())
}

/// `CommandFly(location, arg2 = 0)`, handler 0x66f5c0: type 42, a static command.
fn command_fly(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match location_param(ctx, 0) {
        Some(location) => command(
            CommandType::Fly,
            Body::Walk {
                goals: vec![Goal::Point(point_of(location))],
                fast: true,
                straight: true,
            },
            |c| c.is_static = true,
        ),
        None => null_command(),
    };
    Ok(())
}

/// The milliseconds the engine keeps for a wait of `seconds` (handler 0x66fdb0): a value at or
/// below zero is zero, then `seconds * 1000` (in double precision) truncated.
pub(crate) fn wait_milliseconds(seconds: f32) -> i32 {
    if seconds > 0.0 {
        (f64::from(seconds) * 1000.0) as i32
    } else {
        0
    }
}

/// `CommandWait(fSeconds)`, handler 0x66fdb0: type 13; the time is an integer number of
/// milliseconds in int slot 0 (a negative time is zero). The command counts whole milliseconds.
fn command_wait(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ms = wait_milliseconds(ctx.params[0].as_float()?);
    ctx.ret = command(
        CommandType::Wait,
        Body::Wait {
            seconds: ms as f32 / 1000.0,
        },
        |c| {
            c.ints.insert(0, ms);
        },
    );
    Ok(())
}

/// `CommandPlayAnimation(nAnimation, arg2, arg3, arg4 = 1)`, handler 0x66fc20: type 14, the
/// animation in int slot 0 and the second argument in int slot 2 (the number of loops, from the
/// scripts' debug strings; 99 and over a long hold: unverified).
fn command_play_animation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let animation = ctx.params[0].as_int()?;
    let loops = ctx.params.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
    let seconds = world.animation_seconds(animation, loops);
    ctx.ret = command(
        CommandType::PlayAnimation,
        Body::Animate { animation, seconds },
        |c| {
            c.ints.insert(0, animation);
            c.ints.insert(2, loops);
        },
    );
    Ok(())
}

/// `CommandAttack(target, arg2 = 0)`, handler 0x66e710: type 1, object slot 0, int slot 2 the
/// second argument.
fn command_attack(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    let second = ctx.params[1].as_int()?;
    ctx.ret = command(CommandType::Attack, Body::Attack { target }, |c| {
        c.objects.insert(0, target);
        c.ints.insert(2, second);
    });
    Ok(())
}

/// `CommandJumpToObject(target)`, handler 0x66fef0: type 9, object slot 0.
fn command_jump_to_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    ctx.ret = command(
        CommandType::JumpToObject,
        Body::Jump {
            goal: Goal::Object { target, range: 0.0 },
        },
        |c| {
            c.objects.insert(0, target);
        },
    );
    Ok(())
}

/// `CommandJumpToLocation(location)`, handler 0x670010: type 10, object slot 0 the location's
/// area.
fn command_jump_to_location(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = match location_param(ctx, 0) {
        Some(location) => command(
            CommandType::JumpToLocation,
            Body::Jump {
                goal: Goal::Point(point_of(location)),
            },
            |c| {
                c.objects.insert(0, location.area);
            },
        ),
        None => null_command(),
    };
    Ok(())
}

/// `CommandUseObject(target, arg2)`, handler 0x66f770: type 31, object slot 0, int slot 0 the
/// second argument.
fn command_use_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    let second = ctx.params[1].as_int()?;
    ctx.ret = command(CommandType::UseObject, Body::Use { target }, |c| {
        c.objects.insert(0, target);
        c.ints.insert(0, second);
    });
    Ok(())
}

/// `CommandUseAbility(ability, target, location, range, string)`, handler 0x6701b0: type 25,
/// int slot 0 the ability, object slot 0 the target (slot 1 the invalid object), float slot 0
/// the range, vector slot 0 the location. The ability command is in [`crate::abilities`].
fn command_use_ability(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ability = ctx.params[0].as_int()?;
    let target = object_param(world, ctx, 1).unwrap_or(ObjectId::INVALID);
    let raw_target = raw_object(ctx, 1)?;
    let range = ctx.params[3].as_float()?;
    let location = ctx.params[2].as_vector().ok().filter(|v| *v != [0.0; 3]);
    let usage = crate::abilities::AbilityUse {
        ability,
        target,
        location,
    };
    ctx.ret = command(CommandType::UseAbility, Body::Ability(usage), |c| {
        c.ints.insert(0, ability);
        c.objects.insert(0, raw_target);
        c.objects.insert(1, ObjectId::INVALID);
        c.floats.insert(0, range);
    });
    Ok(())
}

/// `CommandStartConversation(target, resref)`, handler 0x66e1f0: type 18, object slot 0.
fn command_start_conversation(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let listener = raw_object(ctx, 0)?;
    ctx.ret = command(
        CommandType::StartConversation,
        Body::Converse {
            listener,
            resref: ctx.params[1].as_str()?.to_string(),
        },
        |c| {
            c.objects.insert(0, listener);
        },
    );
    Ok(())
}

/// `CommandEquipItem(item, nSlot = 255, arg3 = -1)`, handler 0x66f8b0: type 29, object slot 0,
/// int slots 0 and 1 the two integers.
fn command_equip_item(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let item = raw_object(ctx, 0)?;
    let slot = ctx.params[1].as_int()?;
    let third = ctx.params[2].as_int()?;
    ctx.ret = command(CommandType::EquipItem, Body::Equip { item, slot }, |c| {
        c.objects.insert(0, item);
        c.ints.insert(0, slot);
        c.ints.insert(1, third);
    });
    Ok(())
}

/// `CommandUnequipItem(item)`, same handler: type 30, object slot 0.
fn command_unequip_item(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let item = raw_object(ctx, 0)?;
    ctx.ret = command(CommandType::UnequipItem, Body::Unequip { item }, |c| {
        c.objects.insert(0, item);
    });
    Ok(())
}

/// `CommandDeathBlow(target, arg2 = 0)`, handler 0x66e860: type 38, int slot 0 the second
/// argument, object slot 0, a static command.
fn command_death_blow(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = raw_object(ctx, 0)?;
    let second = ctx.params[1].as_int()?;
    ctx.ret = command(CommandType::DeathBlow, Body::Kill { target }, |c| {
        c.is_static = true;
        c.ints.insert(0, second);
        c.objects.insert(0, target);
    });
    Ok(())
}

/// `CommandSheatheWeapons()`, handler 0x66fb30 (shared with the unsheathe routine): type 39,
/// int slot 0 is 0 to sheathe and 1 to unsheathe.
fn command_sheathe_weapons(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = command(
        CommandType::SheatheWeapons,
        Body::Draw { drawn: false },
        |c| {
            c.ints.insert(0, 0);
        },
    );
    Ok(())
}

fn command_unsheathe_weapons(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = command(
        CommandType::UnsheatheWeapons,
        Body::Draw { drawn: true },
        |c| {
            c.ints.insert(0, 1);
        },
    );
    Ok(())
}

/// `CommandSwitchWeaponSet(nSet)`, handler 0x66fa20: type 40, int slot 0. The set is switched when the command
/// runs (`Body::WeaponSet`).
fn command_switch_weapon_set(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let set = ctx.params[0].as_int()?;
    ctx.ret = command(CommandType::SwitchWeaponSet, Body::WeaponSet { set }, |c| {
        c.ints.insert(0, set);
    });
    Ok(())
}

/// `CommandTurn(fDegrees)`, handler 0x66e9d0: type 41, the angle as a vector (0x4eae30).
fn command_turn(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let degrees = ctx.params[0].as_float()?;
    ctx.ret = command(CommandType::Turn, Body::Turn { degrees }, |_| {});
    Ok(())
}

/// `AddCommand(object, command, bAddToFront, bStatic, nPriority = -1)`, handler 0x66e0e0 and
/// the object's add function 0x73cd10. The third argument chooses the front or the back of
/// the waiting list; the fourth is stored as the command's static flag before it is added;
/// priority 1 to 3 clear the commands that are not static first, and -1 takes that value from the
/// `commands` sheet by the command's type (`World::add_behavior`). A missing object or command
/// gives 0. (The port used to read the third argument as "player issued" and the fourth as
/// "front", and ordered the queue by priority.)
fn add_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let front = ctx.params[2].as_int()? != 0;
    let is_static = ctx.params[3].as_int()? != 0;
    let priority = ctx.params[4].as_int()?;
    let queued = match (object_param(world, ctx, 0), command_param(ctx, 1)) {
        (Some(owner), Some(handle)) => {
            handle.borrow_mut().is_static = is_static;
            world.add_command(owner, &handle, false, front, Some(priority))
        }
        _ => false,
    };
    ctx.ret = Variable::Int(queued as i32);
    Ok(())
}

/// `RemoveCommand(object, command)` (0x66eb20, object function 0x73c9e0): the running command
/// is cancelled if it is the one, else the waiting list is searched for it.
fn remove_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let (Some(owner), Some(handle)) = (object_param(world, ctx, 0), command_param(ctx, 1)) {
        world.cancel_command(owner, &handle);
    }
    Ok(())
}

/// `RemoveCommandByIndex(object, index)` (0x65c040, object function 0x73ca90): the index counts
/// the waiting list, not the running command.
fn remove_command_by_index(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    if let Some(owner) = object_param(world, ctx, 0) {
        if let Some(handle) = usize::try_from(index)
            .ok()
            .and_then(|i| world.waiting_commands(owner).get(i).cloned())
        {
            world.cancel_command(owner, &handle);
        }
    }
    Ok(())
}

/// `ClearAllCommands(object, bClearAll = 1)` (0x65bde0, object function 0x73c930). Returns 1
/// if the object exists. Commands that are static stay.
fn clear_all_commands(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let all = ctx.params[1].as_int()? == 1;
    let cleared = match object_param(world, ctx, 0) {
        Some(owner) => {
            world.clear_commands(owner, all);
            true
        }
        None => false,
    };
    ctx.ret = Variable::Int(cleared as i32);
    Ok(())
}

/// `ClearCurrentCommand(object)` (0x65bf50, 0x73c730): cancels the running command unless it
/// is static.
fn clear_current_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(owner) = object_param(world, ctx, 0) {
        if let Some(handle) = world.running_command(owner) {
            if !handle.borrow().is_static {
                world.cancel_command(owner, &handle);
            }
        }
    }
    Ok(())
}

/// `GetCurrentCommand(object)` (0x65bef0, 0x73c5f0): the command that has been picked up.
fn get_current_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match object_param(world, ctx, 0).and_then(|o| world.running_command(o)) {
        Some(handle) => command_value(&handle),
        None => null_command(),
    };
    Ok(())
}

/// `GetCommandByIndex(object, index)` (0x65bfa0, 0x73c6d0): the index counts the waiting list.
fn get_command_by_index(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    ctx.ret = match object_param(world, ctx, 0) {
        Some(owner) => usize::try_from(index)
            .ok()
            .and_then(|i| world.waiting_commands(owner).get(i).cloned())
            .map_or(null_command(), |handle| command_value(&handle)),
        None => null_command(),
    };
    Ok(())
}

/// `GetCommandQueueSize(object)` (0x66d1c0): the size of the waiting list at object+0x2cc, which
/// does not include the running command.
fn get_command_queue_size(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let size = object_param(world, ctx, 0).map_or(0, |owner| world.waiting_commands(owner).len());
    ctx.ret = Variable::Int(size as i32);
    Ok(())
}

fn get_previous_command(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = match object_param(world, ctx, 0).and_then(|o| world.previous_command(o)) {
        Some(handle) => command_value(&handle),
        None => null_command(),
    };
    Ok(())
}

fn get_command_type(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ty = with_command(ctx, 0, CommandType::Invalid, |c| c.ty);
    // The engine builds unsheathe as type 39 with int slot 0 = 1; the port's own type id is
    // only internal.
    let ty = if ty == CommandType::UnsheatheWeapons {
        CommandType::SheatheWeapons
    } else {
        ty
    };
    ctx.ret = Variable::Int(ty as i32);
    Ok(())
}

/// Handler 0x66ec10 pops the command and answers 0 whatever it is: the priority is not kept on it.
fn get_command_priority(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(0);
    Ok(())
}

fn get_command_is_player_issued(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.ret = Variable::Int(with_command(ctx, 0, false, |c| c.player_issued) as i32);
    Ok(())
}

/// `GetCommandInt(command, index)`. Zero when nothing was stored at that index.
fn get_command_int(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    ctx.ret = Variable::Int(with_command(ctx, 0, 0, |c| {
        c.ints.get(&index).copied().unwrap_or(0)
    }));
    Ok(())
}

/// `SetCommandInt(command, value, index)`.
fn set_command_int(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_int()?;
    let index = ctx.params[2].as_int()?;
    with_command(ctx, 0, (), |c| {
        c.ints.insert(index, value);
    });
    Ok(())
}

fn get_command_float(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    ctx.ret = Variable::Float(with_command(ctx, 0, 0.0, |c| {
        c.floats.get(&index).copied().unwrap_or(0.0)
    }));
    Ok(())
}

/// `SetCommandFloat(command, value, index)`. Returns the command.
fn set_command_float(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let value = ctx.params[1].as_float()?;
    let index = ctx.params[2].as_int()?;
    with_command(ctx, 0, (), |c| {
        c.floats.insert(index, value);
    });
    same_command(ctx);
    Ok(())
}

fn get_command_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let object = with_command(ctx, 0, ObjectId::INVALID, |c| {
        c.objects.get(&index).copied().unwrap_or(ObjectId::INVALID)
    });
    ctx.ret = Variable::Object(object);
    Ok(())
}

/// `SetCommandObject(command, object, index)`. Returns the command.
fn set_command_object(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let object = ctx.params[1].as_object()?;
    let index = ctx.params[2].as_int()?;
    with_command(ctx, 0, (), |c| {
        c.objects.insert(index, object);
    });
    same_command(ctx);
    Ok(())
}

/// Set the result of the running command of `object`.
fn set_command_result(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let result = ctx.params[1].as_int()?;
    if let Some(handle) = object_param(world, ctx, 0).and_then(|o| world.current_command(o)) {
        handle.borrow_mut().result = result;
    }
    Ok(())
}

/// `GetFacing(object, flag = 1)`. Handler 0x655090 always answers in degrees: the flag does not choose radians, it
/// chooses whether the y component of the facing vector is negated before `atan2(-x, y)` (1, the default, negates
/// it). A missing object answers -1.0, the handler's initial value. The conversion is [`facing::script_angle_of`].
fn get_facing(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mirror_y = ctx.params[1].as_int()? == 1;
    let facing = object_param(world, ctx, 0)
        .and_then(|o| world.object(o))
        .map(|o| facing::script_angle_of(o.orientation, mirror_y));
    ctx.ret = Variable::Float(facing.unwrap_or(-1.0));
    Ok(())
}

/// `IsMoving(creature)`: 1 while the creature is walking. Handler 0x666550 tests a non-null pointer at
/// creature+0xb20 (the movement state, not decoded further); the port answers for a running walk command at the
/// head of the creature's queue. -1 is never returned: a missing or non-creature object gives 0.
fn is_moving(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let moving = object_param(world, ctx, 0)
        .and_then(|id| world.current_command(id))
        .is_some_and(|c| {
            let c = c.borrow();
            c.status == crate::actions::Status::Running
                && matches!(c.body, crate::actions::Body::Walk { .. })
        });
    ctx.ret = Variable::Int(moving as i32);
    Ok(())
}

/// `SetFacing(object, degrees, flag = 1)`, handler 0x6551d0. The flag only decides whether the
/// y component of the facing vector (-sin a, cos a) is negated (1, the default); GetFacing
/// undoes the same negation, so SetFacing(a, 0) reads back as `180 - a` through GetFacing(.., 1).
/// The turn is instant here (the engine animates active creatures through 0x655170).
fn set_facing(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let degrees = ctx.params[1].as_float()?;
    let mirror_y = ctx.params[2].as_int()? == 1;
    if let Some(o) = object_param(world, ctx, 0).and_then(|id| world.object_mut(id)) {
        o.orientation = facing::orientation_of_script_angle(degrees, mirror_y);
    }
    Ok(())
}

/// `SetFacingPosition(object, position)`: faces the 3-D direction from the object to the position.
/// Only its horizontal part is kept, since an orientation is a yaw.
fn set_facing_position(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = ctx.params[1].as_vector()?;
    if let Some(object) = object_param(world, ctx, 0) {
        if let Some(from) = world.object(object).map(|o| o.position) {
            world.face_direction(object, toward(from, target));
        }
    }
    Ok(())
}

/// `SetFacingObject(object, target, flag = 1)`, handler 0x655790: faces the vector to the target. The flag (default
/// 1) off negates the whole vector, so the object turns its back to the target.
fn set_facing_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = ctx.params[2].as_int()?;
    if let (Some(object), Some(target)) = (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        let from = world.object(object).map(|o| o.position);
        let to = world.object(target).map(|o| o.position);
        if let (Some(from), Some(to)) = (from, to) {
            let mut v = toward(from, to);
            if flag == 0 {
                v = v.map(|c| -c);
            }
            world.face_direction(object, v);
            if let Some(o) = world.object_mut(object) {
                o.overrides.facing_target = Some(target);
            }
        }
    }
    Ok(())
}

/// The vector from `from` to `to`.
fn toward(from: Vec3, to: Vec3) -> Vec3 {
    [to[0] - from[0], to[1] - from[1], to[2] - from[2]]
}

/// The animation is recorded on the object. Nothing plays it yet.
fn play_additive_animation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let animation = ctx.params[1].as_int()?;
    if let Some(object) = object_param(world, ctx, 0) {
        world.set_additive_animation(object, animation);
    }
    Ok(())
}

/// Routine 522 reads combat record +4. The attack and ability start handlers, combat
/// state changes and eligible cast completions maintain that cell.
fn get_attack_target(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = super::funcs_combat::creature_param(world, ctx, 0)
        .and_then(|owner| world.attack_target_record(owner))
        .unwrap_or(ObjectId::INVALID);
    ctx.ret = Variable::Object(target);
    Ok(())
}

/// `InteractWithObject(a, b, ...)` (0x65c110): both must be creatures (0x5d58c0); the engine then starts a pairwise
/// interaction animation on each (0x6a9390 stores the four interaction arguments at creature +0xc74..0xc80 and
/// 0x6a3920 begins it, unless the creature's action state is 0x25). It is the ambient system's two-creature
/// animation; no event is sent to either creature, so the port only validates and logs.
fn interact_with_object(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let is_creature = |world: &World, id: ObjectId| {
        world
            .object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
    };
    if let (Some(object), Some(target)) = (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        if is_creature(world, object) && is_creature(world, target) {
            world.script.push_log(format!(
                "[interaction] {object:?} with {target:?} (animation not played)"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use nwscript::ObjectId;

    use super::*;
    use crate::actions::{command_of, location_value, Status};
    use crate::script::host::testing::invoke;

    fn invoke_on(world: &mut World, name: &str, args: Vec<Variable>) -> Variable {
        let mut host = DaHost::dao(world);
        invoke(&mut host, name, args)
    }

    fn move_to(world: &mut World, x: f32, y: f32) -> Variable {
        let loc = location_value(Location {
            area: ObjectId::INVALID,
            position: [x, y, 0.0],
            facing: 0.0,
        });
        invoke_on(world, "CommandMoveToLocation", vec![loc, Variable::Int(0)])
    }

    #[test]
    fn move_to_location_finishes_facing_the_waypoint() {
        let mut world = crate::world::test_world();
        let actor = world.create_fake_pc();
        for (x, angle) in [(1.0, -112.5), (2.0, -125.0)] {
            let location = invoke_on(
                &mut world,
                "Location",
                vec![
                    Variable::Object(ObjectId::INVALID),
                    Variable::Vector([x, 0.0, 0.0]),
                    Variable::Float(angle),
                ],
            );
            let result = invoke_on(
                &mut world,
                "CommandMoveToLocation",
                vec![location, Variable::Int(0), Variable::Int(0)],
            );
            let command = command_of(&result).expect("walk command");
            assert!(world.add_command(actor, &command, false, false, None));
            for _ in 0..100 {
                world.tick(0.01);
                if (world.object(actor).unwrap().position[0] - x).abs() < 0.001 {
                    break;
                }
            }
            assert_eq!(command.borrow().status, Status::Running);
            let initial = facing::script_angle_of(world.object(actor).unwrap().orientation, true);
            assert!((initial - angle).abs() > 1.0);
            for _ in 0..50 {
                world.tick(0.01);
            }
            assert_eq!(command.borrow().status, Status::Done);
            assert_eq!(command.borrow().result, 1);
            let object = world.object(actor).unwrap();
            assert!((object.position[0] - x).abs() < 0.01);
            assert!((facing::script_angle_of(object.orientation, true) - angle).abs() < 0.01);
        }
    }

    /// 0x65c110 pops two objects and five ints, needs both to be creatures (0x5d58c0) and starts an interaction
    /// animation on each (0x6a9390 -> 0x6a3920): the ambient system's pairwise animation. No USE event reaches the
    /// target (the port fired USE on it, which ran the target's use handler).
    #[test]
    fn interact_with_object_is_an_animation_between_two_creatures_not_a_use() {
        use crate::events::EventType;
        use crate::world::object_type;
        let mut world = crate::world::test_world();
        let a = world.insert(crate::world::Object::new(object_type::CREATURE, "a"));
        let b = world.insert(crate::world::Object::new(object_type::CREATURE, "b"));
        let chest = world.insert(crate::world::Object::new(object_type::PLACEABLE, "chest"));
        for (who, target) in [(a, b), (a, chest), (chest, a)] {
            invoke_on(
                &mut world,
                "InteractWithObject",
                vec![
                    Variable::Object(who),
                    Variable::Object(target),
                    Variable::Int(1),
                ],
            );
        }
        assert!(
            !world
                .dispatched
                .iter()
                .any(|&(_, event)| event == EventType::USE),
            "no USE event: {:?}",
            world.dispatched
        );
    }

    #[test]
    fn a_built_command_has_its_type_and_is_queued_by_add_command() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let cmd = move_to(&mut world, 3.0, 4.0);
        assert_eq!(
            invoke_on(&mut world, "GetCommandType", vec![cmd.clone()]),
            Variable::Int(CommandType::MoveToLocation as i32)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandQueueSize",
                vec![Variable::Object(pc)]
            ),
            Variable::Int(0)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "AddCommand",
                vec![
                    Variable::Object(pc),
                    cmd.clone(),
                    Variable::Int(0),
                    Variable::Int(0),
                    Variable::Int(-1),
                ],
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandQueueSize",
                vec![Variable::Object(pc)]
            ),
            Variable::Int(1)
        );
        // It waits in the list; nothing is running until the next tick picks it up.
        let current = invoke_on(&mut world, "GetCurrentCommand", vec![Variable::Object(pc)]);
        assert!(command_of(&current).is_none());
        assert_eq!(command_of(&cmd).unwrap().borrow().status, Status::Pending);
        world.tick(0.1);
        let current = invoke_on(&mut world, "GetCurrentCommand", vec![Variable::Object(pc)]);
        assert!(command_of(&current).is_some());
        // The running command is not part of the waiting list.
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandQueueSize",
                vec![Variable::Object(pc)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn a_null_location_gives_a_null_command_that_cannot_be_queued() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let cmd = invoke_on(
            &mut world,
            "CommandMoveToLocation",
            vec![Variable::EngineType(None), Variable::Int(1)],
        );
        assert!(command_of(&cmd).is_none());
        let queued = invoke_on(
            &mut world,
            "AddCommand",
            vec![
                Variable::Object(pc),
                cmd,
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(-1),
            ],
        );
        assert_eq!(queued, Variable::Int(0));
    }

    #[test]
    fn command_arguments_are_kept_in_the_engine_slots() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        // Handler 0x66f260: object slot 0 the target, float slot 1 the range, float slot 0 the
        // larger of the range and the fifth argument; no int slot is set.
        let cmd = invoke_on(
            &mut world,
            "CommandMoveToObject",
            vec![
                Variable::Object(target),
                Variable::Int(1),
                Variable::Float(2.5),
                Variable::Int(0),
                Variable::Float(4.0),
            ],
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandObject",
                vec![cmd.clone(), Variable::Int(0)]
            ),
            Variable::Object(target)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandFloat",
                vec![cmd.clone(), Variable::Int(1)]
            ),
            Variable::Float(2.5)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandFloat",
                vec![cmd.clone(), Variable::Int(0)]
            ),
            Variable::Float(4.0)
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandInt",
                vec![cmd.clone(), Variable::Int(1)]
            ),
            Variable::Int(0)
        );
        invoke_on(
            &mut world,
            "SetCommandInt",
            vec![cmd.clone(), Variable::Int(9), Variable::Int(3)],
        );
        assert_eq!(
            invoke_on(&mut world, "GetCommandInt", vec![cmd, Variable::Int(3)]),
            Variable::Int(9)
        );
    }

    #[test]
    fn the_ability_command_keeps_the_ability_in_int_slot_0_and_the_target_in_object_slot_0() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        let cmd = invoke_on(
            &mut world,
            "CommandUseAbility",
            vec![
                Variable::Int(10_001),
                Variable::Object(target),
                Variable::Vector([0.0; 3]),
                Variable::Float(-1.0),
                Variable::String(String::new()),
            ],
        );
        assert_eq!(
            invoke_on(
                &mut world,
                "GetCommandInt",
                vec![cmd.clone(), Variable::Int(0)]
            ),
            Variable::Int(10_001)
        );
        assert_eq!(
            invoke_on(&mut world, "GetCommandObject", vec![cmd, Variable::Int(0)]),
            Variable::Object(target)
        );
    }

    #[test]
    fn a_wait_is_whole_milliseconds_and_a_negative_wait_is_zero() {
        assert_eq!(wait_milliseconds(2.5), 2500);
        assert_eq!(wait_milliseconds(0.0004), 0);
        assert_eq!(wait_milliseconds(0.1), 100);
        assert_eq!(wait_milliseconds(-3.0), 0);
        let mut world = crate::world::test_world();
        let cmd = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.7)]);
        assert_eq!(
            invoke_on(&mut world, "GetCommandInt", vec![cmd, Variable::Int(0)]),
            Variable::Int(1700)
        );
    }

    #[test]
    fn get_command_priority_is_always_zero() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let cmd = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.0)]);
        invoke_on(
            &mut world,
            "AddCommand",
            vec![
                Variable::Object(pc),
                cmd.clone(),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Int(7),
            ],
        );
        assert_eq!(
            invoke_on(&mut world, "GetCommandPriority", vec![cmd]),
            Variable::Int(0)
        );
    }

    #[test]
    fn a_builder_accepts_an_object_that_does_not_exist() {
        let mut world = crate::world::test_world();
        let cmd = invoke_on(
            &mut world,
            "CommandAttack",
            vec![Variable::Object(ObjectId::INVALID), Variable::Int(0)],
        );
        assert_eq!(
            invoke_on(&mut world, "GetCommandType", vec![cmd]),
            Variable::Int(CommandType::Attack as i32)
        );
    }

    fn add(world: &mut World, pc: ObjectId, cmd: &Variable, front: i32, stat: i32, prio: i32) {
        invoke_on(
            world,
            "AddCommand",
            vec![
                Variable::Object(pc),
                cmd.clone(),
                Variable::Int(front),
                Variable::Int(stat),
                Variable::Int(prio),
            ],
        );
    }

    fn size(world: &mut World, pc: ObjectId) -> Variable {
        invoke_on(world, "GetCommandQueueSize", vec![Variable::Object(pc)])
    }

    #[test]
    fn the_third_argument_is_the_front_flag_and_the_priority_does_not_order_the_queue() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let first = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        let second = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.0)]);
        let third = invoke_on(&mut world, "CommandWait", vec![Variable::Float(2.0)]);
        add(&mut world, pc, &first, 0, 0, -1);
        add(&mut world, pc, &second, 0, 0, 7);
        add(&mut world, pc, &third, 1, 0, -1);
        let at = |world: &mut World, i: i32| {
            invoke_on(
                world,
                "GetCommandByIndex",
                vec![Variable::Object(pc), Variable::Int(i)],
            )
        };
        let order: Vec<_> = (0..3)
            .map(|i| command_of(&at(&mut world, i)).unwrap())
            .collect();
        assert!(Rc::ptr_eq(&order[0], &command_of(&third).unwrap()));
        assert!(Rc::ptr_eq(&order[1], &command_of(&first).unwrap()));
        assert!(Rc::ptr_eq(&order[2], &command_of(&second).unwrap()));
        let previous = invoke_on(&mut world, "GetPreviousCommand", vec![Variable::Object(pc)]);
        assert!(command_of(&previous).is_none());
    }

    #[test]
    fn clear_all_commands_keeps_static_commands() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let auto = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.0)]);
        let kept = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.0)]);
        add(&mut world, pc, &auto, 0, 0, -1);
        add(&mut world, pc, &kept, 0, 1, -1);
        assert_eq!(
            invoke_on(
                &mut world,
                "ClearAllCommands",
                vec![Variable::Object(pc), Variable::Int(1)]
            ),
            Variable::Int(1)
        );
        assert_eq!(size(&mut world, pc), Variable::Int(1));
        assert_eq!(
            command_of(&auto).unwrap().borrow().status,
            Status::Cancelled
        );
        // An object that does not exist answers 0.
        assert_eq!(
            invoke_on(
                &mut world,
                "ClearAllCommands",
                vec![Variable::Object(ObjectId::INVALID), Variable::Int(1)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn entering_a_dialogue_stops_the_walk_and_clears_the_queue() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let walk = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        let after = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        let kept = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        add(&mut world, pc, &walk, 0, 0, -1);
        add(&mut world, pc, &after, 0, 0, -1);
        add(&mut world, pc, &kept, 0, 1, -1);
        world.tick(0.1);
        assert!(world.running_command(pc).is_some(), "the order runs");
        world.enter_dialogue(pc);
        assert_eq!(
            command_of(&walk).unwrap().borrow().status,
            Status::Cancelled,
            "the running order is cancelled"
        );
        assert_eq!(
            command_of(&after).unwrap().borrow().status,
            Status::Cancelled
        );
        assert!(
            command_of(&kept).unwrap().borrow().is_static,
            "a static command stays"
        );
    }

    #[test]
    fn a_running_command_is_not_in_the_waiting_list_and_priority_two_clears_it() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let running = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        let waiting = invoke_on(&mut world, "CommandWait", vec![Variable::Float(5.0)]);
        add(&mut world, pc, &running, 0, 0, -1);
        add(&mut world, pc, &waiting, 0, 0, -1);
        assert_eq!(size(&mut world, pc), Variable::Int(2));
        world.tick(0.1);
        assert_eq!(size(&mut world, pc), Variable::Int(1));
        let current = invoke_on(&mut world, "GetCurrentCommand", vec![Variable::Object(pc)]);
        assert!(Rc::ptr_eq(
            &command_of(&current).unwrap(),
            &command_of(&running).unwrap()
        ));
        let urgent = invoke_on(&mut world, "CommandWait", vec![Variable::Float(1.0)]);
        add(&mut world, pc, &urgent, 0, 0, 2);
        assert_eq!(size(&mut world, pc), Variable::Int(1));
        assert_eq!(
            command_of(&running).unwrap().borrow().status,
            Status::Cancelled
        );
        assert_eq!(
            command_of(&waiting).unwrap().borrow().status,
            Status::Cancelled
        );
    }

    #[test]
    fn facing_round_trips_in_degrees() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        invoke_on(
            &mut world,
            "SetFacing",
            vec![
                Variable::Object(pc),
                Variable::Float(90.0),
                Variable::Int(1),
            ],
        );
        match invoke_on(
            &mut world,
            "GetFacing",
            vec![Variable::Object(pc), Variable::Int(1)],
        ) {
            Variable::Float(v) => assert!((v - 90.0).abs() < 1e-3, "{v}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn set_facing_flag_zero_mirrors_the_angle_and_set_facing_object_can_turn_away() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        invoke_on(
            &mut world,
            "SetFacing",
            vec![
                Variable::Object(pc),
                Variable::Float(30.0),
                Variable::Int(0),
            ],
        );
        match invoke_on(
            &mut world,
            "GetFacing",
            vec![Variable::Object(pc), Variable::Int(1)],
        ) {
            Variable::Float(v) => assert!((v - 150.0).abs() < 1e-2, "{v}"),
            other => panic!("{other:?}"),
        }
        // GetFacing with flag 0 undoes it.
        match invoke_on(
            &mut world,
            "GetFacing",
            vec![Variable::Object(pc), Variable::Int(0)],
        ) {
            Variable::Float(v) => assert!((v - 30.0).abs() < 1e-2, "{v}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_creature_with_no_command_is_not_moving() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        assert_eq!(
            invoke_on(&mut world, "IsMoving", vec![Variable::Object(pc)]),
            Variable::Int(0)
        );
    }

    /// The combat record's target (0x655000 reads creature+0xc60, field +4) is stored when the attack command starts and
    /// stays until the creature leaves combat: the walk into range, the swings and the time between attack commands all
    /// answer it. The port answered only the swing in flight, so the AI scripts' GetAttackTarget(self) in a
    /// COMMAND_COMPLETE or while the attacker was still closing in came back invalid.
    #[test]
    fn attack_target_is_the_last_attack_commands_target_until_combat_ends() {
        use crate::actions::{new_command, Body};
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        world.object_mut(attacker).unwrap().position = [0.0, 0.0, 0.0];
        world.object_mut(target).unwrap().position = [6.0, 0.0, 0.0];
        let ask = |world: &mut World| {
            invoke_on(world, "GetAttackTarget", vec![Variable::Object(attacker)])
        };
        assert_eq!(ask(&mut world), Variable::Object(ObjectId::INVALID));
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        world.rules.creatures.entry(attacker).or_default();
        world.set_combat_state(attacker, 1);
        // One step: the attacker is still 6 m away, walking into range, with no swing out yet
        world.tick(0.1);
        assert!(world
            .rules
            .creatures
            .get(&attacker)
            .is_none_or(|c| c.action.is_none()));
        assert_eq!(ask(&mut world), Variable::Object(target), "walking in");
        for _ in 0..500 {
            if cmd.borrow().status == Status::Done {
                break;
            }
            world.tick(0.1);
        }
        assert_eq!(cmd.borrow().status, Status::Done);
        assert_eq!(
            ask(&mut world),
            Variable::Object(target),
            "between commands"
        );
        // Leaving combat stores -1
        world.set_combat_state(attacker, 0);
        assert_eq!(ask(&mut world), Variable::Object(ObjectId::INVALID));
    }

    #[test]
    fn attack_target_is_null_when_not_attacking() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        assert_eq!(
            invoke_on(&mut world, "GetAttackTarget", vec![Variable::Object(pc)]),
            Variable::Object(ObjectId::INVALID)
        );
    }
}
