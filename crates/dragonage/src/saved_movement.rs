//! Resume supported native action-queue records from a save.
//! The command's vector is its original request. Subaction 14 carries the resolved
//! destination (slot 1) and the position at the last step (slot 2).

use aurora::gff4_write::{Record, Value};
use nwscript::ObjectId;

use crate::abilities::AbilityUse;
use crate::actions::{new_command, Body, CommandType, Goal, Handle, Status};
use crate::save_session::int_of;
use crate::world::World;

pub(crate) const QUEUE: u32 = 16740;
const COMMAND: u32 = 16720;
const WAITING: u32 = 16721;
const COMMAND_TYPE: u32 = 16722;
const STATIC: u32 = 16724;
const COMMAND_DATA: u32 = 16725;
const PLAYER_ISSUED: u32 = 16726;
const SUBACTIONS: u32 = 16730;
const SUBACTION_TYPE: u32 = 16731;
const SUBACTION_STARTED: u32 = 16732;
const SUBACTION_ELAPSED_MS: u32 = 16734;
const SUBACTION_DURATION_MS: u32 = 16736;
const SUBACTION_DATA: u32 = 16738;
const INTS: u32 = 16641;
const FLOATS: u32 = 16642;
const BOOLS: u32 = 16643;
const OBJECTS: u32 = 16644;
const VECTORS: u32 = 16646;
const WALK: i64 = 14;
const PLAY_ANIMATION: i64 = 37;

fn record(v: &Value) -> Option<&Record> {
    match v {
        Value::Struct(r) | Value::Generic(r) => Some(r),
        _ => None,
    }
}

fn record_mut(v: &mut Value) -> Option<&mut Record> {
    match v {
        Value::Struct(r) | Value::Generic(r) => Some(r),
        _ => None,
    }
}

fn resumed_command(character: &Record) -> Option<Handle> {
    let queue = record(character.get(QUEUE)?)?;
    let cmd = record(queue.get(COMMAND)?)?;
    if int_of(cmd.get(COMMAND_TYPE)?)? != CommandType::MoveToLocation as i64 {
        return None;
    }
    let Value::List(_, subs) = queue.get(SUBACTIONS)? else {
        return None;
    };
    let sub = record(subs.first()?)?;
    if int_of(sub.get(SUBACTION_TYPE)?)? != WALK {
        return None;
    }
    let data = record(sub.get(SUBACTION_DATA)?)?;
    let Value::List(_, state_flags) = data.get(BOOLS)? else {
        return None;
    };
    // 0x7a9130 sets flag 4 after a non-successful path request and retries that request.
    // An ordinary walk would move a follower that is still waiting (the Slot 16 bear).
    if int_of(state_flags.get(4)?)? != 0 {
        return None;
    }
    let Value::List(_, points) = data.get(VECTORS)? else {
        return None;
    };
    // 0x7a6ca0 writes the resolved point back to vector 1; 0x7a9130 reads that point.
    let [Value::Vector3f(_), Value::Vector3f(goal), Value::Vector3f(_), ..] = points.as_slice()
    else {
        return None;
    };
    if !goal.iter().all(|v| v.is_finite()) {
        return None;
    }
    let params = record(cmd.get(COMMAND_DATA)?)?;
    let Value::List(_, flags) = params.get(BOOLS)? else {
        return None;
    };
    // The command builder at 0x66f080 writes the run flag at boolean index 1.
    let fast = int_of(flags.get(1)?)? != 0;
    let handle = new_command(
        CommandType::MoveToLocation,
        Body::Walk {
            goals: vec![Goal::Point(*goal)],
            fast,
            straight: false,
        },
    );
    {
        let mut movement = handle.borrow_mut();
        movement.status = Status::Running;
        movement.is_static = cmd.get(STATIC).and_then(int_of).unwrap_or(0) != 0;
        movement.player_issued = cmd.get(PLAYER_ISSUED).and_then(int_of).unwrap_or(0) != 0;
        if let Some(Value::List(_, vectors)) = params.get(VECTORS) {
            if let Some(Value::Vector3f(direction)) = vectors.get(1) {
                movement.set_arrival_direction(*direction);
            }
        }
    }
    Some(handle)
}

