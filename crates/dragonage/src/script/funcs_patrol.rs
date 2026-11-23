//! Shipped patrol and wander scripts set a creature's roam center and radius.

use nwscript::{Engine, Error, FunctionContext, Variable};

use super::funcs_combat::creature_param;
use super::funcs_query::Location as QueryLocation;
use super::host::{DaHost, WorldRoutineFn};
use crate::actions::location_of;
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("SetRoamLocation", set_roam_location),
    ("SetRoamRadius", set_roam_radius),
    ("GetRoamLocation", get_roam_location),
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

/// `SetRoamLocation(creature, location)`.
fn set_roam_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let (Some(id), Some(location)) = (creature_param(world, ctx, 0), location_of(&ctx.params[1]))
    {
        world.ai.roam_mut(id).location = Some(location.position);
    }
    Ok(())
}

/// `SetRoamRadius(creature, radius)`.
fn set_roam_radius(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(id) = creature_param(world, ctx, 0) {
        world.ai.roam_mut(id).radius = ctx.params[1].as_float()?;
    }
    Ok(())
}

/// The native getter (0x6668d0) creates a location even for a non-creature. A creature
/// supplies the area it currently occupies and its roam coordinates. Facing stays unset.
fn get_roam_location(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let creature = creature_param(world, ctx, 0);
    let position = creature
        .and_then(|id| world.ai.roam(id).location)
        .unwrap_or_default();
    let area = creature.and_then(|id| world.object(id)?.area.or_else(|| world.current_area()));
    ctx.ret = Variable::EngineType(Some(Engine::new(QueryLocation {
        area: area.unwrap_or(nwscript::ObjectId::INVALID),
        position,
        orientation: [0.0; 3],
    })));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{location_value, Location};
    use crate::script::host::testing::invoke;
    use crate::world::{object_type, Object};

    fn place(world: &mut World, id: nwscript::ObjectId, at: [f32; 3]) {
        world.object_mut(id).expect("object").position = at;
    }

    #[test]
    fn roam_location_reads_the_creatures_current_area_and_has_zero_orientation() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let area = world.insert(Object::new(object_type::AREA, "camp"));
        let next = world.insert(Object::new(object_type::AREA, "forest"));
        world.object_mut(pc).unwrap().area = Some(area);
        place(&mut world, pc, [27.0, 2.0, 1.0]);
        let mut h = DaHost::dao(&mut world);
        let read = |h: &mut DaHost<'_>, id| {
            let result = invoke(h, "GetRoamLocation", vec![Variable::Object(id)]);
            crate::script::funcs_query::location_of(&result)
                .unwrap()
                .clone()
        };
        assert_eq!(read(&mut h, pc).position, [0.0; 3]);
        let home = Location {
            area: next,
            position: [3.0, 4.0, 12.0],
            facing: 72.0,
        };
        for id in [area, pc] {
            invoke(
                &mut h,
                "SetRoamLocation",
                vec![Variable::Object(id), location_value(home)],
            );
            invoke(
                &mut h,
                "SetRoamRadius",
                vec![Variable::Object(id), Variable::Float(-5.0)],
            );
        }
        let got = read(&mut h, pc);
        assert_eq!(
            got,
            QueryLocation {
                area,
                position: home.position,
                orientation: [0.0; 3]
            }
        );
        for id in [area, nwscript::ObjectId::INVALID] {
            let default = read(&mut h, id);
            assert_eq!(default.area, nwscript::ObjectId::INVALID);
            assert_eq!(default.position, [0.0; 3]);
            assert_eq!(default.orientation, [0.0; 3]);
        }
        assert_eq!(world.ai.roam(area).radius, 0.0);
        assert_eq!(world.ai.roam(pc).radius, -5.0);
        world.object_mut(pc).unwrap().area = Some(next);
        assert_eq!(read(&mut DaHost::dao(&mut world), pc).area, next);
    }

    #[test]
    fn leaving_the_roam_radius_sends_roam_dist_exceeded_once() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        place(&mut world, pc, [0.0, 0.0, 0.0]);
        let home = Location {
            area: nwscript::ObjectId::INVALID,
            position: [0.0, 0.0, 0.0],
            facing: 0.0,
        };
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SetRoamLocation",
                vec![Variable::Object(pc), location_value(home)],
            );
            invoke(
                &mut h,
                "SetRoamRadius",
                vec![Variable::Object(pc), Variable::Float(5.0)],
            );
        }
        world.tick_roam_for_test();
        assert_eq!(world.ai.roam_exceeded_count(pc), 0);
        place(&mut world, pc, [9.0, 0.0, 0.0]);
        world.tick_roam_for_test();
        world.tick_roam_for_test();
        assert_eq!(world.ai.roam_exceeded_count(pc), 1);
        place(&mut world, pc, [1.0, 0.0, 0.0]);
        world.tick_roam_for_test();
        place(&mut world, pc, [9.0, 0.0, 0.0]);
        world.tick_roam_for_test();
        assert_eq!(world.ai.roam_exceeded_count(pc), 2);
    }

    /// Real data: in Lothering the ambient scripts walk and animate creatures by themselves, with no VM error, and
    /// only near the party. The engine's periodic AMBIENT_CONTINUE (1026, `DAOrigins.exe` 0x6be4b0) needs a member of
    /// the party roster (the list at the party object +0x238, pass 372) within 50 m of the creature (`0x630120`,
    /// 2500 = 50 squared): the bit-0 creatures near the start walk and animate, the ones farther away stay idle until
    /// the party comes near. (Until pass 372 this test asked for 5 creatures to move from the start. That passed only
    /// with `kick_ambient`, which sent 1026 to every bit-0 creature at load; the exe has no such send.)
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lothering_creatures_walk_and_animate_on_real_data() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::area::load_area;
        use crate::campaigns::Campaigns;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found.campaign("Single Player").expect("campaign");
        let node = campaign.area_node("lot100ar_lothering").expect("Lothering");
        let area = load_area(&rm, &node.area, &node.environment).expect("area");
        let mut world = World::new(rm);
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter area");
        // The party comes in at the area's start waypoint, else its first (`play/transition.rs` `place_hero`), not
        // at the origin.
        let start = area
            .waypoints
            .iter()
            .find(|w| w.tag == area.start_point)
            .or(area.waypoints.first())
            .expect("a waypoint")
            .position;
        world.object_mut(pc).expect("the PC").position = start;
        let creatures: Vec<_> = world
            .objects_in_order()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .collect();
        // The creatures the periodic send reaches: bit 0 of AMBIENT_SYSTEM_STATE set, bit 0x40 clear.
        let ambient: Vec<_> = creatures
            .iter()
            .copied()
            .filter(|&c| {
                matches!(
                    world.object(c).and_then(|o| o.vars.get("AMBIENT_SYSTEM_STATE")),
                    Some(nwscript::Variable::Int(v)) if v & 1 != 0 && v & 0x40 == 0
                )
            })
            .collect();
        let dist = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).hypot(a[1] - b[1]);
        let pos = |world: &World, c| world.object(c).expect("creature").position;
        let (near, far): (Vec<_>, Vec<_>) = ambient
            .iter()
            .copied()
            .partition(|&c| dist(pos(&world, c), start) < 50.0);
        eprintln!(
            "creatures {}, bit-0 {}, within 50 m of the start {}, farther {}",
            creatures.len(),
            ambient.len(),
            near.len(),
            far.len()
        );
        assert!(!near.is_empty() && far.len() >= 5, "need both groups");
        let before: Vec<[f32; 3]> = creatures.iter().map(|&c| pos(&world, c)).collect();
        // Runs `ticks` frames of 0.05 s; returns the most creatures animating at once.
        let run = |world: &mut World, ticks: usize| {
            let mut most = 0;
            for _ in 0..ticks {
                world.tick(0.05);
                most = most.max(
                    creatures
                        .iter()
                        .filter(|&&c| world.playing_animation(c).is_some())
                        .count(),
                );
            }
            most
        };
        let mut animating = run(&mut world, 1200);
        let moved_since = |world: &World, from: &[[f32; 3]]| -> Vec<nwscript::ObjectId> {
            creatures
                .iter()
                .zip(from)
                .filter(|(&c, s)| dist(pos(world, c), **s) > 1.0)
                .map(|(&c, _)| c)
                .collect()
        };
        let moved = moved_since(&world, &before);
        let near_moved = near.iter().filter(|c| moved.contains(c)).count();
        let far_moved = far.iter().filter(|c| moved.contains(c)).count();
        eprintln!(
            "phase 1 (party at the start): moved {} (near {near_moved}/{}, far {far_moved}/{}), most animating at once {animating}",
            moved.len(),
            near.len(),
            far.len()
        );
        assert!(near_moved >= 2, "only {near_moved} near creatures moved");
        assert!(
            far_moved == 0,
            "{far_moved} far creatures moved with the party away"
        );
        // Phase 2: the party goes to the spot with the most idle bit-0 creatures within 45 m; they wake.
        let spot = far
            .iter()
            .map(|&c| pos(&world, c))
            .max_by_key(|&p| {
                far.iter()
                    .filter(|&&c| dist(pos(&world, c), p) < 45.0)
                    .count()
            })
            .expect("a far creature");
        let woken: Vec<_> = far
            .iter()
            .copied()
            .filter(|&c| dist(pos(&world, c), spot) < 45.0)
            .collect();
        let mid: Vec<[f32; 3]> = creatures.iter().map(|&c| pos(&world, c)).collect();
        world.object_mut(pc).expect("the PC").position = spot;
        animating = animating.max(run(&mut world, 1200));
        let moved2 = moved_since(&world, &mid);
        let woken_moved = woken.iter().filter(|c| moved2.contains(c)).count();
        eprintln!(
            "phase 2 (party at the far spot): {} idle bit-0 creatures within 45 m, {woken_moved} moved, most animating at once {animating}; errors {:?}",
            woken.len(),
            world.stats().errors
        );
        assert!(
            woken_moved >= 2.min(woken.len()),
            "only {woken_moved} of {} woke near the party",
            woken.len()
        );
        assert!(animating >= 3, "only {animating} creatures animated");
        assert!(
            world.stats().errors.is_empty(),
            "{:?}",
            world.stats().errors
        );
    }
}
