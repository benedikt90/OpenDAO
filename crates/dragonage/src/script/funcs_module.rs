//! Module routines from `src/engines/dragonage/script/functions_module.cpp`.

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::host::{DaHost, WorldRoutineFn};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[("GetModule", get_module), ("GetHero", get_hero)];

/// Register every routine in this module with `host`, by name.
pub fn register(host: &mut DaHost<'_>) {
    for &(name, routine) in ROUTINES {
        assert!(
            host.register_world_by_name(name, routine),
            "{name} is not in the DA:O table"
        );
    }
}

fn get_module(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(world.module().unwrap_or(ObjectId::INVALID));
    Ok(())
}

fn get_hero(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Object(world.hero().unwrap_or(ObjectId::INVALID));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn hero_is_invalid_until_the_module_is_entered() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "GetHero", vec![]),
                Variable::Object(ObjectId::INVALID)
            );
        }
        world.enter_module(pc);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetHero", vec![]), Variable::Object(pc));
    }

    #[test]
    fn module_is_invalid_with_no_module_loaded() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetModule", vec![]),
            Variable::Object(ObjectId::INVALID)
        );
    }
}
