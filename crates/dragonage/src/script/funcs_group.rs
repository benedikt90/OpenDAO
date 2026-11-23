//! Group, team and death routines: GetGroupId, GetTeam and IsDead.
//!
//! The group (faction) id is `GroupId` in the creature's blueprint (UTC), which the instance in
//! the area does not carry. It is read on the first call and kept in the script state. The team
//! is `TeamId` in the area's creature instance, kept on the object. Nothing in the install's
//! instance or blueprint data marks a creature dead, so IsDead reads the set that scripts fill.
//!
//! The C++ left these routines unimplemented, so the semantics are inferred from the real
//! scripts and the REA read of `GetTeam` (team -1 gives an empty array). Unverified.

use aurora::filetype;
use aurora::gff3::Gff3;
use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::{object_array, object_param};
use super::host::{DaHost, WorldRoutineFn};
use crate::world::{object_type, World};

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetGroupId", get_group_id),
    ("GetTeam", get_team),
    ("IsDead", is_dead),
    ("SetGroupId", set_group_id),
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

/// The group id of a creature's blueprint, or 0 if the blueprint cannot be read.
fn blueprint_group(world: &World, resref: &str) -> i32 {
    let Some(ty) = filetype::from_extension("utc") else {
        return 0;
    };
    world
        .resources
        .get(resref, ty)
        .ok()
        .and_then(|data| Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")).ok())
        .and_then(|gff| gff.top().get_sint("GroupId").ok().flatten())
        .unwrap_or(0) as i32
}

/// The group of `id` as its blueprint gives it, without the cache: -1 for an object that is not a creature, 0 for a
/// creature with no blueprint (the fake PC). A save holds this for a creature no script has asked about (see
/// `save_snapshot`), since the engine keeps a group for every creature.
pub(crate) fn blueprint_group_of(world: &World, id: ObjectId) -> i32 {
    let Some(object) = world.object(id) else {
        return -1;
    };
    if object.object_type & object_type::CREATURE == 0 {
        return -1;
    }
    if object.resref.is_empty() {
        0
    } else {
        blueprint_group(world, &object.resref)
    }
}

/// The group of `id` without touching the cache: the cached one (SetGroupId, an earlier read) or else the blueprint's.
/// The engine keeps a group for every creature (+0x3c0, read by `IsObjectHostile`, 0x64b900), so a read never depends
/// on whether the port has cached it yet.
pub(crate) fn group_peek(world: &World, id: ObjectId) -> i32 {
    world
        .script
        .state
        .cached_group(id)
        .unwrap_or_else(|| blueprint_group_of(world, id))
}

/// The group of `id`: -1 for an object that is not a creature, 0 for a creature with no
/// blueprint (the fake PC). The blueprint is read once and then cached; the cache only memoizes [`group_peek`]'s answer.
pub(crate) fn group_of(world: &mut World, id: ObjectId) -> i32 {
    let group = group_peek(world, id);
    if world.script.state.cached_group(id).is_none()
        && world
            .object(id)
            .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
    {
        world.script.state.cache_group(id, group);
    }
    group
}

/// The creature's group id (`GetGroupId`). -1 for an invalid object or one that is not a creature.
fn get_group_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let group = match object_param(world, ctx, 0) {
        Some(id) => group_of(world, id),
        None => -1,
    };
    ctx.ret = Variable::Int(group);
    Ok(())
}

/// The objects on team `TeamId` (`GetTeam(team, type)`), in creation order. The type is an object
/// type mask, and it defaults to creatures. Team -1 is no team, so it gives no objects.
fn get_team(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let team = ctx.params[0].as_int()?;
    let mask = ctx.params[1].as_int()? as u32;
    let ids = if team == -1 {
        Vec::new()
    } else {
        world
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.team == Some(team) && o.object_type & mask != 0)
            })
            .collect()
    };
    ctx.ret = object_array(ids);
    Ok(())
}

/// Sets the group id of a creature, which `GetGroupId` then reports instead of the blueprint's.
fn set_group_id(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let group = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        let old = group_of(world, id);
        if std::env::var_os("DAO_PERCEPTION_LOG").is_some() {
            let resref = world
                .object(id)
                .map(|o| o.resref.clone())
                .unwrap_or_default();
            eprintln!("[perception] SetGroupId {id:?} {resref} {old} -> {group}");
        }
        world.script.state.cache_group(id, group);
        // The exe (vtable +0x170 = 0x6b8450 -> 0x6b8250) does not clear the creature's perceived set. It queues a
        // PERCEPTION_APPEAR (integer 2 = 1) for each pair whose hostility the new group changes, on both sides
        // (the Proving's opponents: group 3, then group 1 at the bout), see `World::group_changed`. The port cleared
        // the set here before (pass 160 replaced that).
        world.group_changed(id, old, group);
    }
    Ok(())
}

