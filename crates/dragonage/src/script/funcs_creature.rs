//! Creature routines from `src/engines/dragonage/script/functions_creature.cpp`.

use nwscript::{Error, FunctionContext, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[("IsHero", is_hero)];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

/// True if the object is the hero. An invalid object is never the hero, even with no hero set;
/// C++ would compare two nulls and answer true there.
fn is_hero(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let hero = match (object_param(world, ctx, 0), world.hero()) {
        (Some(object), Some(hero)) => object == hero,
        _ => false,
    };
    ctx.ret = Variable::Int(hero as i32);
    Ok(())
}

#[cfg(test)]
mod tests {
    use nwscript::ObjectId;

    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn only_the_hero_is_the_hero() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        world.enter_module(pc);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "IsHero", vec![Variable::Object(pc)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsHero", vec![Variable::Object(other)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(&mut h, "IsHero", vec![Variable::Object(ObjectId::INVALID)]),
            Variable::Int(0)
        );
    }
}
