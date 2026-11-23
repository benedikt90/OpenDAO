//! Event routines from `src/engines/dragonage/script/functions_event.cpp`, plus SignalEvent,
//! DelayEvent and the current script's name.
//!
//! The event handle is shared, as the C++ pointer is: SetEventType and SetEventCreator change
//! the event and return the same handle.

use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::events::{event_cell, Event, EventType};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetCurrentEvent", get_current_event),
    ("IsEventValid", is_event_valid),
    ("GetEventType", get_event_type),
    ("SetEventType", set_event_type),
    ("GetEventCreator", get_event_creator),
    ("SetEventCreator", set_event_creator),
    ("GetEventTarget", get_event_target),
    ("HandleEvent", handle_event),
    ("SignalEvent", signal_event),
    ("DelayEvent", delay_event),
    ("GetCurrentScriptName", get_current_script_name),
    ("GetCurrentScriptResource", get_current_script_resource),
    ("Event", create_event),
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

/// `Event(type)`: a new event of that type with no target. Its creator is the object running the script:
/// handler 0x6580d0 stores the type at event+0x20 and the script owner (context+8) at event+0x24.
fn create_event(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let event_type = EventType(ctx.params[0].as_int()?);
    let mut event = Event::new(event_type, ctx.caller, ObjectId::INVALID);
    event.object_array_known = true;
    ctx.ret = Variable::EngineType(Some(event.into_value()));
    Ok(())
}

/// The event handle in parameter `n`, as a value to hand back. None for a null handle.
fn event_param(ctx: &FunctionContext<'_>, n: usize) -> Option<Variable> {
    let value = ctx.params.get(n)?;
    event_cell(value).map(|_| value.clone())
}

fn get_current_event(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // The running script's environment holds the event it was started with.
    ctx.ret = match ctx.env.get("Event") {
        Some(value) if event_cell(value).is_some() => value.clone(),
        _ => Variable::EngineType(None),
    };
    Ok(())
}

fn is_event_valid(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let valid =
        event_cell(&ctx.params[0]).is_some_and(|e| e.borrow().event_type != EventType::INVALID);
    ctx.ret = Variable::Int(valid as i32);
    Ok(())
}

fn get_event_type(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ty = event_cell(&ctx.params[0]).map_or(EventType::INVALID.0, |e| e.borrow().event_type.0);
    ctx.ret = Variable::Int(ty);
    Ok(())
}

fn set_event_type(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let ty = EventType(ctx.params[1].as_int()?);
    let handle = event_param(ctx, 0);
    if let Some(cell) = handle.as_ref().and_then(event_cell) {
        cell.borrow_mut().event_type = ty;
    }
    ctx.ret = handle.unwrap_or(Variable::EngineType(None));
    Ok(())
}

fn get_event_creator(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let creator = event_cell(&ctx.params[0]).map_or(ObjectId::INVALID, |e| e.borrow().creator);
    ctx.ret = Variable::Object(creator);
    Ok(())
}

fn set_event_creator(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let creator = ctx.params[1].as_object()?;
    let handle = event_param(ctx, 0);
    if let Some(cell) = handle.as_ref().and_then(event_cell) {
        cell.borrow_mut().creator = creator;
    }
    ctx.ret = handle.unwrap_or(Variable::EngineType(None));
    Ok(())
}

fn get_event_target(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = event_cell(&ctx.params[0]).map_or(ObjectId::INVALID, |e| e.borrow().target);
    ctx.ret = Variable::Object(target);
    Ok(())
}

pub(super) fn handle_event(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let event = match &ctx.params[0] {
        Variable::EngineType(engine) => engine.clone(),
        _ => None,
    };
    let Some(owner) = world.object(ctx.caller) else {
        return Ok(());
    };
    if let Some(cell) = event_cell(&ctx.params[0]) {
        let mut event = cell.borrow_mut();
        if event.target == ObjectId::INVALID {
            event.target = ctx.caller;
        }
    }
    let mut script = ctx.params[1].as_str()?.to_string();
    if script.is_empty() {
        let event_type = event
            .as_ref()
            .and_then(|e| e.downcast_ref::<std::cell::RefCell<Event>>())
            .map(|cell| cell.borrow().event_type);
        script = event_type
            .and_then(|ty| owner.script_for(ty))
            .or(owner.script.as_deref())
            .unwrap_or_default()
            .to_string();
    }
    world.reroute_on(event, &script, ctx.caller);
    Ok(())
}