/// Whether the object is dead. An invalid object is not dead. Handler 0x65a3a0 answers `health <= 0` (0x695300
/// calls the same virtual GetHealth reads), so a creature a script left with no current health is dead too, not only
/// one the combat code marked.
fn is_dead(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let dead = object_param(world, ctx, 0).is_some_and(|id| object_is_dead(world, id));
    ctx.ret = Variable::Int(dead as i32);
    Ok(())
}

/// The test of [`is_dead`] on an object that is known to exist.
pub(crate) fn object_is_dead(world: &World, id: ObjectId) -> bool {
    world.script.state.is_dead(id)
        || world
            .rules
            .creatures
            .get(&id)
            .and_then(|c| c.current.get(&crate::rules::tables::HEALTH))
            .is_some_and(|health| *health <= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn team_members_are_the_objects_with_that_team_in_creation_order() {
        let mut world = crate::world::test_world();
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.object_mut(a).unwrap().team = Some(4);
        world.object_mut(b).unwrap().team = Some(4);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            members(invoke(&mut h, "GetTeam", vec![Variable::Int(4)])),
            vec![a, b]
        );
        assert_eq!(
            members(invoke(&mut h, "GetTeam", vec![Variable::Int(5)])),
            Vec::<ObjectId>::new()
        );
    }

    #[test]
    fn team_minus_one_is_no_team() {
        let mut world = crate::world::test_world();
        let a = world.create_fake_pc();
        world.object_mut(a).unwrap().team = Some(-1);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            members(invoke(&mut h, "GetTeam", vec![Variable::Int(-1)])),
            Vec::<ObjectId>::new()
        );
    }

    #[test]
    fn team_type_mask_filters_objects() {
        let mut world = crate::world::test_world();
        let a = world.create_fake_pc();
        world.object_mut(a).unwrap().team = Some(2);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            members(invoke(
                &mut h,
                "GetTeam",
                vec![
                    Variable::Int(2),
                    Variable::Int(object_type::PLACEABLE as i32)
                ]
            )),
            Vec::<ObjectId>::new()
        );
    }

    #[test]
    fn group_of_a_creature_without_a_blueprint_is_zero_and_of_others_is_minus_one() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetGroupId", vec![Variable::Object(pc)]),
            Variable::Int(0)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetGroupId",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Int(-1)
        );
    }

    #[test]
    fn set_group_id_overrides_the_blueprint_group() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetGroupId",
            vec![Variable::Object(pc), Variable::Int(7)],
        );
        assert_eq!(
            invoke(&mut h, "GetGroupId", vec![Variable::Object(pc)]),
            Variable::Int(7)
        );
    }

    #[test]
    fn a_group_change_keeps_the_set_and_queues_a_hostility_appear() {
        // SetGroupId does not clear what the creature perceives (0x6b8450 -> 0x6b8250). A pair whose hostility the new
        // group changes gets a PERCEPTION_APPEAR with integer 2 = 1 at the next update (the Proving's opponents, group 3
        // then 1); a pair that is unchanged gets nothing.
        let mut world = crate::world::test_world();
        let fighter = world.create_fake_pc();
        let player = world.create_fake_pc();
        world.object_mut(player).unwrap().position = [3.0, 0.0, 0.0];
        world.script.state.cache_group(fighter, 3);
        world.script.state.cache_group(player, 0);
        world.script.factions.insert((0, 1), 1);
        world.ai.remember_perceived(fighter, player);
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetGroupId",
                vec![Variable::Object(fighter), Variable::Int(1)],
            );
        }
        assert!(world.ai.perceives(fighter, player));
        for _ in 0..50 {
            world.tick(0.05);
        }
        let appears = world
            .dispatched
            .iter()
            .filter(|(id, ty)| *id == fighter && *ty == crate::events::EventType::PERCEPTION_APPEAR)
            .count();
        assert_eq!(appears, 1);
    }

    #[test]
    fn only_objects_marked_dead_are_dead() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.script.state.mark_dead(pc, true);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "IsDead", vec![Variable::Object(pc)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(&mut h, "IsDead", vec![Variable::Object(ObjectId::INVALID)]),
            Variable::Int(0)
        );
    }

    /// The objects in an array result.
    fn members(value: Variable) -> Vec<ObjectId> {
        let Variable::Array(array) = value else {
            panic!("expected an array");
        };
        let elems = array.borrow();
        elems
            .iter()
            .map(|v| v.as_object().expect("object element"))
            .collect()
    }
}
