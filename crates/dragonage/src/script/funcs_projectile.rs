//! `FireProjectile`, `FireHomingProjectile` and `SetProjectileImpactEvent`: see [`crate::projectile`].

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::event_cell;
use crate::world::World;

pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("FireProjectile", fire_projectile),
    ("FireHomingProjectile", fire_homing_projectile),
    ("SetProjectileImpactEvent", set_projectile_impact_event),
];

pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

fn vector(ctx: &FunctionContext<'_>, n: usize) -> [f32; 3] {
    match ctx.params.get(n) {
        Some(Variable::Vector(v)) => *v,
        _ => [0.0; 3],
    }
}

/// The launcher: the object in parameter `n`, else OBJECT_SELF.
fn launcher(world: &World, ctx: &FunctionContext<'_>, n: usize) -> ObjectId {
    object_param(world, ctx, n).unwrap_or(if world.contains(ctx.caller) {
        ctx.caller
    } else {
        ObjectId::INVALID
    })
}

/// `FireProjectile(row, start, end, int, int, launcher)` (0x661c70): the projectile object; the two ints are not read.
fn fire_projectile(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let row = ctx.params[0].as_int()?;
    let from = vector(ctx, 1);
    let to = vector(ctx, 2);
    let owner = launcher(world, ctx, 5);
    ctx.ret = Variable::Object(world.fire_projectile(row, from, to, ObjectId::INVALID, owner));
    Ok(())
}

/// `FireHomingProjectile(row, start, target, int, launcher)` (0x661c70, id 370).
fn fire_homing_projectile(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let row = ctx.params[0].as_int()?;
    let from = vector(ctx, 1);
    let target = object_param(world, ctx, 2).unwrap_or(ObjectId::INVALID);
    let owner = launcher(world, ctx, 4);
    let to = world.object(target).map_or(from, |o| o.position);
    ctx.ret = Variable::Object(world.fire_projectile(row, from, to, target, owner));
    Ok(())
}

/// `SetProjectileImpactEvent(projectile, event)` (0x661e50).
fn set_projectile_impact_event(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let projectile = ctx.params[0].as_object()?;
    if let Some(event) = event_cell(&ctx.params[1]).map(|cell| cell.borrow().clone()) {
        let script = world.script_stack.last().cloned().unwrap_or_default();
        world.set_projectile_impact_event(projectile, event, script);
    }
    Ok(())
}