fn waiting_ability(world: &World, command: &Value) -> Option<Handle> {
    let command = record(command)?;
    if int_of(command.get(COMMAND_TYPE)?)? != CommandType::UseAbility as i64 {
        return None;
    }
    let data = record(command.get(COMMAND_DATA)?)?;
    let Value::List(_, ints) = data.get(INTS)? else {
        return None;
    };
    let Value::List(_, objects) = data.get(OBJECTS)? else {
        return None;
    };
    let ability = i32::try_from(int_of(ints.first()?)?).ok()?;
    let resolve = |index| {
        let saved = u32::try_from(int_of(objects.get(index)?)?).ok()?;
        if saved == u32::MAX {
            Some(ObjectId::INVALID)
        } else {
            world.saved_ids.get(&saved).copied()
        }
    };
    let target = resolve(0)?;
    let item = resolve(1)?;
    let location = match data.get(VECTORS) {
        Some(Value::List(_, vectors)) => match vectors.first() {
            Some(Value::Vector3f(point)) if point != &[0.0; 3] => Some(*point),
            _ => None,
        },
        _ => None,
    };
    if location.is_some_and(|point| !point.iter().all(|value| value.is_finite())) {
        return None;
    }
    let handle = new_command(
        CommandType::UseAbility,
        Body::Ability(AbilityUse {
            ability,
            target,
            location,
        }),
    );
    {
        let mut resumed = handle.borrow_mut();
        resumed.is_static = command.get(STATIC).and_then(int_of).unwrap_or(0) != 0;
        resumed.player_issued = command.get(PLAYER_ISSUED).and_then(int_of).unwrap_or(0) != 0;
        resumed.objects.insert(1, item);
        if let Some(Value::List(_, floats)) = data.get(FLOATS) {
            if let Some(Value::Float32(range)) = floats.first() {
                resumed.floats.insert(0, *range);
            }
        }
    }
    Some(handle)
}

impl World {
    pub(crate) fn restore_saved_commands(&mut self, id: ObjectId, character: &Record) {
        if let Some(handle) = resumed_command(character) {
            self.restore_running_command(id, &handle);
            self.loaded.movements.insert(id, handle);
        } else if character
            .get(QUEUE)
            .and_then(record)
            .is_some_and(|queue| queue.get(COMMAND).and_then(record).is_some())
        {
            // A waiting ability cannot bypass an active command the port cannot resume.
            return;
        }
        if let Some(Value::List(_, waiting)) = character.get(WAITING) {
            let commands: Vec<_> = waiting
                .iter()
                .map_while(|command| waiting_ability(self, command))
                .collect();
            if !commands.is_empty() {
                self.restore_waiting_commands(id, &commands);
                self.loaded.waiting_abilities.insert(id, commands);
            }
        }
    }
}

/// The list keeps each original waiting command until it begins or is cancelled. Unknown
/// commands keep their original rows while the same native queue can still be carried.
pub(crate) fn write_waiting_progress(
    out: &mut Record,
    restored: Option<&[Handle]>,
    keep_unmodeled: bool,
) {
    if !keep_unmodeled && restored.is_none() {
        out.remove(WAITING);
        return;
    }
    let Some(Value::List(_, waiting)) = out.get_mut(WAITING) else {
        return;
    };
    let mut commands = restored.unwrap_or_default().iter();
    waiting.retain(|_| {
        commands.next().map_or(keep_unmodeled, |command| {
            command.borrow().status == Status::Pending
        })
    });
}