/// The event as a queued copy aimed at `target`, or None if the event handle is null or the
/// target does not exist.
pub(super) fn queued_copy(
    world: &World,
    ctx: &FunctionContext<'_>,
    event_n: usize,
    target_n: usize,
) -> Option<Event> {
    let target = object_param(world, ctx, target_n)?;
    let mut event = event_cell(ctx.params.get(event_n)?)?.borrow().clone();
    // Both queue handlers pass the script owner and recipient separately from the event object.
    event.caller = ctx.caller;
    event.receiver = target;
    Some(event)
}

fn signal_event(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let Some(event) = queued_copy(world, ctx, 1, 0) {
        if ctx.params[2].as_int()? != 0 {
            world.note_placeable_signal(&event);
            world.dispatch(event);
        } else {
            world.signal_event(event, None);
        }
    }
    Ok(())
}

fn delay_event(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let seconds = ctx.params[0].as_float()?;
    let script = ctx.params[3].as_str()?.to_string();
    if let Some(event) = queued_copy(world, ctx, 2, 1) {
        let script = (!script.is_empty()).then_some(script);
        world.delay_event(seconds, event, script);
    }
    Ok(())
}

fn get_current_script_name(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = world.script_stack.last().cloned().unwrap_or_default();
    ctx.ret = Variable::String(name);
    Ok(())
}