/// A loaded cast already paid its cost. The original reload leaves the spent mana and
/// eventually writes no cast or impact. Keep the unresumed animation record at its source
/// clock and bound its life by the stored subaction timer (0x7a464e–0x7a46b4).
pub(crate) fn age_carried_cast(out: &mut Record, elapsed_ms: u128) {
    if elapsed_ms == 0 {
        return;
    }
    let Some(queue) = out.get_mut(QUEUE).and_then(record_mut) else {
        return;
    };
    let active_ability = queue
        .get(COMMAND)
        .and_then(record)
        .and_then(|command| command.get(COMMAND_TYPE))
        .and_then(int_of)
        == Some(CommandType::UseAbility as i64);
    if !active_ability {
        return;
    }
    let Some(Value::List(_, subs)) = queue.get_mut(SUBACTIONS) else {
        return;
    };
    let [entry] = subs.as_mut_slice() else {
        return;
    };
    let Some(animation) = record_mut(entry) else {
        return;
    };
    if animation.get(SUBACTION_TYPE).and_then(int_of) != Some(PLAY_ANIMATION)
        || animation.get(SUBACTION_STARTED).and_then(int_of) != Some(1)
    {
        return;
    }
    let (Some(Value::Sint32(age)), Some(Value::Sint32(duration))) = (
        animation.get(SUBACTION_ELAPSED_MS),
        animation.get(SUBACTION_DURATION_MS),
    ) else {
        return;
    };
    if *age < 0 || *duration <= 0 {
        return;
    }
    let age = (*age as u128).saturating_add(elapsed_ms);
    if age >= *duration as u128 {
        subs.clear();
        queue.remove(COMMAND);
    } else {
        animation.set(SUBACTION_ELAPSED_MS, Value::Sint32(age as i32));
    }
}

/// Update the active native subaction in a carried record. A finished, replaced or cancelled
/// move has no current action. In-flight saves still resume toward their current target.
pub(crate) fn write_progress(out: &mut Record, handle: &Handle, position: [f32; 3]) {
    let cmd = handle.borrow();
    let Body::Walk { goals, .. } = &cmd.body else {
        return;
    };
    let Some(Goal::Point(goal)) = goals.first() else {
        return;
    };
    let Some(queue) = out.get_mut(QUEUE).and_then(record_mut) else {
        return;
    };
    if !matches!(cmd.status, Status::Pending | Status::Running) {
        queue.remove(COMMAND);
        if let Some(Value::List(_, subs)) = queue.get_mut(SUBACTIONS) {
            subs.clear();
        }
        return;
    }
    if let Some(Value::List(_, vectors)) = queue
        .get_mut(COMMAND)
        .and_then(record_mut)
        .and_then(|command| command.get_mut(COMMAND_DATA))
        .and_then(record_mut)
        .and_then(|parameters| parameters.get_mut(VECTORS))
    {
        if let Some(Value::Vector3f(direction)) = vectors.get_mut(1) {
            *direction = cmd.arrival_direction.unwrap_or([0.0; 3]);
        }
    }
    let Some(Value::List(_, subs)) = queue.get_mut(SUBACTIONS) else {
        return;
    };
    let Some(data) = subs
        .first_mut()
        .and_then(record_mut)
        .and_then(|sub| sub.get_mut(SUBACTION_DATA))
        .and_then(record_mut)
    else {
        return;
    };
    if let Some(Value::List(_, points)) = data.get_mut(VECTORS) {
        if let [Value::Vector3f(end), Value::Vector3f(resolved), Value::Vector3f(current), ..] =
            &mut points[..]
        {
            // Preserve the two native points when the party has not retargeted the move.
            if *goal != *resolved {
                *end = *goal;
                *resolved = *goal;
            }
            *current = position;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        area::load_area, campaign::Campaign, das, save_session::restore_from_tree,
        save_snapshot::Clock,
    };
    use aurora::gff4::FieldType;
    use std::{path::PathBuf, sync::Arc};

    #[test]
    fn a_carried_cast_ages_and_expires_across_saves() {
        let mut command = Record::new();
        command.set(COMMAND_TYPE, Value::Uint8(CommandType::UseAbility as u8));
        let mut animation = Record::new();
        animation.set(SUBACTION_TYPE, Value::Uint32(PLAY_ANIMATION as u32));
        animation.set(SUBACTION_STARTED, Value::Uint8(1));
        animation.set(SUBACTION_ELAPSED_MS, Value::Sint32(300));
        animation.set(SUBACTION_DURATION_MS, Value::Sint32(1707));
        let mut queue = Record::new();
        queue.set(COMMAND, Value::Struct(command));
        queue.set(
            SUBACTIONS,
            Value::List(FieldType::Struct, vec![Value::Struct(animation)]),
        );
        let mut character = Record::new();
        character.set(das::label::POSITION, Value::Vector3f([0.0; 3]));
        character.set(QUEUE, Value::Struct(queue));
        let source = character.clone();

        age_carried_cast(&mut character, 0);
        assert_eq!(character, source);
        age_carried_cast(&mut character, 1406);
        let queue = record(character.get(QUEUE).unwrap()).unwrap();
        assert!(queue.get(COMMAND).is_some());
        let Some(Value::List(_, subactions)) = queue.get(SUBACTIONS) else {
            panic!("missing animation subaction");
        };
        let animation = record(&subactions[0]).unwrap();
        assert_eq!(
            animation.get(SUBACTION_ELAPSED_MS),
            Some(&Value::Sint32(1706))
        );

        age_carried_cast(&mut character, 1);
        let queue = record(character.get(QUEUE).unwrap()).unwrap();
        assert!(queue.get(COMMAND).is_none());
        assert_eq!(
            queue.get(SUBACTIONS),
            Some(&Value::List(FieldType::Struct, vec![]))
        );

        // The complete player save used to overlay the loaded hero twice
        // and restore the expired current command in the second overlay.
        use das::label::{SAVEGAME_PLAYERCHAR, SAVEGAME_PLAYERCHAR_CHAR};
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let mut player = Record::new();
        player.set(SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(source.clone()));
        world.loaded.player = Some(player);
        world.loaded.characters.insert(hero, source);
        world.clock.advance(0.1);
        world.world_timer_base = Some((0, world.now()));
        let saved_queue = |world: &World| {
            let tree = world.snapshot(Clock { seconds: 0 }).unwrap();
            let player = record(tree.get(SAVEGAME_PLAYERCHAR).unwrap()).unwrap();
            let hero = record(player.get(SAVEGAME_PLAYERCHAR_CHAR).unwrap()).unwrap();
            record(hero.get(QUEUE).unwrap()).unwrap().clone()
        };
        assert_eq!(
            saved_queue(&world),
            *record(world.loaded.characters[&hero].get(QUEUE).unwrap()).unwrap()
        );
        world.clock.advance(1.408);
        let queue = saved_queue(&world);
        assert!(queue.get(COMMAND).is_none());
        assert_eq!(
            queue.get(SUBACTIONS),
            Some(&Value::List(FieldType::Struct, vec![]))
        );
    }

    #[test]
    fn a_restored_waiting_ability_keeps_its_place_and_is_removed_from_the_next_save() {
        let mut world = crate::world::test_world();
        let owner = world.create_fake_pc();
        let target = world.create_fake_pc();
        world.saved_ids.insert(121, owner);
        world.saved_ids.insert(202, target);

        let mut data = Record::new();
        data.set(
            INTS,
            Value::List(FieldType::Sint32, vec![Value::Sint32(10506)]),
        );
        data.set(
            OBJECTS,
            Value::List(
                FieldType::Uint32,
                vec![Value::Uint32(202), Value::Uint32(u32::MAX)],
            ),
        );
        let mut cast = Record::new();
        cast.set(COMMAND_TYPE, Value::Uint8(CommandType::UseAbility as u8));
        cast.set(COMMAND_DATA, Value::Struct(data));
        let mut unsupported = Record::new();
        unsupported.set(COMMAND_TYPE, Value::Uint8(CommandType::PlayAnimation as u8));
        let opaque = Value::Struct(unsupported);
        let mut saved = Record::new();
        saved.set(
            WAITING,
            Value::List(
                FieldType::Struct,
                vec![
                    Value::Struct(cast.clone()),
                    opaque.clone(),
                    Value::Struct(cast.clone()),
                ],
            ),
        );

        world.restore_saved_commands(owner, &saved);
        let queue = world.command_queue(owner);
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].borrow().status, Status::Pending);
        assert_eq!(
            queue[0].borrow().body,
            Body::Ability(AbilityUse {
                ability: 10506,
                target,
                location: None
            }),
        );
        let waiting = world.loaded.waiting_abilities[&owner].clone();
        let mut fresh = saved.clone();
        write_waiting_progress(&mut fresh, Some(&waiting), true);
        assert_eq!(fresh, saved);
        assert!(world.cancel_command(owner, &queue[0]));
        write_waiting_progress(&mut fresh, Some(&waiting), true);
        assert_eq!(
            fresh.get(WAITING),
            Some(&Value::List(
                FieldType::Struct,
                vec![opaque, Value::Struct(cast)]
            ))
        );
    }

    #[test]
    #[ignore = "needs DAO_SAVES with the original Slot_16"]
    fn a_move_waiting_for_a_path_does_not_run_as_an_unobstructed_walk() {
        let path =
            PathBuf::from(std::env::var_os("DAO_SAVES").unwrap()).join("Slot_16/savegame.das");
        let tree = das::parse(&std::fs::read(path).unwrap()).unwrap();
        let save = restore_from_tree(&tree).unwrap();
        assert!(resumed_command(&save.raw.characters[&148846]).is_none());
    }

    #[test]
    #[ignore = "needs DAO_PATH and DAO_SAVES with the original Arl of Denerim Estate Slot_15"]
    fn the_estate_summon_resumes_its_saved_step_across_a_second_save() {
        let game = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let saves = PathBuf::from(std::env::var_os("DAO_SAVES").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let rm = Arc::new(rm);
        let campaign = Campaign::read(
            &game.join("modules/single player/singleplayer.cif"),
            None,
            "",
        )
        .unwrap();
        let load = |bytes: &[u8]| {
            let restore = restore_from_tree(&das::parse(bytes).unwrap()).unwrap();
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            let pc = world.create_fake_pc();
            world.enter_module_from_save(pc);
            world.restore_plots_and_variables(&restore);
            let node = campaign.area_node(&restore.area).unwrap();
            world
                .enter_area_from_save(&load_area(&rm, &node.area, &node.environment).unwrap())
                .unwrap();
            world.apply_restore(pc, &restore).unwrap();
            let id = world.saved_ids[&140413];
            (world, id)
        };
        let snapshot =
            |world: &World| das::write(&world.snapshot(Clock { seconds: 0 }).unwrap()).unwrap();
        let step = |world: &mut World| {
            world.advance_time(0.04);
            world.tick_actions(0.04);
        };
        let input = std::fs::read(saves.join("Slot_15/savegame.das")).unwrap();
        let (mut world, id) = load(&input);
        let start = world.object(id).unwrap().position;
        let cmd = world.current_command(id).unwrap();
        assert!(world.cancel_command(id, &cmd));
        let (cancelled, id) = load(&snapshot(&world));
        assert!(cancelled.current_command(id).is_none());
        assert_eq!(cancelled.object(id).unwrap().position, start);
        let (mut world, id) = load(&input);
        assert_eq!(
            world.current_command(id).unwrap().borrow().ty,
            CommandType::MoveToLocation
        );
        for _ in 0..6 {
            step(&mut world);
        }
        let mid = world.object(id).unwrap().position;
        assert!(mid[0] > start[0] && mid[0] < 47.93, "{mid:?}");
        let (mut loaded, id) = load(&snapshot(&world));
        assert_eq!(loaded.object(id).unwrap().position, mid);
        for _ in 0..200 {
            step(&mut loaded);
        }
        // The same save quicksaved by the original after the move.
        let end = loaded.object(id).unwrap().position;
        assert!(
            (end[0] - 47.935112).hypot(end[1] - 10.116636) < 0.10,
            "{end:?}"
        );
        let (final_world, id) = load(&snapshot(&loaded));
        assert!(final_world.current_command(id).is_none());
        assert_eq!(final_world.object(id).unwrap().position, end);
    }
}