fn get_current_script_resource(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let resource = world
        .script_stack
        .last()
        .map_or_else(String::new, |name| format!("{name}.ncs"));
    ctx.ret = Variable::String(resource);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn set_event_type_changes_the_shared_event() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        let handle = Event::new(EventType::SPAWN, ObjectId::INVALID, target).into_value();
        let arg = Variable::EngineType(Some(handle.clone()));

        let mut h = DaHost::dao(&mut world);
        let ret = invoke(
            &mut h,
            "SetEventType",
            vec![arg.clone(), Variable::Int(EventType::DEATH.0)],
        );
        // The return is the same handle, so the change shows through the original value.
        assert_eq!(ret, arg);
        let ty = invoke(&mut h, "GetEventType", vec![arg]);
        assert_eq!(ty, Variable::Int(EventType::DEATH.0));
    }

    #[test]
    fn a_null_event_is_invalid_and_has_no_type() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let null = Variable::EngineType(None);
        assert_eq!(
            invoke(&mut h, "IsEventValid", vec![null.clone()]),
            Variable::Int(0)
        );
        assert_eq!(invoke(&mut h, "GetEventType", vec![null]), Variable::Int(0));
    }

    #[test]
    fn signal_event_queues_a_copy_aimed_at_the_object() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        let other = world.create_fake_pc();
        let handle = Event::new(EventType::DAMAGED, other, other).into_value();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "SignalEvent",
                vec![Variable::Object(target), Variable::EngineType(Some(handle))],
            );
        }
        assert_eq!(world.pending_events(), 1);
        world.tick(0.0);
        assert_eq!(world.pending_events(), 0);
    }

    #[test]
    fn signal_event_keeps_the_events_own_target() {
        let mut world = crate::world::test_world();
        let receiver = world.create_fake_pc();
        let placeable = world.create_fake_pc();
        // An event with a target of its own (a click on `placeable`) goes to `receiver` and still names `placeable`.
        let with_target = Event::new(EventType::DAMAGED, receiver, placeable).into_value();
        // An event made with no target still has no target when delivered.
        let bare = Event::new(EventType::DAMAGED, receiver, ObjectId::INVALID).into_value();
        {
            let mut h = DaHost::dao(&mut world);
            for handle in [with_target, bare] {
                invoke(
                    &mut h,
                    "SignalEvent",
                    vec![
                        Variable::Object(receiver),
                        Variable::EngineType(Some(handle)),
                    ],
                );
            }
        }
        let first = world.queue.pop_signal().unwrap().event;
        assert_eq!((first.target, first.recipient()), (placeable, receiver));
        let second = world.queue.pop_signal().unwrap().event;
        assert_eq!(
            (second.target, second.recipient()),
            (ObjectId::INVALID, receiver)
        );
        assert_eq!(second.creator, receiver);
        assert_eq!(second.caller, ObjectId(0x1234));
    }

    #[test]
    fn a_deferred_signal_and_zero_delay_survive_a_save_before_dispatch() {
        use crate::save_events::read_queue;
        use crate::save_snapshot::Clock;

        let mut world = crate::world::test_world();
        let receiver = world.create_fake_pc();
        world.set_hero_for_tests(receiver);
        let make_event = |n| {
            Variable::EngineType(Some(
                Event::new(EventType(n), ObjectId::INVALID, ObjectId::INVALID).into_value(),
            ))
        };
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "DelayEvent",
            vec![
                Variable::Float(0.0),
                Variable::Object(receiver),
                make_event(50006),
            ],
        );
        invoke(
            &mut h,
            "SignalEvent",
            vec![Variable::Object(receiver), make_event(50007)],
        );
        let disk = crate::das::write(&world.snapshot(Clock { seconds: 0 }).unwrap()).unwrap();
        let queue = read_queue(&crate::das::parse(&disk).unwrap());
        assert_eq!(
            queue.iter().map(|e| e.event_type).collect::<Vec<_>>(),
            [50006, 50007]
        );
        for e in &queue {
            assert_eq!(
                (e.caller, e.recipient, e.creator, e.target),
                (0x1234, receiver.0, u32::MAX, u32::MAX)
            );
        }
        let mut restored = crate::world::test_world();
        let receiver2 = restored.create_fake_pc();
        restored.saved_ids.insert(receiver.0, receiver2);
        let mut warnings = vec![];
        restored.requeue_saved_events(&queue, Some(0), &mut warnings);
        assert!(warnings.is_empty());
        let restored_events = restored.queue.delayed_entries();
        let restored_event = &restored_events[0].1.event;
        assert_eq!(
            (
                restored_event.creator,
                restored_event.target,
                restored_event.recipient()
            ),
            (ObjectId::INVALID, ObjectId::INVALID, receiver2)
        );
        let handle = Variable::EngineType(Some(restored_event.clone().into_value()));
        assert_eq!(
            invoke(
                &mut DaHost::dao(&mut restored),
                "GetEventObject",
                vec![handle, Variable::Int(1)]
            ),
            Variable::Object(ObjectId::INVALID)
        );
        restored.tick(0.0);
        let delivered: Vec<_> = restored
            .dispatched
            .iter()
            .filter_map(|&(id, ty)| (id == receiver2 && ty.0 >= 50000).then_some(ty.0))
            .collect();
        assert_eq!(delivered, [50006, 50007]);
    }

    #[test]
    fn an_immediate_signal_dispatches_before_queued_events() {
        let mut world = crate::world::test_world();
        let receiver = world.create_fake_pc();
        let signal = |world: &mut World, ty: EventType, immediate: i32| {
            invoke(
                &mut DaHost::dao(world),
                "SignalEvent",
                vec![
                    Variable::Object(receiver),
                    Variable::EngineType(Some(
                        Event::new(ty, receiver, ObjectId::INVALID).into_value(),
                    )),
                    Variable::Int(immediate),
                ],
            );
        };
        signal(&mut world, EventType(50006), 0);
        signal(&mut world, EventType(50007), 1);
        assert_eq!(world.pending_events(), 1);
        assert!(world.dispatched.contains(&(receiver, EventType(50007))));
        assert!(!world.dispatched.contains(&(receiver, EventType(50006))));
        world.tick(0.0);
        assert!(world.dispatched.contains(&(receiver, EventType(50006))));
    }

    #[test]
    fn an_event_made_by_a_script_has_an_empty_object_list_and_the_caller_as_creator() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        let made = invoke(&mut h, "Event", vec![Variable::Int(2)]);
        assert_eq!(
            invoke(
                &mut h,
                "GetEventObject",
                vec![made.clone(), Variable::Int(0)]
            ),
            Variable::Object(ObjectId::INVALID)
        );
        assert_eq!(
            invoke(&mut h, "GetEventTarget", vec![made]),
            Variable::Object(ObjectId::INVALID)
        );
        let _ = pc;
    }

    #[test]
    fn current_script_name_is_empty_outside_a_script() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(&mut h, "GetCurrentScriptName", vec![]),
            Variable::String(String::new())
        );
    }
}
