//! The command queue: the per-object queue of commands that scripts build with the Command*
//! routines and add with AddCommand, and the code that carries them out in [`World::tick`].
//!
//! The C++ tree has no command model, so the queue is designed here from the routine names and
//! signatures and then checked against the AddCommand and ClearAllCommands handlers (0x73cd10,
//! 0x73c930, 0x73c730). Commands run in the order they were added, or from the front of the
//! waiting list when added with the front flag; the priority argument does not order them: 1 to 3
//! clear the commands that are not static first. A finished command fires COMMAND_COMPLETE on
//! its owner, and each added command fires COMMAND_PENDING. Movement walks the navmesh of the current area when there is one, and
//! otherwise goes straight; a wall on the way (a Collision ray hit) replans the path. Speeds,
//! durations, probe heights and the meaning of the flag arguments are unverified (NOTES.md).

mod path_census;
pub use path_census::{CensusOutcome, CensusRow};
mod repeat_log;
use repeat_log::should_log_route;
pub use repeat_log::RepeatLimiter;

use crate::det::HashMap;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use nwscript::{Engine, ObjectId, Variable};

use crate::area::Area;
use crate::events::{Event, EventType};
use crate::facing;
use crate::physics::{
    Collision, CreatureFootprint, NavMesh, PlaceableShape, Route, Vec3, SNAP_FAR_PROBE, STEP_UP,
};
use crate::placeable::action;
use crate::rules::Action;
use crate::script::funcs_query::PLACEABLE_ACTION;
use crate::script::funcs_state::ConversationRequest;
use crate::world::{object_type, Object, World};

/// Walking speed in metres per second of a creature whose appearance row gives none (the port's own value; the exe's
/// speeds are the row's `Game_WalkSpeed`, `Game_RunSpeed` and `Game_CbtSpeed`, see [`Speeds`]).
pub const WALK_SPEED: f32 = 2.5;
/// Running speed in metres per second of a creature whose appearance row gives none (see [`WALK_SPEED`]).
pub const RUN_SPEED: f32 = 5.0;

/// The movement speeds of an appearance row (`appearances`, m2da id 2). The exe's appearance setter `0xa6b2b0` reads
/// the three columns into the animation object (`Game_WalkSpeed` `+0x30`, `Game_RunSpeed` `+0x34`, `Game_CbtSpeed`
/// `+0x38`, hashes `0x958f23c8`, `0xa0dcd78c`, `0x0dc3ebb2`), and the movement controller's speed target `0xa63120`
/// (called by `0xa635d0`, which eases the current speed towards it) picks one by the creature's state: with the
/// combat stance flag (`+0xf9`, set by `0x6a7f30(1)` through `0xa631d0`, which `0x6aba40` calls when the creature enters combat) the
/// combat column (`Game_CbtStrFSpeed` for a strafing creature, which the port does not model) whatever the move
/// mode, else `Game_WalkSpeed` for move mode 1 and `Game_RunSpeed` for mode 2, times the scale at `+0xd4` (the port's
/// `speed_factor`). Humans, elves and dwarves: 1.54 (some 1.3) walk, 6.0 run, 4.66 in combat; hurlocks, genlocks and
/// the animals have rows of their own (a wolf 6.82 or more).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Speeds {
    pub walk: f32,
    pub run: f32,
    pub combat: f32,
    /// `Game_CbtStrFSpeed`: the combat pace of a creature that moves with its face to its target (0 when the row has none).
    pub strafe: f32,
}

impl Speeds {
    /// The speed of a move: the combat column in the combat stance, else the walk or run column. A column that is 0 or
    /// missing falls back to the port's old constants, so a row with no speed (the exe would not move it) does not
    /// freeze a creature.
    pub fn of_move(self, fast: bool, combat_stance: bool) -> f32 {
        let (column, fallback) = match (combat_stance, fast) {
            (true, _) => (self.combat, RUN_SPEED),
            (false, true) => (self.run, RUN_SPEED),
            (false, false) => (self.walk, WALK_SPEED),
        };
        if column > 0.0 {
            column
        } else {
            fallback
        }
    }
}

/// How fast the pace changes, metres per second per second: the speed controller `0xa635d0` moves the current speed
/// towards the target by `dt_ms * 0.001 * 8.0` per call (the doubles at `0xae7118` and `0xb1b7c8`, read from the exe's
/// data), up and down alike. Its snap to the target when the creature's two direction vectors oppose (`0xb190a4`
/// is 0) is not ported.
pub const PACE_EASING: f32 = 8.0;
/// Only party members out of the combat stance ease (pass 741): the tactics sweep's "Surrounded by" rows (148 to 150, 153) count
/// foes that must reach their ring slots at once, and easing every creature, or strafing at a longer reach, broke them.
/// A walk that began no later than this many seconds after the creature's last walk step goes on from that pace; a
/// longer gap means the creature stood still and starts from 0 (the exe keeps the speed on the controller and brakes
/// it at 8 m/s^2, so 0.25 s of braking leaves most of a walk pace).
const PACE_KEEP: f32 = 0.25;
/// Pass 741, GUESSED: a melee reposition (the attacker's walk to its ring slot) shorter than this many metres (1.0; 2.5
/// broke the tactics sweep's row 153) is a strafe, paced by `Game_CbtStrFSpeed`; the exe's rule for the strafing flag was not read.
const STRAFE_REACH: f32 = 1.0;

/// The pace over `dt` seconds for a creature at `current` with target pace `target`: the average of the eased start and
/// end, so a walk covers the distance the ramp gives. Returns (average, end).
pub fn eased_pace(current: f32, target: f32, dt: f32) -> (f32, f32) {
    let step = PACE_EASING * dt;
    let end = if target > current {
        (current + step).min(target)
    } else {
        (current - step).max(target)
    };
    ((current + end) * 0.5, end)
}

/// Seconds a playing animation takes, since the animation durations are not read (unverified).
pub const DEFAULT_ANIMATION_SECONDS: f32 = 1.0;
/// The reach of a melee attack, from the attacker's centre to the target's centre, less the two body radii added
/// by [`World::in_melee_reach`] (verified: 1.5 at `0xc021fc`, exe 0x6a8380; the exe adds 0.25 when a flag on the
/// attacker is set, not read here).
pub const MELEE_REACH: f32 = 1.5;
/// How near an object must be to use it (unverified).
pub const USE_RANGE: f32 = 2.0;
/// The priority of a command that was not given one.
pub const DEFAULT_PRIORITY: i32 = 0;

/// How far above a point the floor is looked for, in metres (unverified).
const FLOOR_PROBE: f32 = 2.0;
/// How far from a goal that cannot be stood on a partial route may end and still count as arrived (metres).
const SNAP_GOAL: f32 = 2.0;

/// Path replans allowed after walls before a walk fails.
const MAX_REPLANS: u32 = 3;
/// Times a walk uses the same closed door for one goal before it fails (a locked door stays shut).
const MAX_DOOR_USES: usize = 2;
/// Seconds a walk waits after using a door, for it to swing open (unverified).
const DOOR_WAIT: f32 = 0.5;
/// Loop guards: one walk advances by path points, and a tick runs a bounded number of commands.
const MAX_WALK_STEPS: usize = 10_000;
const MAX_COMMANDS_PER_TICK: usize = 1_000;
/// How far the slot of a melee attacker may move before its path is planned again, in metres.
const MELEE_REPLAN_DISTANCE: f32 = 0.75;
/// Distance at or under which a walker counts as being at its goal.
const ARRIVE_DISTANCE: f32 = 1e-3;

/// A location: an area, a position and the script facing in degrees (`GetFacing`'s convention, see
/// [`crate::facing`]). Scripts pass it as an engine value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    pub area: ObjectId,
    pub position: Vec3,
    pub facing: f32,
}

/// The engine value of a location.
pub fn location_value(location: Location) -> Variable {
    Variable::EngineType(Some(Engine::new(location)))
}

/// The location in an engine value, if the value is one.
pub fn location_of(value: &Variable) -> Option<Location> {
    match value {
        Variable::EngineType(Some(engine)) => {
            if let Some(location) = engine.downcast_ref::<Location>() {
                return Some(*location);
            }
            // The Location routines (`GetLocation`, `Location`, ...) of `funcs_query` make their
            // own value, with the facing as a direction vector. Before this the move commands
            // ignored every location a script built, so no ambient walk ever started.
            engine
                .downcast_ref::<crate::script::funcs_query::Location>()
                .map(|l| Location {
                    area: l.area,
                    position: l.position,
                    facing: facing::script_angle(l.orientation, true),
                })
        }
        _ => None,
    }
}

/// The kind of a command, as GetCommandType reports it. The numbers are the rows of the
/// install's `commands.gda` (COMMAND_TYPE ids; verified: `rules_core` compares the type of the
/// COMMAND_PENDING event with 1 for an attack and 25 for an ability, the rows "Attack" and
/// "Use Ability"). The table has one row for "Sheathing", so the unsheathe command's number is
/// this port's own (unverified).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum CommandType {
    Invalid = 0,
    Attack = 1,
    JumpToObject = 9,
    JumpToLocation = 10,
    Wait = 13,
    PlayAnimation = 14,
    MoveAwayFromObject = 16,
    StartConversation = 18,
    MoveToLocation = 20,
    MoveToObject = 21,
    MoveToMultiLocations = 22,
    UseAbility = 25,
    EquipItem = 29,
    UnequipItem = 30,
    UseObject = 31,
    DeathBlow = 38,
    SheatheWeapons = 39,
    SwitchWeaponSet = 40,
    Turn = 41,
    Fly = 42,
    UnsheatheWeapons = 1039,
}

/// Where a command stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Queued and not started, or interrupted and waiting to start again.
    Pending,
    /// At the head of its queue and started.
    Running,
    /// Finished. Its result is set.
    Done,
    /// Removed before it finished.
    Cancelled,
}

/// Where a walk goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    /// A fixed point.
    Point(Vec3),
    /// A fixed spell target, reached from within casting range.
    PointInRange { point: Vec3, range: f32 },
    /// An object's position, reached once within `range`.
    Object { target: ObjectId, range: f32 },
    /// The point `distance` metres from `target`, on the line from it through the walker. Fixed when
    /// the walk starts.
    Away { target: ObjectId, distance: f32 },
}

/// What a command does.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// Walk to each goal in turn. `fast` runs, and `straight` skips the navmesh.
    Walk {
        goals: Vec<Goal>,
        fast: bool,
        straight: bool,
    },
    /// Walk into melee range of `target`, then swing once.
    Attack {
        target: ObjectId,
    },
    /// Walk to `target`, then fire USE on it with the owner as the creator.
    Use {
        target: ObjectId,
    },
    Wait {
        seconds: f32,
    },
    /// Play an animation (a row of `anim_base.gda`) for `seconds`: the length of its ani times
    /// the loops asked for, or [`DEFAULT_ANIMATION_SECONDS`] when the ani is not known.
    Animate {
        animation: i32,
        seconds: f32,
    },
    /// Move to the goal at once.
    Jump {
        goal: Goal,
    },
    /// Equip the carried `item` in `slot`.
    Equip {
        item: ObjectId,
        slot: i32,
    },
    /// Move the equipped `item` back to the carried list.
    Unequip {
        item: ObjectId,
    },
    /// Kill `target` at once.
    Kill {
        target: ObjectId,
    },
    /// Begin the conversation `resref` with `listener`, the owner being the speaker.
    Converse {
        listener: ObjectId,
        resref: String,
    },
    /// Turn by `degrees` at once.
    Turn {
        degrees: f32,
    },
    /// Use an ability: walk into its reach, then fire the ability events (see
    /// [`crate::abilities`]).
    Ability(crate::abilities::AbilityUse),
    /// Switch the owner to weapon set `set` (-1 the next one) at once (see `World::switch_weapon_set`). It finishes
    /// with 1 when the switch was made.
    WeaponSet {
        set: i32,
    },
    /// Draw (`true`) or sheathe (`false`) the owner's weapons (see `World::set_weapons_unsheathed`). It finishes at once
    /// with 1.
    Draw {
        drawn: bool,
    },
}

/// Progress of the running command.
#[derive(Debug, Default)]
struct Run {
    started: bool,
    remaining: f32,
    /// Remaining cast time when the projectile launches or a direct ability impacts.
    ability_event_remaining: f32,
    /// Remaining cast time when the initial conjure phase ends.
    ability_conjure_remaining: f32,
    /// The time the timer was started with.
    total: f32,
    /// Index of the goal being walked.
    goal: usize,
    path: Vec<Vec3>,
    /// The next path point to walk to.
    next: usize,
    /// The route stops short of the goal (the goal is unreachable): the walk fails at its end.
    partial: bool,
    /// Cells that blocked the walk, kept out of the routes planned for this goal.
    avoid: Vec<(usize, usize)>,
    replans: u32,
    /// Doors this walk has used for the goal, and the time left to wait for the last one to swing.
    door_uses: Vec<ObjectId>,
    wait: f32,
    /// Walk: 0 while translating, 1 while turning at the destination. Attack: 0 while closing,
    /// 1 in range. Ability: 0 while closing, 1 awaiting release, 2 awaiting direct impact,
    /// 3 after the ability impacted or launched its projectile.
    phase: u8,
    swung: bool,
    /// Attack: the point of the melee ring the path leads to.
    melee_point: Option<Vec3>,
    /// Attack: the target whose ring the walk enters; its footprint does not count in the route.
    melee_target: Option<ObjectId>,
    /// How many times the walk has run (for the `DAO_WALK_LOG` trace).
    calls: u32,
}

/// An unlocked door only needs to be usable. Read and check a key only when locked.
fn locked_door_opens(usable: bool, locked: bool, carries_key: impl FnOnce() -> bool) -> bool {
    usable && (!locked || carries_key())
}

#[cfg(test)]
mod door_route_tests {
    /// Pass 738: the slab test of the sight line through a locked door's box.
    #[test]
    fn a_segment_across_a_door_box_hits_it_and_one_beside_it_does_not() {
        let (min, max) = ([-1.0, 0.0, 0.0], [1.0, 0.2, 2.0]);
        assert!(super::segment_hits_box(
            [0.0, -2.0, 1.0],
            [0.0, 3.0, 1.0],
            min,
            max
        ));
        assert!(!super::segment_hits_box(
            [3.0, -2.0, 1.0],
            [3.0, 3.0, 1.0],
            min,
            max
        ));
        assert!(!super::segment_hits_box(
            [0.0, 1.0, 1.0],
            [0.0, 3.0, 1.0],
            min,
            max
        ));
    }

    use super::locked_door_opens;

    /// Seeded: a closed door opens to anyone; a locked one only to its key, and never without one.
    #[test]
    fn a_locked_door_routes_only_with_its_key() {
        let carried = ["gen_rope", "bhn_cellar_key"];
        let has = |key: &str, carried: &[&str]| {
            !key.is_empty() && carried.iter().any(|tag| tag.eq_ignore_ascii_case(key))
        };
        assert!(locked_door_opens(true, false, || has("", &[])), "closed, no key");
        assert!(!locked_door_opens(false, false, || has("", &[])), "not usable");
        assert!(
            !locked_door_opens(true, true, || has("", &carried)),
            "locked, no KeyName: lockpicking is not modelled"
        );
        assert!(
            !locked_door_opens(true, true, || has("bhn_gate_key", &carried)),
            "locked, the party carries another key"
        );
        assert!(
            locked_door_opens(true, true, || has("BHN_CELLAR_KEY", &carried)),
            "locked, the key is carried (tags compare without case)"
        );
        assert!(
            !locked_door_opens(true, true, || has("bhn_cellar_key", &[])),
            "locked, nobody carries the key"
        );
    }
}

/// One command. Scripts hold it through a [`Handle`].
#[derive(Debug)]
pub struct Command {
    pub ty: CommandType,
    pub body: Body,
    pub priority: i32,
    /// The flag the UI sets on a command the player issued (command field +0x10, which
    /// GetCommandIsPlayerIssued reads). Scripts cannot set it.
    pub player_issued: bool,
    /// A continuous steering request retries against obstacles without reporting an order failure.
    pub silent_walk_failure: bool,
    /// The command's static flag (command field +0xc): AddCommand's fourth argument, and 1 for
    /// the DeathBlow and Fly builders. A static command survives ClearAllCommands, the clearing
    /// by AddCommand's priority and ClearCurrentCommand.
    pub is_static: bool,
    pub status: Status,
    /// Set when the command finishes: 1 for success, 0 for failure.
    pub result: i32,
    /// The cast script’s impact result, separate from the order's completion status.
    pub ability_result: Option<crate::abilities::AbilityResult>,
    /// The arguments the routine that made the command was given, by position. Scripts read and
    /// write them with GetCommandInt and the related routines.
    pub ints: BTreeMap<i32, i32>,
    pub floats: BTreeMap<i32, f32>,
    pub objects: BTreeMap<i32, ObjectId>,
    /// The final facing from vector slot 1 of a native MoveToLocation command.
    pub(crate) arrival_direction: Option<Vec3>,
    run: Run,
}

/// A command as scripts hold it. Copies of the value share the command.
pub type Handle = Rc<RefCell<Command>>;

/// A new command of `ty` that does `body`, not yet queued.
pub fn new_command(ty: CommandType, body: Body) -> Handle {
    let mut ints = BTreeMap::new();
    let mut objects = BTreeMap::new();
    if let Body::Ability(usage) = &body {
        ints.insert(0, usage.ability);
        objects.insert(0, usage.target);
        objects.insert(1, ObjectId::INVALID);
    }
    Rc::new(RefCell::new(Command {
        ty,
        body,
        priority: DEFAULT_PRIORITY,
        player_issued: false,
        silent_walk_failure: false,
        is_static: false,
        status: Status::Pending,
        result: 0,
        ability_result: None,
        ints,
        floats: BTreeMap::new(),
        objects,
        arrival_direction: None,
        run: Run::default(),
    }))
}

impl Command {
    pub(crate) fn set_arrival_direction(&mut self, direction: Vec3) {
        self.arrival_direction = (direction.iter().all(|value| value.is_finite())
            && (direction[0] != 0.0 || direction[1] != 0.0))
            .then_some(direction);
    }

    /// Keep the arguments of the routine that made this command, by position.
    pub fn record_args(&mut self, args: &[Variable]) {
        for (i, arg) in args.iter().enumerate() {
            let i = i as i32;
            match arg {
                Variable::Int(v) => {
                    self.ints.insert(i, *v);
                }
                Variable::Float(v) => {
                    self.floats.insert(i, *v);
                }
                Variable::Object(v) => {
                    self.objects.insert(i, *v);
                }
                _ => {}
            }
        }
    }
}

/// The engine value of a command.
pub fn command_value(handle: &Handle) -> Variable {
    Variable::EngineType(Some(Engine::new(handle.clone())))
}

/// A point rounded to half a metre, for the keys of the repeated-line limiter.
fn quantize(p: Vec3) -> [i32; 3] {
    p.map(|v| (v * 2.0).round() as i32)
}

/// The command in an engine value, if the value is one.
pub fn command_of(value: &Variable) -> Option<Handle> {
    match value {
        Variable::EngineType(Some(engine)) => engine.downcast_ref::<Handle>().cloned(),
        _ => None,
    }
}

/// The queues and the state the command code keeps.
#[derive(Default)]
pub struct ActionState {
    append_order: bool,
    /// The speeds of each appearance row read so far ([`World::appearance_speeds`]); None when the row is missing.
    speeds: HashMap<i32, Option<Speeds>>,
    /// Queued commands by owner, the running one first.
    queues: HashMap<ObjectId, Vec<Handle>>,
    /// The pace each walker had at its last step and the game time of that step (see [`eased_pace`]).
    pace: HashMap<ObjectId, (f32, f32)>,
    /// The last command each owner finished.
    previous: HashMap<ObjectId, Handle>,
    /// The target of each creature's last attack or targeted cast: the combat record's `+4` (creature `+0xc60`), which
    /// GetAttackTarget reads (0x655000). The attack command's start handler (0x742fd0) stores the target when the
    /// command begins; nothing clears it when the command ends. It goes back to -1 when the creature leaves combat
    /// (0x6abbf0), when an ability command ends out of combat (0x746ba0) and when the record is loaded.
    attack_targets: HashMap<ObjectId, ObjectId>,
    /// The animation each object was last given with PlayAdditiveAnimation.
    additive: HashMap<ObjectId, i32>,
    /// The disabling effect type each stopped creature was last announced under (`World::track_disabled`).
    disabled: HashMap<ObjectId, (i32, i32)>,
    /// Seconds left of the one-shot a knockback (1057) put each creature in; its queue is held meanwhile.
    staggered: HashMap<ObjectId, f32>,
    /// The area object and its ARE data, so the navmesh can be built when a move needs it.
    area_source: Option<(ObjectId, Area)>,
    /// The navmesh of an area, keyed by its object. None if the area has none.
    nav: Option<(ObjectId, Option<NavMesh>)>,
    /// The box of each placeable of the area: min, max, whether it blocks, whether it is a door, and its
    /// own shape when it has one (see [`World::set_placeable_box`]). Applied to the navmesh when it is
    /// built.
    placeable_boxes: HashMap<ObjectId, (Vec3, Vec3, bool, bool, Option<PlaceableShape>)>,
    /// Effective blocking and door routing last applied to the current mesh.
    applied_placeables: HashMap<ObjectId, (bool, bool)>,
    /// The failed-walk log lines already written, so a walk that fails again and again (a follower that cannot
    /// reach its place) is logged at the 1st, 2nd, 4th ... failure and not every time (pass 299).
    walk_fail_log: RepeatLimiter,
}

impl ActionState {
    /// The objects that have a command queue, in no particular order.
    pub(crate) fn queue_owners(&self) -> Vec<ObjectId> {
        self.queues.keys().copied().collect()
    }

    /// The number of owners with a command queue (for `ORIGINS_MEM_LOG`).
    pub(crate) fn queues_len(&self) -> usize {
        self.queues.len()
    }

    /// Record the area just loaded as `id`, so its navmesh can be built on first use.
    pub(crate) fn set_area_source(&mut self, id: ObjectId, area: Area) {
        self.area_source = Some((id, area));
        self.placeable_boxes.clear();
        self.applied_placeables.clear();
    }

    /// Drop what is kept for an object that has been removed from the world.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.queues.remove(&id);
        self.previous.remove(&id);
        self.attack_targets.remove(&id);
        self.additive.remove(&id);
        if self
            .area_source
            .as_ref()
            .is_some_and(|(area, _)| *area == id)
        {
            self.area_source = None;
        }
        if self.nav.as_ref().is_some_and(|(area, _)| *area == id) {
            self.nav = None;
        }
    }

    fn navmesh_for(&self, area: Option<ObjectId>) -> Option<&NavMesh> {
        let key = area.unwrap_or(ObjectId::INVALID);
        self.nav
            .as_ref()
            .filter(|(k, _)| *k == key)
            .and_then(|(_, mesh)| mesh.as_ref())
    }
}

/// What one step of a command reports.
enum Step {
    Running,
    Finished { used: f32, result: i32 },
}

/// What a walk reports. `used` is the time it took.
enum Walk {
    Moving,
    Arrived { used: f32 },
    Failed { used: f32 },
}

/// What one step of a melee attacker's walk to its slot reports.
enum Approach {
    Moving,
    /// The slot is reached.
    Arrived {
        used: f32,
    },
    /// Every slot is held: the attacker waits outside the ring.
    Waiting {
        used: f32,
    },
    Failed {
        used: f32,
    },
}

/// What moving along a path reports.
enum Follow {
    Moved {
        distance: f32,
    },
    /// The walk could not step on. `cell` is the cell it tried to enter.
    Blocked {
        moved: f32,
        cell: Option<(usize, usize)>,
    },
}

/// How far ahead of a grabber its victim is held, in metres (GUESSED, see [`World::sync_grabs`]).
const GRAB_HOLD: f32 = 1.2;
/// How far an effect's engine vector pushes a creature, in metres (GUESSED, see [`World::shove_from`]).
pub(crate) const SHOVE: f32 = 4.0;

impl World {
    /// Queue `command` for `owner`. Returns false if the owner is missing, the command is not
    /// pending, or it is already queued. `front` puts it ahead of the other waiting commands
    /// (AddCommand 0x73cd10 pushes it to the front or the back of the list at object+0x2cc; the
    /// running command keeps running). `priority` 1 to 3 first clears: 1 cancels a running
    /// command that is not static, 2 and 3 also drop the waiting commands that are not static
    /// (3 does so only when the new command does not name the creature's current target; the
    /// target test is not ported, so it clears). -1 (the script default) is replaced by the `commands` sheet's
    /// `AddBehavior` first (`add_behavior`). Any other priority clears nothing: the engine does not order the
    /// queue by priority.
    pub fn add_command(
        &mut self,
        owner: ObjectId,
        command: &Handle,
        player_issued: bool,
        front: bool,
        priority: Option<i32>,
    ) -> bool {
        if !self.contains(owner) || command.borrow().status != Status::Pending {
            return false;
        }
        if std::env::var_os("DAO_CMD_LOG").is_some() {
            eprintln!(
                "[cmd] add {owner:?} player {player_issued} front {front} {:?}",
                command.borrow().body
            );
        }
        let queued = self
            .actions
            .queues
            .get(&owner)
            .is_some_and(|q| q.iter().any(|c| Rc::ptr_eq(c, command)));
        if queued {
            return false;
        }
        {
            let mut cmd = command.borrow_mut();
            cmd.player_issued = player_issued;
            if let Some(p) = priority {
                cmd.priority = p;
            }
        }
        let clearing = match priority {
            Some(-1) => Some(self.add_behavior(owner, command.borrow().ty)),
            other => other,
        };
        match clearing {
            Some(1) => self.clear_commands(owner, false),
            Some(2) | Some(3) => self.clear_commands(owner, true),
            _ => {}
        }
        let queue = self.actions.queues.entry(owner).or_default();
        let running = queue
            .first()
            .is_some_and(|c| c.borrow().status == Status::Running);
        let at = if front { running as usize } else { queue.len() };
        queue.insert(at, command.clone());
        self.signal_event(Event::new(EventType::COMMAND_PENDING, owner, owner), None);
        true
    }

    pub fn cancel_approach(&mut self, owner: ObjectId) {
        if let Some(head) = self.running_command(owner) {
            let cancel = {
                let c = head.borrow();
                c.player_issued
                    && !c.is_static
                    && match c.body {
                        Body::Attack { .. } => !c.run.swung,
                        Body::Ability(_) => c.run.phase == 0,
                        _ => false,
                    }
            };
            if cancel {
                self.cancel_command(owner, &head);
                self.melee_release(owner);
            }
        }
    }

    /// Scope the queue modifier to this player request. Do not affect subsequent script orders.
    pub fn with_queue_modifier<T>(&mut self, append: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let previous = std::mem::replace(&mut self.actions.append_order, append);
        let result = f(self);
        self.actions.append_order = previous;
        result
    }

    /// A manual ability supersedes an approach and any waiting orders. A swing or cast
    /// that has already started keeps its resolution and the new ability follows it.
    pub(crate) fn add_player_ability_command(&mut self, owner: ObjectId, command: &Handle) {
        if self.actions.append_order {
            self.add_command(owner, command, true, false, None);
            return;
        }
        let (interrupt, release_melee) = self.running_command(owner).map_or((false, false), |head| {
            let head = head.borrow();
            if head.is_static {
                return (false, false);
            }
            match head.body {
                Body::Attack { .. } => (!head.run.swung, !head.run.swung),
                Body::Ability(_) => (head.run.phase == 0, false),
                Body::Walk { .. } | Body::Use { .. } => (true, false),
                _ => (false, false),
            }
        });
        self.clear_commands(owner, interrupt);
        if release_melee {
            self.melee_release(owner);
        }
        self.add_command(owner, command, true, true, None);
    }

    /// The save already started this command and delivered COMMAND_PENDING.
    pub(crate) fn restore_running_command(&mut self, owner: ObjectId, command: &Handle) {
        self.actions
            .queues
            .entry(owner)
            .or_default()
            .insert(0, command.clone());
    }

    /// Restore the waiting tail in file order without sending a new queue notification.
    pub(crate) fn restore_waiting_commands(&mut self, owner: ObjectId, commands: &[Handle]) {
        self.actions
            .queues
            .entry(owner)
            .or_default()
            .extend(commands.iter().cloned());
    }

    /// What AddCommand does with a priority of -1 (0x73cd10, the argument's default): the exe reads the placement from
    /// the `commands` sheet (M2DA 94, `0x4df580(0x5e)`), row = the command's type, column `AddBehavior`
    /// (0xed36668a) or, when the type is the type of the creature's head command (`0x73c600`), `AddBehaviorSelf`
    /// (0x7569547a); a missing row reads 0. The value is then used as an explicit priority: 1 and 2 clear first
    /// (a Wait is 1 in both columns, an Attack 1, Move To Point 2, Use Ability 2 / 1 when one is running).
    /// So a script's idle `CommandWait` replaces the waits already waiting and a round's Attack drops the queued
    /// waits, where the port used to stack them (19 stacked waits kept Gorim idle for 30 s of the captain's fight).
    fn add_behavior(&mut self, owner: ObjectId, ty: CommandType) -> i32 {
        let head = self
            .actions
            .queues
            .get(&owner)
            .and_then(|queue| queue.first())
            .map(|c| c.borrow().ty);
        let column = if head == Some(ty) {
            "AddBehaviorSelf"
        } else {
            "AddBehavior"
        };
        let rm = self.resources.clone();
        crate::script::funcs_m2da::sheet_in(&mut self.script.twodas, &rm, 94, "commands")
            .and_then(|sheet| {
                sheet
                    .find_row("ID", &(ty as i32).to_string())
                    .map(|row| row.int(column))
            })
            .unwrap_or(0)
    }

    /// Remove `command` from the queue of `owner` and cancel it. Returns false if it was not queued.
    pub fn cancel_command(&mut self, owner: ObjectId, command: &Handle) -> bool {
        let Some(queue) = self.actions.queues.get_mut(&owner) else {
            return false;
        };
        let before = queue.len();
        queue.retain(|c| !Rc::ptr_eq(c, command));
        let removed = queue.len() != before;
        if queue.is_empty() {
            self.actions.queues.remove(&owner);
        }
        if removed {
            let mut cmd = command.borrow_mut();
            cmd.status = Status::Cancelled;
            cmd.run = Run::default();
        }
        removed
    }

    /// ClearAllCommands (handlers 0x65bde0 and 0x73c930): drop the waiting commands that are not
    /// static, and cancel the running command unless it is static. The engine's `all == 0`
    /// variant cancels the running command only in a state that is not decoded (a sub-action
    /// flag), so here it leaves the running command alone.
    pub fn clear_commands(&mut self, owner: ObjectId, all: bool) {
        let Some(queue) = self.actions.queues.get_mut(&owner) else {
            return;
        };
        queue.retain(|c| {
            let mut cmd = c.borrow_mut();
            let running = cmd.status == Status::Running;
            if cmd.is_static || (running && !all) {
                true
            } else {
                if std::env::var_os("DAO_CMD_LOG").is_some() {
                    eprintln!("[cmd] cleared {owner:?} all {all} {:?}", cmd.body);
                }
                cmd.status = Status::Cancelled;
                cmd.run = Run::default();
                false
            }
        });
        if queue.is_empty() {
            self.actions.queues.remove(&owner);
        }
    }

    /// A creature takes part in a conversation that starts: its commands are cleared, the running walk or attack
    /// too. The exe's enter-dialogue routine (`0x7f2460`, reached from the conversation's add-participant
    /// `0x7f1e90`) sends the creature EVENT_TYPE_CREATURE_ENTERS_DIALOGUE (0x56) and calls the object's ClearAllCommands
    /// (`0x73c930(1, 0)`, the routine behind the script's ClearAllCommands). A hero ordered to walk on stops when a
    /// trigger's talk begins; the port let the walk run through the whole talk, into the enemies.
    pub fn enter_dialogue(&mut self, owner: ObjectId) {
        self.clear_commands(owner, true);
    }

    /// Every queued command of every owner: the snapshot a cutscene keeps of the commands its
    /// actors had when it started (see [`World::clear_commands_queued_before`]).
    pub fn queued_commands(&self) -> Vec<Handle> {
        self.actions.queues.values().flatten().cloned().collect()
    }

    /// ClearAllCommands for the commands of `owner` that are in `before` (the snapshot of
    /// [`World::queued_commands`]), as a cutscene's start does to its actors. A command queued after
    /// the snapshot stays: the engine starts the cutscene inside the script that loads it, so a
    /// command the script gives after LoadCutscene is not cleared.
    pub fn clear_commands_queued_before(&mut self, owner: ObjectId, before: &[Handle]) {
        let Some(queue) = self.actions.queues.get_mut(&owner) else {
            return;
        };
        queue.retain(|c| {
            let mut cmd = c.borrow_mut();
            if cmd.is_static || !before.iter().any(|b| Rc::ptr_eq(b, c)) {
                return true;
            }
            cmd.status = Status::Cancelled;
            cmd.run = Run::default();
            false
        });
        if queue.is_empty() {
            self.actions.queues.remove(&owner);
        }
    }

    /// The queued commands of `owner`, the running one first.
    pub fn command_queue(&self, owner: ObjectId) -> Vec<Handle> {
        self.actions.queues.get(&owner).cloned().unwrap_or_default()
    }

    /// The command at the head of the queue of `owner`.
    pub fn current_command(&self, owner: ObjectId) -> Option<Handle> {
        self.actions.queues.get(&owner)?.first().cloned()
    }

    /// The party update's rewrite of a walk in progress (`0x760dc0`, the branch where `0x73c600` answers 20): the head
    /// MoveToLocation keeps running but its goal parameters (vectors 0 and 1 of the command's block) take the new place,
    /// with the flags int 3 = 1, int 1 = 1, int 6 = 0 (`0x761042` to `0x761097`); the port clears the route so the next
    /// step plans from where the walker stands. `fast` is the run/walk choice. False for a head that is not a walk.
    pub fn retarget_walk(&mut self, owner: ObjectId, goal: Vec3, fast: bool) -> bool {
        let Some(head) = self.current_command(owner) else {
            return false;
        };
        let mut cmd = head.borrow_mut();
        if cmd.ty != CommandType::MoveToLocation {
            return false;
        }
        let Body::Walk {
            goals,
            fast: was_fast,
            ..
        } = &mut cmd.body
        else {
            return false;
        };
        // ponytail: the exe rewrites every update; an unmoved goal keeps its route here, a re-plan per update costs a path search.
        if matches!(goals.as_slice(), [Goal::Point(g)] if dist2(*g, goal) < 0.01)
            && *was_fast == fast
        {
            return true;
        }
        *goals = vec![Goal::Point(goal)];
        *was_fast = fast;
        cmd.arrival_direction = None;
        let run = &mut cmd.run;
        run.phase = 0;
        run.goal = 0;
        run.path.clear();
        run.next = 0;
        run.replans = 0;
        run.partial = false;
        run.avoid.clear();
        true
    }

    /// Whether the head command has started casting and still needs to launch a projectile or deliver a direct impact.
    pub(crate) fn is_casting(&self, owner: ObjectId) -> bool {
        self.current_command(owner).is_some_and(|head| {
            let cmd = head.borrow();
            matches!(cmd.body, Body::Ability(_)) && matches!(cmd.run.phase, 1 | 2)
        })
    }

    /// IsConjuring checks its own action state, which ends before the cast animation plays.
    pub(crate) fn is_conjuring(&self, owner: ObjectId) -> bool {
        self.running_command(owner).is_some_and(|head| {
            let cmd = head.borrow();
            matches!(cmd.body, Body::Ability(_))
                && matches!(cmd.run.phase, 1 | 2)
                && cmd.run.remaining > cmd.run.ability_conjure_remaining
        })
    }

    /// Whether the cast `owner` is in the middle of (see [`World::is_casting`]) is broken: the caster is fully held, or
    /// the creature it aims at is a dead foe.
    fn cast_interrupted(&mut self, owner: ObjectId) -> bool {
        if !self.is_casting(owner) {
            return false;
        }
        if self.is_disabled(owner) {
            return true;
        }
        let Some(head) = self.current_command(owner) else {
            return false;
        };
        let target = match head.borrow().body {
            Body::Ability(u) if u.target != owner => u.target,
            _ => return false,
        };
        self.contains(target) && self.is_down(target) && self.is_hostile_to(owner, target)
    }

    /// The command the scripts see as current (GetCurrentCommand, handler 0x65bef0): the head
    /// once it has started. A command that was only added has not been picked up yet.
    pub fn running_command(&self, owner: ObjectId) -> Option<Handle> {
        self.current_command(owner)
            .filter(|c| c.borrow().status == Status::Running)
    }

    /// The commands waiting behind the running one, which is what GetCommandQueueSize and
    /// GetCommandByIndex count (the list at object+0x2cc, handler 0x66d1c0).
    pub fn waiting_commands(&self, owner: ObjectId) -> Vec<Handle> {
        let queue = self.command_queue(owner);
        let skip = queue
            .first()
            .is_some_and(|c| c.borrow().status == Status::Running) as usize;
        queue.into_iter().skip(skip).collect()
    }

    /// The combat record target set by attacks and casts (see
    /// [`ActionState::attack_targets`]); what GetAttackTarget answers when no swing is out.
    pub(crate) fn attack_target_record(&self, owner: ObjectId) -> Option<ObjectId> {
        self.actions.attack_targets.get(&owner).copied()
    }

    pub(crate) fn set_attack_target_record(&mut self, owner: ObjectId, target: ObjectId) {
        self.actions.attack_targets.insert(owner, target);
    }

    /// Clear the combat record's target: the creature left combat (0x6abbf0 stores -1 at record +4).
    pub(crate) fn clear_attack_target_record(&mut self, owner: ObjectId) {
        self.actions.attack_targets.remove(&owner);
    }

    /// The last command `owner` finished.
    pub fn previous_command(&self, owner: ObjectId) -> Option<Handle> {
        self.actions.previous.get(&owner).cloned()
    }

    /// Whether the last command `owner` finished was an attack on `target` that ended without a swing: no route to
    /// it, a down attacker, or a target already down (a negative result, as the exe's attack command reports a
    /// failure; 0 is not a finish there). The play view does not order such an attack again.
    pub fn last_attack_failed(&self, owner: ObjectId, target: ObjectId) -> bool {
        self.previous_command(owner).is_some_and(|c| {
            let c = c.borrow();
            c.result < 0 && matches!(c.body, Body::Attack { target: t } if t == target)
        })
    }

    /// The animation last given to `object` with PlayAdditiveAnimation.
    /// The animation `owner` is playing through CommandPlayAnimation: its `anim_base` id and the
    /// seconds it has played, when the head of the queue is one that has started.
    pub fn playing_animation(&self, owner: ObjectId) -> Option<(i32, f32)> {
        self.playing_animation_window(owner).map(|(id, elapsed, _)| (id, elapsed))
    }

    /// The running animation and its remaining command time, used to blend back to idle.
    pub fn playing_animation_window(&self, owner: ObjectId) -> Option<(i32, f32, f32)> {
        let head = self.current_command(owner)?;
        let cmd = head.borrow();
        match cmd.body {
            Body::Animate { animation, .. } if cmd.status == Status::Running => {
                Some((animation, (cmd.run.total - cmd.run.remaining).max(0.0), cmd.run.remaining))
            }
            _ => None,
        }
    }

    pub fn additive_animation(&self, object: ObjectId) -> Option<i32> {
        self.actions.additive.get(&object).copied()
    }

    pub(crate) fn set_additive_animation(&mut self, object: ObjectId, animation: i32) {
        self.actions.additive.insert(object, animation);
    }

    /// The script facing of `id` in degrees, as `GetFacing` answers it with the default flag (see
    /// [`crate::facing`]), or None if the object is missing.
    pub fn facing_of(&self, id: ObjectId) -> Option<f32> {
        let o = self.object(id)?;
        Some(facing::script_angle_of(o.orientation, true))
    }

    /// Turn `id` to the script facing `degrees`, as `SetFacing` with the default flag does.
    pub fn set_facing(&mut self, id: ObjectId, degrees: f32) {
        if let Some(o) = self.object_mut(id) {
            o.orientation = facing::orientation_of_script_angle(degrees, true);
        }
    }

    /// Turn `id` to face along the horizontal part of `direction`.
    pub fn face_direction(&mut self, id: ObjectId, direction: [f32; 3]) {
        if let Some(o) = self.object_mut(id) {
            o.orientation = facing::orientation_of_direction(direction);
        }
    }

    /// Advance every queue by `dt` seconds. Called from [`World::tick`] after the rules.
    pub(crate) fn tick_actions(&mut self, dt: f32) {
        self.track_disabled();
        self.sync_grabs();
        self.actions.staggered.retain(|_, left| {
            *left -= dt;
            *left > 0.0
        });
        let mut owners: Vec<ObjectId> = self.actions.queues.keys().copied().collect();
        owners.sort_by_key(|id| id.0);
        for owner in owners {
            self.run_queue(owner, dt);
        }
    }

    /// The lock mask of `id`: the OR of the `Flags` of its effects (`rules::effects::LOCK_MOVE`), and move and attack
    /// while a knockback's one-shot plays (the table's knockback flags are 3, the port's stagger is its own timer).
    pub fn lock_mask(&self, id: ObjectId) -> i32 {
        let staggered = if self.actions.staggered.contains_key(&id)
            || self.activity_animation(id).is_some()
            || self.creature_dormant(id)
        {
            crate::rules::effects::LOCK_MOVE | crate::rules::effects::LOCK_ATTACK
        } else {
            0
        };
        self.rules
            .creatures
            .get(&id)
            .map_or(0, |c| c.effects.lock_mask(&self.rules.tables))
            | staggered
    }

    /// Whether a creature is present as a player target. Downed targets remain
    /// eligible for actions such as revival or looting, subject to the action's own rules.
    pub fn creature_can_be_targeted(&self, id: ObjectId) -> bool {
        self.object(id).is_some_and(|o| {
            o.object_type & object_type::CREATURE != 0 && o.active && !o.static_creature
        }) && !self.creature_dormant(id)
            && !self.is_cutscene_hidden(id)
            && self.creature_alpha(id) > 0.0
    }

    /// How opaque `id` is drawn: 0 while a transparency effect (type 10) hides it, 1 otherwise (`EffectSet::alpha`).
    pub fn creature_alpha(&self, id: ObjectId) -> f32 {
        self.rules
            .creatures
            .get(&id)
            .map_or(1.0, |c| c.effects.alpha())
    }

    /// The type of the effect whose pose `id` shows, if an effect holds it (`EffectSet::pose_kind`).
    pub fn disabled_by(&self, id: ObjectId) -> Option<i32> {
        let creature = self.rules.creatures.get(&id)?;
        creature.effects.pose_kind(&self.rules.tables)
    }

    /// The `Animation` row (`anim_base`) the effect type `kind` holds a creature in, 0 for none (effects.gda).
    pub fn effect_pose_animation(&self, kind: i32) -> i32 {
        self.rules.tables.effect(kind).map_or(0, |d| d.animation)
    }

    /// Whether an effect stops `id` acting entirely: it can neither move nor attack (knocked down, stunned, asleep,
    /// paralyzed, feared, grabbed ...). A root or cone-casting lock only the movement (`lock_mask`), a charm only the input.
    pub fn is_disabled(&self, id: ObjectId) -> bool {
        use crate::rules::effects::{LOCK_ATTACK, LOCK_MOVE};
        let full = LOCK_MOVE | LOCK_ATTACK;
        self.lock_mask(id) & full == full
    }

    /// Hold `id`'s commands for the length of `anim_base` row `animation` (an instant knockback's one-shot).
    pub(crate) fn stagger(&mut self, id: ObjectId, animation: i32) {
        let seconds = self.animation_seconds(animation, 1);
        self.actions.staggered.insert(id, seconds);
    }

    /// Announce the creatures a disabling effect newly holds or has let go, as animation events for the view (it falls
    /// and gets up). Read from the effect lists once a tick, so an effect applied by a script, restored by a load or
    /// ended by its time or a dispel all show the same way.
    fn track_disabled(&mut self) {
        let mut now = HashMap::default();
        for (&id, creature) in &self.rules.creatures {
            if self.is_dead(id) {
                continue;
            }
            let pose = if self.creature_dormant(id) {
                let kind = crate::rules::effects::SIMULATE_DEATH;
                Some((kind, self.effect_pose_animation(kind)))
            } else {
                creature.effects.pose(&self.rules.tables)
            };
            if let Some(pose) = pose {
                now.insert(id, pose);
            }
        }
        if now == self.actions.disabled {
            return;
        }
        let before = std::mem::take(&mut self.actions.disabled);
        let sorted = |map: &HashMap<ObjectId, (i32, i32)>| {
            let mut v: Vec<_> = map.iter().map(|(&id, &pose)| (id, pose)).collect();
            v.sort_by_key(|(id, _)| id.0);
            v
        };
        for (id, pose @ (kind, _)) in sorted(&before) {
            if now.get(&id) != Some(&pose) {
                if kind == crate::rules::effects::SIMULATE_DEATH && !self.is_down(id) {
                    // The matching humanoid recovery is anim_base 263 (diegetup).
                    // The same clock that drives the rising pose holds its commands.
                    self.start_activity_animation(id, 263, 0);
                }
                self.push_anim_event(crate::animation::AnimEvent::Recovered { who: id, kind });
            }
        }
        for (id, pose @ (kind, animation)) in sorted(&now) {
            if before.get(&id) != Some(&pose) {
                self.push_anim_event(crate::animation::AnimEvent::Disabled {
                    who: id,
                    kind,
                    animation,
                });
            }
        }
        self.actions.disabled = now;
    }

    fn run_queue(&mut self, owner: ObjectId, dt: f32) {
        if !self.contains(owner) {
            self.actions.queues.remove(&owner);
            return;
        }
        // Pass 772, cast interruption (GUESSED: the exe's rule is unread; `AutoCancel` is 0 on every ability row): a cast
        // under way ends, with no impact, when a stun, knockdown, sleep or the like takes the caster or when its hostile
        // target dies; the cost is paid and the cooldown runs, as the cast script did them at the start.
        if self.cast_interrupted(owner) {
            if let Some(head) = self.current_command(owner) {
                self.finish(owner, &head, -1);
            }
            return;
        }
        // A dead owner keeps its queue, unrun; so does one a knockdown, stun or sleep holds.
        if self.is_down(owner) || self.is_disabled(owner) {
            return;
        }
        // A cutscene's actors run no commands until it ends (see `hold_commands_for_cutscene`).
        if self.game.cutscene_held.contains(&owner) {
            return;
        }
        let mut budget = dt;
        for _ in 0..MAX_COMMANDS_PER_TICK {
            let Some(head) = self.current_command(owner) else {
                break;
            };
            match self.advance(owner, &head, budget) {
                Step::Running => break,
                Step::Finished { used, result } => {
                    budget = (budget - used).max(0.0);
                    self.finish(owner, &head, result);
                }
            }
        }
        if self
            .actions
            .queues
            .get(&owner)
            .is_some_and(|q| q.is_empty())
        {
            self.actions.queues.remove(&owner);
        }
    }

    /// Run the head command for at most `budget` seconds. The run state is taken out of the
    /// command while it runs, so a script that a step fires can read the command.
    fn advance(&mut self, owner: ObjectId, handle: &Handle, budget: f32) -> Step {
        let (body, mut run) = {
            let mut cmd = handle.borrow_mut();
            if cmd.status == Status::Pending {
                cmd.status = Status::Running;
                cmd.run = Run::default();
                // A directed move is running while the native controller requests
                // its route. Locomotion begins on a subsequent update.
                if cmd.arrival_direction.is_some() {
                    return Step::Running;
                }
            }
            (cmd.body.clone(), std::mem::take(&mut cmd.run))
        };
        let step = self.step(owner, &body, &mut run, budget, handle);
        handle.borrow_mut().run = run;
        step
    }

    fn step(
        &mut self,
        owner: ObjectId,
        body: &Body,
        run: &mut Run,
        budget: f32,
        handle: &Handle,
    ) -> Step {
        match body {
            Body::Walk {
                goals,
                fast,
                straight,
            } => {
                // Pass 739: Move Away (16, 17) respects a hold as Attack and Use Ability do (`RespectHoldPosition` 1; GUESSED
                // from the table, the exe's refusal 0x7a2ae0 also reads a command field and a global byte not traced): a
                // held follower the scripts tell to back off stays where it stands and the order ends -9.
                if goals.iter().any(|g| matches!(g, Goal::Away { .. }))
                    && self.is_held(owner)
                    && self.command_respects_hold(CommandType::MoveAwayFromObject as i32)
                {
                    return Step::Finished {
                        used: 0.0,
                        result: -9,
                    };
                }
                let arrival_direction = handle.borrow().arrival_direction;
                if run.phase == 1 {
                    if let Some(direction) = arrival_direction {
                        if !self.turn_on_arrival(owner, direction, budget) {
                            return Step::Running;
                        }
                    }
                    // The original advances from the turn to the next queued command on
                    // a subsequent update, without sharing the turn's frame time.
                    return Step::Finished {
                        used: budget,
                        result: 1,
                    };
                }
                match self.walk(owner, run, goals, *fast, *straight, budget) {
                    Walk::Moving => Step::Running,
                    Walk::Arrived { used } => {
                        if arrival_direction.is_some() {
                            run.phase = 1;
                            return Step::Running;
                        }
                        // A walker that reaches a waypoint it was sent to: REACHED_WAYPOINT (79) to it, the waypoint as
                        // creator (pass 751). `creature_core`'s ambient state handles it; the native ambient code runs too.
                        // GUESSED: the exe's sender is not read.
                        let waypoint = goals.iter().find_map(|goal| match goal {
                            Goal::Object { target, .. }
                                if self.object(*target).is_some_and(|o| {
                                    o.object_type & object_type::WAYPOINT != 0
                                }) =>
                            {
                                Some(*target)
                            }
                            _ => None,
                        });
                        if let Some(waypoint) = waypoint {
                            self.fire(owner, EventType::REACHED_WAYPOINT, waypoint);
                        }
                        Step::Finished { used, result: 1 }
                    }
                    Walk::Failed { used } => {
                        if !handle.borrow().silent_walk_failure {
                            self.report_failed_walk(owner, run);
                        }
                        Step::Finished { used, result: 0 }
                    }
                }
            }
            Body::Attack { target } => self.attack_step(owner, *target, run, budget),
            Body::Use { target } => {
                let goal = [Goal::Object {
                    target: *target,
                    range: USE_RANGE,
                }];
                match self.walk(owner, run, &goal, true, false, budget) {
                    Walk::Moving => Step::Running,
                    Walk::Failed { used } => Step::Finished { used, result: 0 },
                    Walk::Arrived { used } => {
                        let corpse = self.object(*target).is_some_and(|o| {
                            o.object_type & object_type::CREATURE != 0 && self.is_dead(*target)
                        });
                        if corpse {
                            let bag = (self.is_lootable(*target) && self.party_members().contains(&owner))
                                .then(|| self.spawn_body_bag(*target, false))
                                .flatten();
                            if let Some(bag) = bag {
                                self.game.requests.push(crate::game_state::Request {
                                    routine: "OpenInventory",
                                    args: vec![Variable::Object(owner), Variable::Object(bag), Variable::Int(0)],
                                });
                            }
                            return Step::Finished { used, result: i32::from(bag.is_some()) };
                        }
                        self.stock_on_first_use(*target);
                        // The script supplies the interaction in command integer 0.
                        // A pointer click has no explicit action and uses the current state.
                        let requested = handle.borrow().ints.get(&0).copied();
                        self.begin_requested_placeable_use(*target, requested);
                        let disarming = self.game.int(*target, PLACEABLE_ACTION) == action::DISARM;
                        let was_locked = self.is_locked(*target);
                        self.fire(*target, EventType::USE, owner);
                        // A locked placeable that the use did not open: LOCKED (22) and FAIL_TO_OPEN (13) to it (pass
                        // 773; the cores' cases only log). GUESSED: the exe's senders are not read.
                        if was_locked && self.is_locked(*target) {
                            self.fire(*target, EventType::LOCKED, owner);
                            self.fire(*target, EventType::FAIL_TO_OPEN, owner);
                            // the locked rattle: the row's `Locked` sound, else its pick-lock failure (GUESSED)
                            crate::script::funcs_query::play_placeable_sound(
                                self,
                                *target,
                                &["Locked", "PickLockFailure"],
                            );
                        }
                        if disarming {
                            self.finish_disarm(*target, owner);
                        }
                        Step::Finished { used, result: 1 }
                    }
                }
            }
            Body::Wait { seconds } => timer(run, *seconds, budget),
            Body::Animate { seconds, .. } => timer(run, *seconds, budget),
            // The captured Warden in the Fort Drakon cell (passes 177, 705): the wake talk's script sets the hero's follower state
            // to 3 (`SetFollowerState(hero, 3)`, a deselect that keeps the hero in the party vector) and then jumps the whole party
            // to the front door; the exe leaves the hero in the cell. How its executor refuses the hero is not decoded (a lead:
            // the deselect writes the creature's word at +0x240 to 1). Pass 734, GUESSED: a jump for the hero in follower state 3
            // is refused.
            Body::Jump { .. }
                if self.hero() == Some(owner) && self.game.int(owner, "FollowerState") == 3 =>
            {
                Step::Finished {
                    used: 0.0,
                    result: 0,
                }
            }
            Body::Jump { goal } => {
                let point = self
                    .object(owner)
                    .map(|o| o.position)
                    .and_then(|me| self.goal_point(me, goal));
                match point {
                    Some(point) => {
                        self.place(owner, point);
                        Step::Finished {
                            used: 0.0,
                            result: 1,
                        }
                    }
                    None => Step::Finished {
                        used: 0.0,
                        result: 0,
                    },
                }
            }
            Body::Equip { item, slot } => {
                let equipped = self.equip_carried_item(owner, *item, (*slot).max(0) as u32);
                if equipped {
                    self.make_ammunition(owner, *item);
                }
                Step::Finished {
                    used: 0.0,
                    result: equipped as i32,
                }
            }
            Body::Unequip { item } => Step::Finished {
                used: 0.0,
                result: self.unequip_item_of(owner, *item) as i32,
            },
            // Only CommandDeathBlow makes a Kill body
            Body::Kill { target } => Step::Finished {
                used: 0.0,
                result: {
                    let variant = handle.borrow().ints.get(&0).copied().unwrap_or(0);
                    self.deathblow(*target, owner, variant) as i32
                },
            },
            Body::Converse { listener, .. } if !self.contains(*listener) => Step::Finished {
                used: 0.0,
                result: 0,
            },
            Body::Converse { listener, resref } => {
                self.script.state.conversations.push(ConversationRequest {
                    speaker: owner,
                    listener: *listener,
                    resref: resref.clone(),
                });
                Step::Finished {
                    used: 0.0,
                    result: 1,
                }
            }
            Body::Turn { degrees } => {
                if let Some(facing) = self.facing_of(owner) {
                    self.set_facing(owner, facing + degrees);
                }
                Step::Finished {
                    used: 0.0,
                    result: 1,
                }
            }
            Body::Ability(usage) => self.ability_step(owner, *usage, run, budget),
            Body::WeaponSet { set } => Step::Finished {
                used: 0.0,
                result: self.switch_weapon_set(owner, *set) as i32,
            },
            Body::Draw { drawn } => {
                self.set_weapons_unsheathed(owner, *drawn);
                Step::Finished {
                    used: 0.0,
                    result: 1,
                }
            }
        }
    }

    /// MoveToLocation's facing subaction 42. The original considers the subaction complete
    /// at an angular error of one degree (0x7a51f0). Its motion step at 0xa63b20 turns by at
    /// most 180 degrees times the frame time divided by `0.4 - 0.28 * |error| / 180`.
    fn turn_on_arrival(&mut self, owner: ObjectId, direction: Vec3, seconds: f32) -> bool {
        let Some(object) = self.object_mut(owner) else {
            return true;
        };
        let heading = facing::script_angle_of(object.orientation, false);
        let target = facing::script_angle(direction, false);
        let error = (target - heading + 180.0).rem_euclid(360.0) - 180.0;
        if error.abs() <= 1.0 {
            object.orientation = facing::orientation_of_direction(direction);
            return true;
        }
        let limit = 180.0 * seconds / (0.4 - 0.28 * error.abs() / 180.0);
        let applied = error.clamp(-limit, limit);
        object.orientation = facing::orientation_of_script_angle(heading + applied, false);
        false
    }

    /// An ability command: walk into reach of the target, ask the scripts (COMMAND_PENDING),
    /// start the cast, and fire the impact after [`crate::abilities::IMPACT_DELAY`].
    fn ability_step(
        &mut self,
        owner: ObjectId,
        usage: crate::abilities::AbilityUse,
        run: &mut Run,
        budget: f32,
    ) -> Step {
        // The item is shared by reference until ability_core consumes it at impact. Another
        // party member may have used the last one while this order was queued or casting.
        let source = self
            .running_command(owner)
            .and_then(|c| c.borrow().objects.get(&1).copied());
        if run.phase < 3
            && source.is_some_and(|item| item != ObjectId::INVALID && !self.contains(item))
        {
            return Step::Finished {
                used: 0.0,
                result: 0,
            };
        }
        let mut used = 0.0;
        let targeted = self.contains(usage.target) && usage.target != owner;
        if run.phase == 0 {
            let reach = self.ability_reach(usage.ability);
            let goal = if targeted {
                Some(Goal::Object {
                    target: usage.target,
                    range: reach,
                })
            } else {
                usage.location.map(|point| Goal::PointInRange {
                    point,
                    range: reach,
                })
            };
            if let Some(goal) = goal {
                // Pass 732: a held follower does not walk for an ability (Use Ability's `RespectHoldPosition` is 1, as the
                // Attack's): it casts from where it stands when the target is in reach, else the order ends (-9, as the held
                // attack's). The exe's refusal (0x7a2ae0) also turns on a command field and a global byte that are not traced.
                let Some(me) = self.object(owner).map(|o| o.position) else {
                    return Step::Finished { used, result: -9 };
                };
                if !self.in_use_range(me, &goal) {
                    if self.is_held(owner)
                        && self.command_respects_hold(CommandType::UseAbility as i32)
                    {
                        return Step::Finished { used, result: -9 };
                    }
                    match self.walk(owner, run, &[goal], true, false, budget) {
                        Walk::Moving => return Step::Running,
                        Walk::Failed { used } => return Step::Finished { used, result: 0 },
                        Walk::Arrived { used: walked } => used = walked,
                    }
                }
            }
            run.phase = 1;
            // The caster turns to the target (or the ground point) before the cast: an area ability's cone is aimed along
            // its facing (`spell_cone` takes `GetLocation(caster)`). The turn is the port's, the exe's not read (pass 595)
            if let Some(at) = self.ability_aim(&usage) {
                if let Some(from) = self.object(owner).map(|o| o.position) {
                    self.face_direction(owner, [at[0] - from[0], at[1] - from[1], 0.0]);
                }
            }
            match self.ability_begin(owner, &usage) {
                Some(1) => {}
                Some(result) => return Step::Finished { used, result },
                None => return Step::Finished { used, result: 0 },
            }
            // After the native target check, 0x7441f8 leaves a self-cast alone. A ground cast
            // writes OBJECT_INVALID and an object cast replaces the combat record's target.
            if usage.target != owner {
                if usage.target == ObjectId::INVALID {
                    self.clear_attack_target_record(owner);
                } else {
                    self.set_attack_target_record(owner, usage.target);
                }
            }
            let delay = self.cast_delay(usage.ability);
            let timing = self.ability_resolution(owner, usage.ability, delay);
            run.remaining = timing.command_time;
            run.ability_event_remaining = run.remaining - timing.event_time;
            run.phase = if timing.projectile { 1 } else { 2 };
            let conjure = self.ability_cast(owner, &usage, delay.max(timing.event_time));
            run.ability_conjure_remaining = run.remaining - conjure;
        }
        let spent = run.remaining.min((budget - used).max(0.0));
        run.remaining -= spent;
        used += spent;
        if run.phase == 1 && run.remaining <= run.ability_event_remaining {
            run.phase = if self.ability_launch(owner, &usage) {
                3
            } else {
                run.ability_event_remaining = 0.0;
                2
            };
        }
        if run.phase == 2 && run.remaining <= run.ability_event_remaining {
            self.ability_impact(owner, &usage);
            run.phase = 3;
        }
        if run.remaining > 0.0 {
            return Step::Running;
        }
        // 0x746d18 checks the per-frame IsInParty/non-party-follower flag (+0xc95)
        // and combat state == 1 before the command completion.
        let combat = self
            .rules
            .creatures
            .get(&owner)
            .is_some_and(|c| c.combat_state == 1);
        if !combat
            && (self.party_members().contains(&owner)
                || self.game.int(owner, "NonPartyFollower") == 1)
        {
            self.clear_attack_target_record(owner);
        }
        Step::Finished { used, result: 1 }
    }

    /// Where an ability is aimed: its target creature's position, else its ground point.
    fn ability_aim(&self, usage: &crate::abilities::AbilityUse) -> Option<Vec3> {
        self.object(usage.target)
            .map(|o| o.position)
            .or(usage.location)
    }

    /// The distance `owner` attacks from with a ranged main-hand weapon, or None for a melee weapon (no weapon,
    /// or a `Range` of zero in `bitm_base`). Hand 1 is the main hand (see `Rules::weapon_item`).
    pub(crate) fn ranged_reach(&self, owner: ObjectId) -> Option<f32> {
        self.rules
            .weapon_base(owner, 1)
            .map(|base| base.range)
            .filter(|&range| range > 0.0)
    }

    /// Whether the command type `command` respects a hold: the `RespectHoldPosition` of its `commands` row (the install has
    /// it 1 for Attack 1, Random Walk 5, Move Away 16 and 17, Examine 19, the three Move To 20 to 22 and Use Ability 25).
    /// A missing table or row reads as respecting it, the install's value for the two the port runs (Attack, Use Ability).
    fn command_respects_hold(&mut self, command: i32) -> bool {
        let Some(table) = self.twoda("commands") else {
            return true;
        };
        let Some(row) = table.find_row("ID", &command.to_string()) else {
            return true;
        };
        row.int("RespectHoldPosition") != 0
    }

    /// Whether the Attack command respects a hold (see [`World::command_respects_hold`]).
    fn attack_respects_hold(&mut self) -> bool {
        self.command_respects_hold(1)
    }

    /// Whether `target` is within melee reach of `owner` from where it stands: the distance between the centres is
    /// less than [`MELEE_REACH`] plus both body radii (exe 0x6a8380; the body radius is the appearance's `PerSpace`,
    /// the port's stand-in for the exe's vcall +0x9c).
    /// The result of an attack that `start_attack` refused: -8 for a down attacker (the exe's 0x7a3190 turns a 0 into
    /// -8 for one), else -3 (a missing creature, the exe's 0x7a99b0 return).
    fn refused_attack(&self, owner: ObjectId) -> i32 {
        if self.is_down(owner) {
            -8
        } else {
            -3
        }
    }

    fn in_melee_reach(&mut self, owner: ObjectId, target: ObjectId) -> bool {
        let (Some(a), Some(t)) = (
            self.object(owner).map(|o| o.position),
            self.object(target).map(|o| o.position),
        ) else {
            return false;
        };
        let reach = MELEE_REACH + self.body_radius(owner) + self.body_radius(target);
        dist2(a, t) < reach
    }

    /// One step of the walk to the attacker's slot on the target's melee ring (see `crate::melee`), or to the
    /// waiting point outside the ring when every run of slots is held.
    fn approach_slot(
        &mut self,
        owner: ObjectId,
        target: ObjectId,
        run: &mut Run,
        budget: f32,
    ) -> Approach {
        let Some(place) = self.melee_place(owner, target) else {
            return Approach::Failed { used: 0.0 };
        };
        let point = place.point();
        if run
            .melee_point
            .is_none_or(|old| dist2(old, point) > MELEE_REPLAN_DISTANCE)
        {
            run.melee_point = Some(point);
            run.goal = 0;
            run.path.clear();
            run.next = 0;
            run.replans = 0;
            run.partial = false;
            run.avoid.clear();
        }
        run.melee_target = Some(target);
        let goal = [Goal::Point(point)];
        let used = match self.walk(owner, run, &goal, true, false, budget) {
            Walk::Moving => return Approach::Moving,
            Walk::Failed { used } => return Approach::Failed { used },
            Walk::Arrived { used } => used,
        };
        if matches!(place, crate::melee::Place::Wait(_)) {
            run.goal = 0;
            run.path.clear();
            run.melee_point = None;
            return Approach::Waiting { used };
        }
        Approach::Arrived { used }
    }

    fn attack_step(
        &mut self,
        owner: ObjectId,
        target: ObjectId,
        run: &mut Run,
        budget: f32,
    ) -> Step {
        // Only the approach and the first swing need a live target. Once the swing is out, the
        // target may die from it, and the attack still finishes.
        let mut used = 0.0;
        // The attack command (0x7a87c0) returns -8 under lock bit 2 (a fully held creature never gets here).
        if !run.swung && self.lock_mask(owner) & crate::rules::effects::LOCK_ATTACK != 0 {
            return Step::Finished { used, result: -8 };
        }
        // Pass 772, the exe's other gates of the attack command (0x7a87c0): -7 for an invalid target (here the attacker
        // itself). Left out: the 60.0 gate (a height or length of `0x4ee5a0`, not decoded; the port's ranged weapons reach
        // 45 m at most and the walk to them must not be refused), the line test `0x67c750` (-1 without a line; refusing
        // would leave an archer behind a wall standing still where the AI's own repositioning is not ported), the -5 walk
        // test and the 30 degree turn.
        if !run.swung && target == owner {
            return Step::Finished { used, result: -7 };
        }
        // Result codes follow the exe's attack command (0x7a9130 and 0x7a99b0): 0 is not a finish, -3 a missing or
        // unattackable object, -8 a down attacker (0x7a3190), -9 a walk that failed.
        if !run.swung && (!self.contains(target) || self.is_down(target)) {
            return Step::Finished { used, result: -3 };
        }
        // The command's start handler (0x742fd0) stores the target in the combat record for a valid object
        self.set_attack_target_record(owner, target);
        // A swing still in flight (the attacker's last one, which tick_rules resolves and clears) holds the attacker:
        // the order waits for it rather than ending as a failed approach. start_attack refuses a busy attacker, and the
        // refusal read as "no route" (pass 353: autofight ordered the next darkspawn at once, and the hero's first
        // swing was still out). A down attacker is refused below, as before.
        if !run.swung
            && !self.is_down(owner)
            && self
                .rules
                .creatures
                .get(&owner)
                .is_some_and(|c| c.action.is_some())
        {
            return Step::Running;
        }
        // A held follower whose attack respects the hold does not walk: it shoots or swings from where it stands, and a
        // target out of its reach ends the order (-9). The hold's flag is the Attack row's `RespectHoldPosition`
        // (see `attack_respects_hold`). Pass 638: the exe reads that column in 0x7420f0 (hash 0x60ba01ed at 0x7420fb, 2da
        // 0x5e) for the command's type, called only by 0x7a2ae0. 0x7a3190 and 0x7a8c20 turn its 1 into the result -8
        // (the command refused) when the creature is not down, the command's field +0x10 is 0 and a global byte
        // (`[[game+0xd0]+0x58]+0xc`, read by 0x6a2cc0 and 0x838210; GUESSED to be the hold) is set. So the exe may refuse
        // a held attack outright (-8) where the port lets it swing in reach and ends it with -9 out of reach: not
        // changed, the field +0x10, the byte's writer and the in-reach case are not traced. The `HoldPositions` option
        // (0x63a3c0) is only the config writer's `name:value` string, not a reader.
        let held = self.is_held(owner) && self.attack_respects_hold();
        // A ranged weapon (the bows, the mage's staff) attacks from its own range: the attacker walks until the
        // target is within it, and takes no melee slot. Its shot is not a flight here (no projectile, no ammo).
        if let (0, Some(range)) = (run.phase, self.ranged_reach(owner)) {
            let goal = [Goal::Object { target, range }];
            if held {
                let Some(me) = self.object(owner).map(|o| o.position) else {
                    return Step::Finished { used, result: -9 };
                };
                if !self.in_use_range(me, &goal[0]) {
                    return Step::Finished { used, result: -9 };
                }
                run.phase = 1;
            } else {
                match self.walk(owner, run, &goal, true, false, budget) {
                    Walk::Moving => return Step::Running,
                    Walk::Failed { used: walked } => {
                        return Step::Finished {
                            used: walked,
                            result: -9,
                        };
                    }
                    Walk::Arrived { used: walked } => {
                        used = walked;
                        run.phase = 1;
                    }
                }
            }
        }
        if run.phase == 0 {
            // exe 0x6a8380: the swing is armed as soon as the target is within reach from where the attacker
            // stands, whether or not it is on its slot. The attacker goes on walking to its slot while the swing
            // runs (0x7a9130 moves on after arming it with 0x7a3400), and the command ends when both are done.
            if !run.swung && self.in_melee_reach(owner, target) {
                if !self.start_attack(owner, target) {
                    return Step::Finished {
                        used,
                        result: self.refused_attack(owner),
                    };
                }
                run.swung = true;
            }
            if held {
                // Out of reach and held: no walk to a slot, so the order ends without a swing (a swing already out
                // runs on below).
                if !run.swung {
                    return Step::Finished { used, result: -9 };
                }
            } else {
                match self.approach_slot(owner, target, run, budget) {
                    Approach::Moving => return Step::Running,
                    Approach::Arrived { used: walked } => used = walked,
                    Approach::Waiting { used: walked } => {
                        used = walked;
                        // Every slot is held: wait outside the ring and ask again, unless the swing is already out
                        if !run.swung {
                            return Step::Running;
                        }
                    }
                    Approach::Failed { used: walked } => {
                        used = walked;
                        if !run.swung {
                            return Step::Finished { used, result: -9 };
                        }
                    }
                }
            }
            run.phase = 1;
        }
        if !run.swung {
            if !self.start_attack(owner, target) {
                return Step::Finished {
                    used,
                    result: self.refused_attack(owner),
                };
            }
            run.swung = true;
        }
        // The swing resolves in tick_rules, which clears the creature's action.
        if self
            .rules
            .creatures
            .get(&owner)
            .is_some_and(|c| c.action.is_some())
        {
            return Step::Running;
        }
        Step::Finished { used, result: 1 }
    }

    fn finish(&mut self, owner: ObjectId, handle: &Handle, result: i32) {
        {
            let mut cmd = handle.borrow_mut();
            cmd.status = Status::Done;
            cmd.result = result;
        }
        if let Some(queue) = self.actions.queues.get_mut(&owner) {
            queue.retain(|c| !Rc::ptr_eq(c, handle));
        }
        self.actions.previous.insert(owner, handle.clone());
        self.melee_release(owner);
        if std::env::var_os("DAO_CMD_LOG").is_some() {
            eprintln!(
                "[cmd] done {owner:?} result {result} {:?}",
                handle.borrow().body
            );
        }
        // `rules_core`'s COMMAND_COMPLETE case reads integer 0 and returns at once when it is 0
        // (0x188B), and runs the ability end for 25 (0x18AD): integer 0 is the command type, as
        // it is in COMMAND_PENDING. Without it the ambient system never got past its first
        // command. Integer 1 is the result (unverified), integer 2 stays 0.
        let (ty, result, used) = {
            let cmd = handle.borrow();
            let used = match cmd.body {
                Body::Use { target } if cmd.player_issued && cmd.result == 1 => Some(target),
                _ => None,
            };
            (cmd.ty as i32, cmd.result, used)
        };
        if let Some(target) = used {
            self.task_complete_bark(owner, target);
        }
        let mut ev = Event::new(EventType::COMMAND_COMPLETE, owner, owner);
        ev.set_int(0, ty);
        ev.set_int(1, result);
        self.signal_event(ev, None);
    }

    /// Walk `id` through `goals`, for at most `budget` seconds. A walk that fails is explained in the
    /// `DAO_ROUTE_LOG` log (see [`World::log_walk_failure`]).
    fn walk(
        &mut self,
        id: ObjectId,
        run: &mut Run,
        goals: &[Goal],
        fast: bool,
        straight: bool,
        budget: f32,
    ) -> Walk {
        // The exe's move command (0x7aa560) returns -8 under lock bit 0 (root, cone-casting, grease): the walk fails at
        // once, so an attack that must close in ends -9 as it does for a blocked route.
        if self.lock_mask(id) & crate::rules::effects::LOCK_MOVE != 0 {
            return Walk::Failed { used: 0.0 };
        }
        let result = self.walk_inner(id, run, goals, fast, straight, budget);
        if matches!(result, Walk::Failed { .. }) && std::env::var_os("DAO_ROUTE_LOG").is_some() {
            self.log_walk_failure(id, run, goals);
        }
        result
    }

    /// The movement speeds of `id`'s appearance row (see [`Speeds`]); None when the table or the row is missing (the
    /// bare test worlds), where the walk keeps the port's constants.
    pub fn appearance_speeds(&mut self, id: ObjectId) -> Option<Speeds> {
        let appearance = crate::script::funcs_state::appearance_of(self, id);
        if let Some(&known) = self.actions.speeds.get(&appearance) {
            return known;
        }
        let rm = self.resources.clone();
        let speeds = crate::script::funcs_m2da::sheet_in(&mut self.script.twodas, &rm, 2, "")
            .and_then(|table| {
                let row = table.find_row("ID", &appearance.to_string())?;
                Some(Speeds {
                    walk: row.float("Game_WalkSpeed"),
                    run: row.float("Game_RunSpeed"),
                    combat: row.float("Game_CbtSpeed"),
                    strafe: row.float("Game_CbtStrFSpeed"),
                })
            });
        self.actions.speeds.insert(appearance, speeds);
        speeds
    }

    fn walk_inner(
        &mut self,
        id: ObjectId,
        run: &mut Run,
        goals: &[Goal],
        fast: bool,
        straight: bool,
        budget: f32,
    ) -> Walk {
        self.ensure_navmesh();
        // A movement-speed effect scales the pace (the stealth skill's 0.6, `rules::effects::MOVEMENT_SPEED`).
        let factor = self
            .rules
            .creatures
            .get(&id)
            .map_or(1.0, |c| c.effects.speed_factor());
        let stance = self.is_in_combat(id);
        let strafing = stance
            && run.melee_point.is_some()
            && self
                .object(id)
                .zip(run.melee_point)
                .is_some_and(|(o, p)| dist2(o.position, p) < STRAFE_REACH);
        let row = self.appearance_speeds(id);
        let target_pace = factor
            * row.map_or(if fast { RUN_SPEED } else { WALK_SPEED }, |speeds| {
                if strafing && speeds.strafe > 0.0 {
                    speeds.strafe
                } else {
                    speeds.of_move(fast, stance)
                }
            });
        // The pace eases towards the target (0xa635d0) from where the creature's last step left it
        let now = self.now().as_secs_f32();
        let current = match self.actions.pace.get(&id) {
            Some(&(pace, at)) if now - at <= PACE_KEEP + budget => pace,
            _ => 0.0,
        };
        // Only a creature with an appearance row eases (the bare test worlds keep their constant pace)
        let speed = if row.is_some() && !stance && self.party().contains(&id) {
            let (average, end_pace) = eased_pace(current, target_pace, budget.max(0.0));
            self.actions.pace.insert(id, (end_pace, now));
            average.max(0.05 * target_pace)
        } else {
            target_pace
        };
        let mut left = budget.max(0.0);
        let mut used = 0.0;
        run.calls += 1;
        if run.calls.is_multiple_of(30) && std::env::var_os("DAO_WALK_LOG").is_some() {
            let door_states: Vec<(ObjectId, Option<i32>)> = run
                .door_uses
                .iter()
                .map(|&d| (d, self.object(d).and_then(|o| o.overrides.placeable_state)))
                .collect();
            eprintln!(
                "[walk] call {} goal {}/{} me {:?} wait {:.2} path {} next {} partial {} replans {} avoid {} door uses {:?}",
                run.calls,
                run.goal,
                goals.len(),
                self.object(id).map(|o| o.position),
                run.wait,
                run.path.len(),
                run.next,
                run.partial,
                run.replans,
                run.avoid.len(),
                door_states
            );
        }
        for _ in 0..MAX_WALK_STEPS {
            let Some(me) = self.object(id).map(|o| o.position) else {
                return Walk::Failed { used };
            };
            let Some(goal) = goals.get(run.goal) else {
                return Walk::Arrived { used };
            };
            if matches!(*goal, Goal::Object { target, .. } if self.object(target).is_none()) {
                return Walk::Failed { used };
            }
            if self.in_use_range(me, goal) {
                next_goal(run);
                continue;
            }
            if run.wait > 0.0 {
                let spent = run.wait.min(left.max(0.0));
                run.wait -= spent;
                used += spent;
                left -= spent;
                if run.wait > 0.0 {
                    return Walk::Moving;
                }
            }
            if run.path.is_empty() {
                self.refresh_door_routing();
                let Some(point) = self.goal_point(me, goal) else {
                    return Walk::Failed { used };
                };
                if dist2(me, point) <= ARRIVE_DISTANCE {
                    next_goal(run);
                    continue;
                }
                // A walker in combat goes into the crowd by definition (a melee approach ends inside the ring of
                // its target, among the other fighters), so only the walks outside combat keep clear of creatures.
                let in_combat = self
                    .rules
                    .creatures
                    .get(&id)
                    .is_some_and(|c| c.combat_state != 0);
                let crowd = if straight || in_combat {
                    Vec::new()
                } else {
                    self.crowd_around(id, goal, run.melee_target, me, point)
                };
                let area = self.current_area();
                let navmesh = self.actions.navmesh_for(area);
                let Some(route) = crate::profile::time("walk plan", || {
                    plan(navmesh, me, point, straight, &run.avoid, &crowd)
                }) else {
                    // A creature that stands off the NAVI grid cannot plan a walk ("the planner found no cell to start from"): the
                    // Dead Trenches' wave genlock (`genlock_sbow_mace`, team 76) is placed at (28.8, -71.0, -116.4), far under the
                    // floor, and when its team is activated and sent to `orz550wp_wave_moveto` it never walked, so team 78 never
                    // emptied. Pass 734, GUESSED: a creature of no party that cannot start is put at the goal (the original's
                    // creatures fall to the floor under physics, which the port does not model for a placed creature).
                    if !straight && !self.party().contains(&id) {
                        self.place(id, point);
                        next_goal(run);
                        continue;
                    }
                    return Walk::Failed { used };
                };
                run.path = route.points;
                run.next = 1;
                run.partial = !route.reached;
                if run.path.len() < 2 {
                    if run.partial
                        && !self.in_use_range(me, goal)
                        && !self.stands_at_snapped_goal(me, point)
                    {
                        return Walk::Failed { used };
                    }
                    next_goal(run);
                    continue;
                }
            }
            if left <= 0.0 {
                return Walk::Moving;
            }

            // A key walk (a party member's straight walk) cannot go through another creature: the exe has no
            // direct movement of the party, so this is the port's rule for it, with the exe's body radius.
            let bodies = if straight && self.party().contains(&id) {
                self.bodies_in_the_way(id, me)
            } else {
                Vec::new()
            };
            let area = self.current_area();
            let Some(object) = self.objects.get_mut(id) else {
                return Walk::Failed { used };
            };
            let nav = self.actions.navmesh_for(area);
            let advanced = crate::profile::time("walk advance", || {
                advance_along(object, nav, &run.path, &mut run.next, speed * left, &bodies)
            });
            match advanced {
                Follow::Moved { distance } => {
                    let time = distance / speed;
                    used += time;
                    left -= time;
                    if run.next >= run.path.len() {
                        // A route that stops short of its goal ends the walk as a failure, unless
                        // the goal is an object and the route ends within range of it: a placeable
                        // with a solid footprint (a raised entrance, a chest) is used from the
                        // nearest cell the walker can stand on.
                        if run.partial
                            && !self.end_in_use_range(id, goal)
                            && !self.goal_point(run.path[0], goal).is_some_and(|point| {
                                self.stands_at_snapped_goal(run.path[run.path.len() - 1], point)
                            })
                        {
                            return Walk::Failed { used };
                        }
                        next_goal(run);
                    }
                }
                Follow::Blocked { moved, cell } => {
                    let time = moved / speed;
                    used += time;
                    left -= time;
                    // A closed door on the route is used, and the walk goes on through it.
                    let door = cell.and_then(|c| {
                        self.actions
                            .navmesh_for(self.current_area())
                            .and_then(|nav| nav.door_at(c))
                    });
                    // Only the party uses a door on its way: an NPC's route goes round it.
                    if let Some(door) = door.filter(|_| self.party().contains(&id)) {
                        // The walker is stopped by the door: BLOCKED (10) to it, the door as creator (pass 751; the
                        // cores' case only logs). GUESSED: the exe's sender is not read.
                        self.fire(id, EventType::BLOCKED, door);
                        let uses = run.door_uses.iter().filter(|&&d| d == door).count();
                        let openable = self.door_openable(door);
                        if std::env::var_os("DAO_WALK_LOG").is_some() {
                            eprintln!(
                                "[walk] blocked at {cell:?} by door {door:?} state {:?} openable {openable} uses {uses} replans {}",
                                self.object(door).and_then(|o| o.overrides.placeable_state),
                                run.replans
                            );
                        }
                        if uses < MAX_DOOR_USES && openable {
                            run.door_uses.push(door);
                            run.path.clear();
                            run.wait = DOOR_WAIT;
                            self.stock_on_first_use(door);
                            self.begin_placeable_use(door);
                            self.fire(door, EventType::USE, id);
                            continue;
                        }
                    }
                    // Keep the cell that stopped the walk out of the next route, so the replan
                    // goes another way rather than the same one.
                    if let Some(cell) = cell {
                        if !run.avoid.contains(&cell) {
                            run.avoid.push(cell);
                        }
                    }
                    run.path.clear();
                    run.replans += 1;
                    if run.replans > MAX_REPLANS {
                        return Walk::Failed { used };
                    }
                }
            }
        }
        Walk::Failed { used }
    }

    /// The creatures a route from `from` to `to` should keep clear of: every living creature near either end except
    /// the walker, the creature the goal names (a walker may stand beside what it walks to) and ghosts. The exe
    /// stamps each creature into the NAVI grid it plans over (exe 0xa469c0), so the route pays to cross one (see
    /// [`CreatureFootprint`]); the walker unstamps itself and its target before it plans (0x73ea80, 0xa627d0).
    fn crowd_around(
        &mut self,
        id: ObjectId,
        goal: &Goal,
        melee_target: Option<ObjectId>,
        from: Vec3,
        to: Vec3,
    ) -> Vec<CreatureFootprint> {
        const NEAR: f32 = 40.0;
        let target = match *goal {
            Goal::Object { target, .. } | Goal::Away { target, .. } => Some(target),
            Goal::Point(_) | Goal::PointInRange { .. } => None,
        };
        let others = self.other_creatures(id, target);
        let mut crowd = Vec::new();
        for other in others.into_iter().filter(|&o| Some(o) != melee_target) {
            let Some(at) = self.object(other).map(|o| o.position) else {
                continue;
            };
            if (dist2(at, from) > NEAR && dist2(at, to) > NEAR) || self.is_down(other) {
                continue;
            }
            let in_combat = self
                .rules
                .creatures
                .get(&other)
                .is_some_and(|c| c.combat_state != 0);
            let per_space = self.body_radius(other);
            crowd.push(CreatureFootprint::of_creature(at, per_space, in_combat));
        }
        if std::env::var_os("DAO_CROWD_LOG").is_some() {
            eprintln!(
                "[crowd] {id:?} plans {from:.1?} to {to:.1?} round {} creatures",
                crowd.len()
            );
        }
        crowd
    }

    /// The creatures of the area other than `id`, `except` and the ghosts. An inactive creature (Active 0,
    /// `SetObjectActive`) still counts: pass 563 skipped it so that the Broodmother's tent blockers
    /// (`orz550cr_bmother_tent_block`) stop shutting the exit once her script switches them off, but that lost the
    /// prepared Redcliffe night (`rc_night_prepared`: the same saves and binary, the party dies with the skip and wins
    /// without it, with the idle animation on or off; pass 565). Open: a rule that tells the two apart.
    fn other_creatures(&self, id: ObjectId, except: Option<ObjectId>) -> Vec<ObjectId> {
        self.searchable_ids()
            .iter()
            .copied()
            .filter(|&o| {
                o != id
                    && Some(o) != except
                    && !self.creation.ghosts.contains(&o)
                    && self
                        .object(o)
                        .is_some_and(|object| object.object_type & object_type::CREATURE != 0)
            })
            .collect()
    }

    /// The discs a straight walk of `id` at `me` may not enter: each living creature within 5 m, as its centre and
    /// the sum of its body radius and the walker's (`max(0.1, 0.6 * PerSpace)` each, the exe's capsule radius).
    fn bodies_in_the_way(&mut self, id: ObjectId, me: Vec3) -> Vec<(Vec3, f32)> {
        let own = CreatureFootprint::of_creature(me, self.body_radius(id), false).radius;
        let others = self.other_creatures(id, None);
        let mut bodies = Vec::new();
        for other in others {
            let Some(at) = self.object(other).map(|o| o.position) else {
                continue;
            };
            if dist2(at, me) > 5.0 || self.is_down(other) {
                continue;
            }
            let radius = CreatureFootprint::of_creature(at, self.body_radius(other), false).radius;
            bodies.push((at, own + radius));
        }
        bodies
    }

    /// A walk that failed, for a party member (the hero and its followers): one line saying why, so a
    /// follower that stops short is visible in the log. A partial route is a goal with no route from where
    /// the walker stands (the planner's nearest reachable cell is its end); otherwise the walker was blocked
    /// and found no way round within the replans.
    fn report_failed_walk(&mut self, owner: ObjectId, run: &Run) {
        if !self.party().contains(&owner) {
            return;
        }
        let me = self.object(owner).map(|o| o.position);
        let key = format!("{owner:?} {:?} {}", me.map(quantize), run.partial);
        let Some(times) = self.actions.walk_fail_log.should_log(&key) else {
            return;
        };
        // The leader's walk that fails says "cannot do" (`ss_types` 30, probability 1.0). Pass 782, GUESSED: the original's
        // sender of the type (a failed player command) was not traced; one bark per logged failure, so a retry loop is quiet.
        let leader = self.script.party_leader.filter(|&id| self.contains(id));
        if leader.or_else(|| self.party_members().first().copied()) == Some(owner) {
            self.queue_sound_set(owner, 30, 0.0);
        }
        let why = if run.partial {
            "walk failed: no route to the goal (partial route)"
        } else {
            "walk failed: blocked, no way round"
        };
        eprintln!(
            "{why}: {owner:?} at {me:?}, replans {}, path {}, next {}{}",
            run.replans,
            run.path.len(),
            run.next,
            RepeatLimiter::suffix(times)
        );
    }

    /// Whether a walker at `me` is within range of the object of `goal` (only an object goal has one).
    fn in_use_range(&self, me: Vec3, goal: &Goal) -> bool {
        match *goal {
            Goal::Object { target, range } => self.object(target).is_some_and(|other| {
                dist2(me, other.position) <= range || self.in_footprint_range(me, target, range)
            }),
            Goal::PointInRange { point, range } => dist2(me, point) <= range,
            _ => false,
        }
    }

    /// Whether `me` is within `range` of the footprint of placeable `target`: the planar distance from
    /// `me` to its box (0 inside it). The exe approaches a placeable at its footprint, not its centre
    /// (exe 0x74f240, which measures from the footprint box of 0x74dfb0). A placeable with no box has none.
    fn in_footprint_range(&self, me: Vec3, target: ObjectId, range: f32) -> bool {
        let Some((min, max, ..)) = self.actions.placeable_boxes.get(&target) else {
            return false;
        };
        let dx = (min[0] - me[0]).max(me[0] - max[0]).max(0.0);
        let dy = (min[1] - me[1]).max(me[1] - max[1]).max(0.0);
        (dx * dx + dy * dy).sqrt() <= range
    }

    /// [`World::in_use_range`] for where walker `id` stands now.
    fn end_in_use_range(&self, id: ObjectId, goal: &Goal) -> bool {
        self.object(id)
            .is_some_and(|me| self.in_use_range(me.position, goal))
    }

    /// Whether the placeable or door `id` is locked: its placeable state is the locked one (`placeable::LOCKED_STATE`).
    pub fn is_locked(&self, id: ObjectId) -> bool {
        self.object(id)
            .is_some_and(|o| o.overrides.placeable_state == Some(crate::placeable::LOCKED_STATE))
    }

    /// Whether the segment `from`-`to` passes through the box of a locked door that one end is within [`DOOR_HEARING`] of
    /// (pass 738, GUESSED): the cook's plot locks the pantry door on the rats and the hero, the rats behind it are
    /// perceived by nothing (the door body blocks the sight test, the exe's rule), and the original's way for them to find
    /// the hero is not known. A creature that stands at a locked door perceives one at the other side of it, as if it heard.
    pub(crate) fn segment_through_locked_door(&self, from: Vec3, to: Vec3) -> bool {
        self.actions
            .placeable_boxes
            .iter()
            .filter(|(id, (_, _, _, door, _))| *door && self.is_locked(**id))
            .any(|(_, (min, max, ..))| {
                let near = |p: Vec3| {
                    let dx = (min[0] - p[0]).max(p[0] - max[0]).max(0.0);
                    let dy = (min[1] - p[1]).max(p[1] - max[1]).max(0.0);
                    (dx * dx + dy * dy).sqrt() <= DOOR_HEARING
                };
                (near(from) || near(to)) && segment_hits_box(from, to, *min, *max)
            })
    }

    /// Whether a walk routes through door `door` and uses it when it reaches it (see
    /// [`locked_door_opens`]): the door is usable, and if it is locked the party carries its key.
    /// Lockpicking is not modelled, so a locked door without its key is a wall for the planner.
    pub fn door_openable(&self, door: ObjectId) -> bool {
        self.door_openable_with(door, |key| self.party_carries_key(&self.party_pool(), key))
    }

    fn party_carries_key(&self, items: &[ObjectId], key: &str) -> bool {
        items.iter().any(|&id| {
            self.object(id).is_some_and(|o| o.tag.eq_ignore_ascii_case(key))
        })
    }

    fn door_openable_with(&self, door: ObjectId, carries_key: impl FnOnce(&str) -> bool) -> bool {
        let usable = self.object(door).is_some_and(|o| o.usable);
        locked_door_opens(usable, self.is_locked(door), || {
            let key = crate::script::funcs_query::blueprint_text(self, door, "KeyName");
            !key.is_empty() && carries_key(&key)
        })
    }

    /// Recheck active flags, locks, and carried keys without rebuilding unchanged footprints.
    fn refresh_door_routing(&mut self) {
        let key = self.current_area().unwrap_or(ObjectId::INVALID);
        if !matches!(&self.actions.nav, Some((k, Some(_))) if *k == key) {
            return;
        }
        let items = std::cell::OnceCell::new();
        let changed: Vec<_> = self.actions.placeable_boxes.iter().filter_map(
            |(&id, &(_, _, blocking, door, _))| {
                let blocks = self.box_blocks(id, blocking);
                let opens = blocks && door && self.door_openable_with(id, |key| {
                    self.party_carries_key(items.get_or_init(|| self.party_pool()), key)
                });
                (self.actions.applied_placeables.get(&id) != Some(&(blocks, opens)))
                    .then_some((id, blocks, opens))
            },
        ).collect();

        for (id, blocks, opens) in changed {
            self.apply_placeable_state(id, blocks, opens);
        }
    }

    /// Whether a walker at `end` (where a partial route stopped) has arrived at `point`, a goal nobody can stand on (a
    /// wall, a placeable's footprint, off the NAVI): the exe moves such a goal to the nearest standable point before
    /// it plans (the ring search 0x73e370, which tests each ring point on the navmesh, 0x73de70), so the order is
    /// done there, not failed. The radius of the exe's search is read from its caller and is not decoded; the port
    /// takes [`SNAP_GOAL`].
    fn stands_at_snapped_goal(&self, end: Vec3, point: Vec3) -> bool {
        let area = self.current_area();
        self.actions
            .navmesh_for(area)
            .is_some_and(|nav| !nav.is_walkable(point))
            && dist2(end, point) <= SNAP_GOAL
    }

    /// Where a goal is for a walker at `me`, or None if the object it names is missing.
    fn goal_point(&self, me: Vec3, goal: &Goal) -> Option<Vec3> {
        match *goal {
            Goal::Point(point) | Goal::PointInRange { point, .. } => Some(point),
            Goal::Object { target, .. } => self.object(target).map(|o| o.position),
            // The point `distance` from the target, on the line from the target through the walker
            // (the doc of `Goal::Away`), not `distance` beyond the walker.
            Goal::Away { target, distance } => self.object(target).map(|o| {
                let t = o.position;
                let (mut dx, mut dy) = (me[0] - t[0], me[1] - t[1]);
                let len = (dx * dx + dy * dy).sqrt();
                if len < 1e-4 {
                    dx = 1.0;
                    dy = 0.0;
                } else {
                    dx /= len;
                    dy /= len;
                }
                [t[0] + dx * distance, t[1] + dy * distance, me[2]]
            }),
        }
    }

    /// Pass 784, GUESSED: a creature held by a grab (`EFFECT_TYPE_GRABBED` 1028, whose object 1 is the grabber, which
    /// carries a `GRABBING` 1029 for it; the brood and ogre scripts link them with `SetEffectObject`) is kept at the
    /// grabber's hold point, [`GRAB_HOLD`] m ahead of it and facing it, so the two grab animations (2009 / 2047, 989 /
    /// 990) line up. The exe's own sync (animation markers) was not traced.
    fn sync_grabs(&mut self) {
        const GRABBED: i32 = 1028;
        const GRABBING: i32 = 1029;
        let held: Vec<(ObjectId, ObjectId)> = self
            .rules
            .creatures
            .iter()
            .filter_map(|(&victim, c)| {
                let link = c.effects.active().iter().find(|e| e.spec.kind == GRABBED)?;
                Some((victim, link.spec.objects.get(&1).copied()?))
            })
            .collect();
        for (victim, grabber) in held {
            let grabbing = self
                .rules
                .creatures
                .get(&grabber)
                .is_some_and(|c| c.effects.active().iter().any(|e| e.spec.kind == GRABBING));
            let Some(at) = self.object(grabber).map(|o| (o.position, o.orientation)) else {
                continue;
            };
            if !grabbing || victim == grabber || !self.contains(victim) {
                continue;
            }
            let ahead = facing::forward(at.1);
            let point = [
                at.0[0] + ahead[0] * GRAB_HOLD,
                at.0[1] + ahead[1] * GRAB_HOLD,
                at.0[2],
            ];
            if let Some(object) = self.object_mut(victim) {
                object.position = point;
                object.orientation = facing::orientation_of_direction([-ahead[0], -ahead[1], 0.0]);
            }
        }
    }

    /// Pass 784, GUESSED: push `id` up to `distance` m straight away from `origin` in the plane, over walkable floor.
    /// The Pride Demon's blasts (`monster_singletarget` 90146 to 90148) and the howl (90067) build an effect with
    /// engine integer 2 = 1 and engine vector 2 = the caster's position; the exe's use of that pair was not traced, a
    /// knock away from the point is the plain reading. The creature stays when it stands on the origin.
    pub(crate) fn shove_from(&mut self, id: ObjectId, origin: Vec3, distance: f32) {
        let Some(at) = self.object(id).map(|o| o.position) else {
            return;
        };
        let (dx, dy) = (at[0] - origin[0], at[1] - origin[1]);
        let len = dx.hypot(dy);
        if len < 1e-3 {
            return;
        }
        let mut best = None;
        let mut step = 0.5;
        while step <= distance + 1e-3 {
            let point = [at[0] + dx / len * step, at[1] + dy / len * step, at[2]];
            if self.point_is_walkable(point) == Some(false) {
                break;
            }
            best = Some(point);
            step += 0.5;
        }
        if let Some(point) = best {
            self.place(id, point);
        }
    }

    /// Set `id` to stand at `point`, on the floor under it when there is a navmesh.
    pub fn place(&mut self, id: ObjectId, point: Vec3) {
        self.ensure_navmesh();
        let area = self.current_area();
        let nav = self.actions.navmesh_for(area);
        let z = nav.map_or(point[2], |n| floor_z(n.collision(), point, point[2]));
        if let Some(object) = self.objects.get_mut(id) {
            object.position = [point[0], point[1], z];
        }
    }

    /// The collision of the current area, built with its navmesh on first use. None if the area
    /// has no navmesh.
    pub fn area_collision(&mut self) -> Option<&Collision> {
        self.ensure_navmesh();
        self.loaded_area_collision()
    }

    /// Read the acoustic and gameplay geometry once the area collision has been built.
    pub fn loaded_area_collision(&self) -> Option<&Collision> {
        self.actions.navmesh_for(self.current_area()).map(NavMesh::collision)
    }

    /// Build the navmesh of the current area once, when it is first needed.
    fn ensure_navmesh(&mut self) {
        let area = self.current_area();
        let key = area.unwrap_or(ObjectId::INVALID);
        if self.actions.nav.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        let built = match (&self.actions.area_source, area) {
            (Some((source, data)), Some(current)) if *source == current => {
                NavMesh::build(&self.resources, data).ok()
            }
            _ => None,
        };
        self.actions.nav = Some((key, built));
        self.actions.applied_placeables.clear();
        if std::env::var_os("DAO_ROUTE_LOG").is_some() && self.actions.navmesh_for(area).is_some() {
            for (&id, (min, max, blocking, door, _)) in &self.actions.placeable_boxes {
                if *blocking {
                    let tag = self.object(id).map_or("", |o| o.tag.as_str());
                    eprintln!("[box] {id:?} {tag} min {min:?} max {max:?} door {door}");
                }
            }
        }
        self.refresh_door_routing();
    }

    /// Set the box of placeable `id` in the current area, in world space, and whether it blocks
    /// walking and sight: a closed door, a chest. A blocking box is a wall for rays and blocks
    /// its cells of the navmesh (see [`NavMesh::set_placeable`]). The boxes last until the area
    /// changes.
    pub fn set_placeable_box(
        &mut self,
        id: ObjectId,
        min: Vec3,
        max: Vec3,
        blocking: bool,
        door: bool,
        shape: Option<PlaceableShape>,
    ) {
        if std::env::var_os("DAO_ROUTE_LOG").is_some() {
            let tag = self.object(id).map_or("", |o| o.tag.as_str());
            eprintln!("[box-set] {id:?} {tag} blocking {blocking} door {door}");
        }
        self.actions
            .placeable_boxes
            .insert(id, (min, max, blocking, door, shape));
        self.apply_placeable_box(id);
    }

    /// Whether placeable `id` blocks walking and sight from now on (a door opened stops blocking).
    /// Its box must have been set with [`World::set_placeable_box`].
    pub fn set_placeable_blocking(&mut self, id: ObjectId, blocking: bool) {
        if std::env::var_os("DAO_ROUTE_LOG").is_some() {
            let tag = self.object(id).map_or("", |o| o.tag.as_str());
            eprintln!("[blocking] {id:?} {tag} -> {blocking}");
        }
        if let Some(entry) = self.actions.placeable_boxes.get_mut(&id) {
            entry.2 = blocking;
            self.apply_placeable_box(id);
        }
    }

    /// Whether the box of placeable `id` blocks the walk now, given what its box says (`blocking`): an
    /// inactive placeable does not (SetObjectActive 0 takes it out of the area, as the ruined temple's
    /// arrival does to its wall).
    fn box_blocks(&self, id: ObjectId, blocking: bool) -> bool {
        blocking && self.object(id).is_some_and(|o| o.active)
    }

    /// Apply the box of `id` to the navmesh of the current area, if it is built. Called again when the
    /// placeable's active flag changes (see `World::debug_set_object_active`).
    pub(crate) fn apply_placeable_box(&mut self, id: ObjectId) {
        let Some(&(_, _, blocking, door, _)) = self.actions.placeable_boxes.get(&id) else {
            return;
        };
        let blocks = self.box_blocks(id, blocking);
        let opens = blocks && door && self.door_openable(id);
        self.apply_placeable_state(id, blocks, opens);
    }

    fn apply_placeable_state(&mut self, id: ObjectId, blocks: bool, opens: bool) {
        let key = self.current_area().unwrap_or(ObjectId::INVALID);
        if let Some((k, Some(mesh))) = self.actions.nav.as_mut() {
            if *k == key {
                let (min, max, _, door, shape) = &self.actions.placeable_boxes[&id];
                mesh.set_placeable_shape(id, *min, *max, blocks, *door, opens, shape.clone());
                self.actions.applied_placeables.insert(id, (blocks, opens));
            }
        }
    }

    /// The authored PHY hit of an active, usable placeable along a normalized cursor ray.
    pub fn placeable_interaction_hit(
        &self,
        id: ObjectId,
        origin: Vec3,
        direction: Vec3,
    ) -> Option<f32> {
        self.object(id).filter(|o| o.active && o.usable)?;
        self.actions
            .placeable_boxes
            .get(&id)?
            .4
            .as_ref()?
            .ray_distance(origin, direction)
    }

    /// Whether `point` of the current area lies on a walkable cell; None when the area has no navmesh.
    pub(crate) fn point_is_walkable(&mut self, point: Vec3) -> Option<bool> {
        self.ensure_navmesh();
        let area = self.current_area();
        self.actions
            .navmesh_for(area)
            .map(|mesh| mesh.is_walkable(point))
    }

    /// The placeables whose box creature `id`'s body (the exe's capsule radius, `max(0.1, 0.6 * PerSpace)`) reaches, by
    /// object order. Only placeables that have a box (see [`World::set_placeable_box`]): the play view feeds every
    /// placeable's, blocking or not, so this finds the invisible ones the navmesh has no cells for.
    pub(crate) fn placeables_touched_by(&mut self, id: ObjectId) -> Vec<ObjectId> {
        let Some(at) = self.object(id).map(|o| o.position) else {
            return Vec::new();
        };
        let radius = CreatureFootprint::of_creature(at, self.body_radius(id), false).radius;
        let mut touched: Vec<ObjectId> = self
            .actions
            .placeable_boxes
            .keys()
            .copied()
            .filter(|&placeable| self.in_footprint_range(at, placeable, radius))
            .collect();
        touched.sort_by_key(|o| o.0);
        touched
    }

    /// The center of the walkable cell nearest to `point` in the current area, if there is a navmesh and a cell.
    pub(crate) fn nearest_safe_point(&mut self, point: Vec3) -> Option<Vec3> {
        self.ensure_navmesh();
        let area = self.current_area();
        self.actions
            .navmesh_for(area)
            .and_then(|mesh| mesh.nearest_walkable_point(point))
    }

    /// Use `navmesh` for the current area. For tests and synthetic areas.
    #[cfg(test)]
    pub(crate) fn set_navmesh(&mut self, navmesh: NavMesh) {
        self.actions.applied_placeables.clear();
        let key = self.current_area().unwrap_or(ObjectId::INVALID);
        self.actions.nav = Some((key, Some(navmesh)));
    }
}

/// Count down a timed command. It finishes once `seconds` have passed, with any time left over
/// in the budget going to the next command.
fn timer(run: &mut Run, seconds: f32, budget: f32) -> Step {
    if !run.started {
        run.started = true;
        run.remaining = seconds.max(0.0);
        run.total = run.remaining;
    }
    if run.remaining <= budget {
        Step::Finished {
            used: run.remaining,
            result: 1,
        }
    } else {
        run.remaining -= budget;
        Step::Running
    }
}

fn next_goal(run: &mut Run) {
    run.goal += 1;
    run.path.clear();
    run.next = 0;
    run.replans = 0;
    run.partial = false;
    run.avoid.clear();
    run.door_uses.clear();
    run.wait = 0.0;
}

/// The route from `start` to `goal`: over the navmesh when there is one and the walk is not
/// straight, otherwise the straight line. None if the navmesh has no route to start from.
fn plan(
    nav: Option<&NavMesh>,
    start: Vec3,
    goal: Vec3,
    straight: bool,
    avoid: &[(usize, usize)],
    crowd: &[CreatureFootprint],
) -> Option<Route> {
    match nav {
        Some(nav) if !straight => {
            let route = nav.find_route_around(start, goal, avoid, crowd);
            if let Some(end) = route
                .as_ref()
                .filter(|r| !r.reached)
                .and_then(|r| r.points.last())
            {
                let key = format!("{:?} {:?}", quantize(start), quantize(goal));
                if std::env::var_os("DAO_ROUTE_LOG").is_some() && should_log_route(&key).is_some() {
                    eprintln!("[route] {}", nav.describe_route_failure(start, goal, *end));
                    eprintln!(
                        "[line] start {:.1},{:.1} to goal {:.1},{:.1}\n{}",
                        start[0],
                        start[1],
                        goal[0],
                        goal[1],
                        nav.describe_line(start, goal)
                    );
                }
            }
            route
        }
        _ => Some(Route {
            points: vec![start, goal],
            reached: true,
        }),
    }
}

/// Move `object` along `path` from point `next` for up to `max` metres. Without a navmesh the
/// walker goes straight. With one, each step must land on a walkable cell that is not solid, and
/// the floor may not rise by more than a step. A step that is refused is slid along the
/// obstacle: the walker moves along one axis instead. Blocked if it cannot move at all.
fn advance_along(
    object: &mut Object,
    nav: Option<&NavMesh>,
    path: &[Vec3],
    next: &mut usize,
    max: f32,
    bodies: &[(Vec3, f32)],
) -> Follow {
    let mut moved = 0.0;
    while *next < path.len() {
        let here = object.position;
        let target = path[*next];
        let room = max - moved;
        let d = dist2(here, target);
        let reached = d <= room;
        let step = if reached { d } else { room };
        let to = if reached {
            target
        } else {
            let t = step / d;
            [
                here[0] + (target[0] - here[0]) * t,
                here[1] + (target[1] - here[1]) * t,
                here[2],
            ]
        };
        let Some(nav) = nav else {
            set_position(object, here, [to[0], to[1], here[2]]);
            moved += step;
            if !reached {
                break;
            }
            *next += 1;
            continue;
        };

        if std::env::var_os("DAO_FLOOR_LOG").is_some() {
            let navi = nav.grid().cell_at(to).map(|(c, r)| {
                f32::from(
                    nav.grid()
                        .heights
                        .get(r * nav.grid().columns + c)
                        .copied()
                        .unwrap_or(0),
                ) * crate::physics::NAVI_HEIGHT_UNIT
            });
            eprintln!(
                "[floor] here ({:.2},{:.2},{:.3}) to ({:.2},{:.2}) step_to {:?} floor_near {:?} floor_top {:?} navi {:?}",
                here[0],
                here[1],
                here[2],
                to[0],
                to[1],
                step_to(nav, here, to).map(|d| d[2]),
                nav.collision()
                    .floor_height(to[0], to[1], here[2] + STEP_UP),
                nav.collision().floor_height(to[0], to[1], 1000.0),
                navi
            );
        }
        let free = |dest: Vec3| clear_of_bodies(bodies, here, dest);
        if let Some(dest) = step_to(nav, here, to).filter(|&d| free(d)) {
            set_position(object, here, dest);
            moved += step;
            if !reached {
                break;
            }
            *next += 1;
            continue;
        }

        // The step is refused: slide along the obstacle, round a creature's body first, then one axis at a time
        let mut slides = Vec::with_capacity(3);
        if let Some(tangent) = slide_round_bodies(bodies, here, to) {
            slides.push(tangent);
        }
        slides.push([to[0], here[1], here[2]]);
        slides.push([here[0], to[1], here[2]]);
        let slid = slides.iter().find_map(|&cand| {
            if dist2(here, cand) < 1e-4 {
                return None;
            }
            step_to(nav, here, cand)
                .filter(|&d| free(d))
                .map(|dest| (dest, cand))
        });
        return match slid {
            Some((dest, _)) => {
                set_position(object, here, dest);
                moved += dist2(here, dest);
                Follow::Moved { distance: moved }
            }
            None => Follow::Blocked {
                moved,
                cell: nav.grid().cell_at(to),
            },
        };
    }
    Follow::Moved { distance: moved }
}

/// Whether a step from `here` to `to` stays out of the discs `bodies` (centre, radius): it may not end inside one,
/// unless it does not bring the walker closer to the centre (a walker already inside may walk out).
fn clear_of_bodies(bodies: &[(Vec3, f32)], here: Vec3, to: Vec3) -> bool {
    bodies.iter().all(|&(centre, radius)| {
        let after = dist2(to, centre);
        after >= radius || after >= dist2(here, centre)
    })
}

/// The step from `here` toward `to` bent along the edge of the first disc of `bodies` it would enter: the part of
/// the move that points at the centre is removed, and the walker keeps its length. None if no disc is in the way.
fn slide_round_bodies(bodies: &[(Vec3, f32)], here: Vec3, to: Vec3) -> Option<Vec3> {
    let &(centre, _) = bodies
        .iter()
        .find(|&&body| !clear_of_bodies(&[body], here, to))?;
    let (nx, ny) = (here[0] - centre[0], here[1] - centre[1]);
    let n = (nx * nx + ny * ny).sqrt();
    if n < 1e-4 {
        return None;
    }
    let (nx, ny) = (nx / n, ny / n);
    let (mx, my) = (to[0] - here[0], to[1] - here[1]);
    let length = (mx * mx + my * my).sqrt();
    let along = mx * nx + my * ny;
    let (tx, ty) = (mx - along * nx, my - along * ny);
    let tangent = (tx * tx + ty * ty).sqrt();
    if tangent < 1e-4 {
        return None;
    }
    let scale = length / tangent;
    Some([here[0] + tx * scale, here[1] + ty * scale, here[2]])
}

/// The point a walker at `here` moves to for a step toward `to`, with the floor height there:
/// None if the cell of `to` is not walkable or solid, or the floor there rises more than a step.
/// A walker inside solid geometry may step through solid cells on its grid, to get out (the
/// planner routes it out the same way, see `NavMesh::find_route`).
fn step_to(nav: &NavMesh, here: Vec3, to: Vec3) -> Option<Vec3> {
    let walkable = if nav.inside_solid(here) {
        nav.on_walkable_cell(to)
    } else if nav.on_blocked_cell(here) {
        // Left on an obstacle cell (NAVI 9 or 10): any grid cell is a step toward open floor.
        nav.on_grid(to)
    } else {
        nav.is_walkable(to)
    };
    if !walkable {
        return None;
    }
    // Only the floors a step above the walker count: a roof or a ledge over the path is not floor.
    // A drop is not refused here: the planner limits drops by the grid's heights, and the walker's
    // height can lag the ground (it is set by the floor under each step, not by the grid).
    let z = match nav
        .collision()
        .floor_height(to[0], to[1], here[2] + STEP_UP)
    {
        Some(z) if z - here[2] > STEP_UP => return None,
        Some(z) => z,
        // No floor a step above: the walker is under the floor or has none. The engine's snap looks again from
        // far above and takes the highest floor (pass 77); with none, the walker keeps its height.
        None => nav
            .collision()
            .floor_height(to[0], to[1], here[2] + SNAP_FAR_PROBE)
            .unwrap_or(here[2]),
    };
    Some([to[0], to[1], z])
}

/// Turn `object` toward a move from `from` to `to`, and put it at `to`.
fn set_position(object: &mut Object, from: Vec3, to: Vec3) {
    if dist2(from, to) > 0.0 {
        object.orientation =
            facing::orientation_of_direction([to[0] - from[0], to[1] - from[1], 0.0]);
    }
    object.position = to;
}

/// The height of the floor under `point`, looked for from just above `reference`. The reference
/// height if there is no floor there.
fn floor_z(collision: &Collision, point: Vec3, reference: f32) -> f32 {
    collision
        .floor_height(point[0], point[1], reference + FLOOR_PROBE)
        .or_else(|| collision.floor_height(point[0], point[1], reference + SNAP_FAR_PROBE))
        .unwrap_or(reference)
}

/// The 2D distance between two points, which is how movement measures.
fn dist2(a: Vec3, b: Vec3) -> f32 {
    ((a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1])).sqrt()
}

/// The object an action attacks, if it is an attack.
pub fn attack_target(action: Option<&Action>) -> Option<ObjectId> {
    action.map(|Action::Attack { target, .. }| *target)
}

/// How near a locked door one end of a sight line must be for the line to pass it ([`World::segment_through_locked_door`]).
const DOOR_HEARING: f32 = 4.0;

/// Whether the segment from `a` to `b` meets the box `min`..`max` (the slab test), the box grown by 0.3 m in the plane.
fn segment_hits_box(a: Vec3, b: Vec3, min: Vec3, max: Vec3) -> bool {
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for axis in 0..3 {
        let grow = if axis < 2 { 0.3 } else { 0.0 };
        let (lo, hi) = (min[axis] - grow, max[axis] + grow);
        let d = b[axis] - a[axis];
        if d.abs() < 1e-6 {
            if a[axis] < lo || a[axis] > hi {
                return false;
            }
        } else {
            let (mut near, mut far) = ((lo - a[axis]) / d, (hi - a[axis]) / d);
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            t0 = t0.max(near);
            t1 = t1.min(far);
            if t0 > t1 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{Collision, NavGrid, NavMesh};

    fn wait(seconds: f32) -> Handle {
        new_command(CommandType::Wait, Body::Wait { seconds })
    }

    fn walk_to(point: Vec3) -> Handle {
        new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point(point)],
                fast: true,
                straight: false,
            },
        )
    }

    fn status_of(handle: &Handle) -> Status {
        handle.borrow().status
    }

    /// Put the effects.gda rows of the held types into a test world's tables (`kind`, `Flags`, `Priority`, `Animation`).
    fn with_effect_rows(world: &mut World) {
        use crate::rules::tables::EffectDef;
        for (id, flags, priority, animation) in [
            (1014, 7, 981, 148),
            (1003, 769, 980, 286),
            (1036, 1023, 995, 287),
            (1034, 128, 0, 0),
            (1028, 7, 990, 989),
            (1029, 7, 991, 2009),
        ] {
            world.rules.tables.effects.insert(
                id,
                EffectDef {
                    id,
                    label: String::new(),
                    allow_permanent: true,
                    allow_instant: false,
                    allow_temporary: true,
                    ignore_death: false,
                    flags,
                    priority,
                    animation,
                },
            );
        }
    }

    /// Pass 765: the lock mask is read from effects.gda's `Flags`. Root (769) stops a walk (-8 in the exe) but not a
    /// timer; fear (1023) holds the whole queue; charm (128) locks only the player's input and ability use.
    #[test]
    fn the_lock_mask_comes_from_the_effect_flags() {
        use crate::rules::effects::{DurationType, EffectSpec, LOCK_ATTACK, LOCK_INPUT, LOCK_MOVE};
        let mut world = crate::world::test_world();
        with_effect_rows(&mut world);
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        assert!(world.ensure_creature(id));
        let put = |world: &mut World, kind: i32| {
            world
                .rules
                .creatures
                .get_mut(&id)
                .expect("the creature")
                .effects
                .restore(EffectSpec::new(kind, DurationType::Temporary, 9.0, id), 9.0)
        };
        assert_eq!(world.lock_mask(id), 0);
        put(&mut world, 1003);
        assert_eq!(world.lock_mask(id) & LOCK_MOVE, LOCK_MOVE);
        assert_eq!(
            world.lock_mask(id) & LOCK_ATTACK,
            0,
            "a root can still attack"
        );
        assert!(!world.is_disabled(id), "the queue is not held by a root");
        assert_eq!(world.disabled_by(id), Some(1003), "the root pose");
        let walk = walk_to([5.0, 0.0, 0.0]);
        let timer = wait(0.5);
        world.add_command(id, &walk, false, false, None);
        world.add_command(id, &timer, false, false, None);
        world.tick(0.1);
        assert_ne!(
            status_of(&walk),
            Status::Running,
            "the walk fails under the root"
        );
        assert_eq!(
            status_of(&timer),
            Status::Running,
            "the timer is not held by a root"
        );
        put(&mut world, 1034);
        assert_eq!(world.lock_mask(id) & LOCK_INPUT, LOCK_INPUT);
        put(&mut world, 1036);
        assert!(world.is_disabled(id), "fear locks move and attack");
        assert_eq!(
            world.disabled_by(id),
            Some(1036),
            "fear outranks the root (995 > 980)"
        );
    }

    /// Pass 772: a transparency effect (type 10) with engine float 1 at 0 makes the creature fully transparent.
    #[test]
    fn a_transparency_effect_sets_the_creatures_alpha() {
        use crate::rules::effects::{DurationType, EffectSpec, TRANSPARENCY};
        let mut world = crate::world::test_world();
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        assert!(world.ensure_creature(id));
        assert_eq!(world.creature_alpha(id), 1.0);
        let mut spec = EffectSpec::new(TRANSPARENCY, DurationType::Temporary, 0.75, id);
        spec.payload.engine.floats.insert(1, 0.0);
        world
            .rules
            .creatures
            .get_mut(&id)
            .unwrap()
            .effects
            .restore(spec, 0.75);
        assert_eq!(world.creature_alpha(id), 0.0);
    }

    /// Pass 772: the attack command refuses an attack on oneself with -7 (`0x7a87c0`). Needs no install.
    #[test]
    fn an_attack_on_oneself_is_refused_with_minus_seven() {
        let mut world = crate::world::test_world();
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        assert!(world.ensure_creature(id));
        let cmd = new_command(CommandType::Attack, Body::Attack { target: id });
        world.add_command(id, &cmd, false, false, None);
        world.tick(0.1);
        assert_eq!(cmd.borrow().result, -7);
    }

    /// A knockdown (effect 1014) stops the creature's queue until the effect ends, and the view hears of both
    /// moments (pass 590). Needs no install.
    #[test]
    fn a_knocked_down_creature_runs_no_commands_until_it_gets_up() {
        use crate::animation::AnimEvent;
        use crate::rules::effects::{DurationType, EffectSpec};
        let mut world = crate::world::test_world();
        with_effect_rows(&mut world);
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        assert!(world.ensure_creature(id));
        let timer = wait(5.0);
        world.add_command(id, &timer, false, false, None);
        let spec = EffectSpec::new(1014, DurationType::Temporary, 2.0, id);
        let handle = world
            .rules
            .creatures
            .get_mut(&id)
            .expect("the creature")
            .effects
            .restore(spec, 2.0);
        world.tick(1.0);
        assert!(world.is_disabled(id));
        assert_eq!(status_of(&timer), Status::Pending, "the queue is held");
        let events = world.take_anim_events();
        assert!(events.contains(&AnimEvent::Disabled {
            who: id,
            kind: 1014,
            animation: world.effect_pose_animation(1014),
        }));
        // Two seconds on, the effect has expired: the creature is up and the wait runs
        world.tick(1.5);
        world.tick(0.5);
        assert!(!world.is_disabled(id), "handle {handle}");
        assert_eq!(status_of(&timer), Status::Running);
        let events = world.take_anim_events();
        assert!(events.contains(&AnimEvent::Recovered {
            who: id,
            kind: 1014
        }));
    }

    #[test]
    fn a_restored_dead_creatures_disabling_effect_does_not_replace_its_corpse_pose() {
        use crate::animation::AnimEvent;
        use crate::rules::effects::{DurationType, EffectSpec};
        let mut world = crate::world::test_world();
        with_effect_rows(&mut world);
        let id = world.insert(crate::world::Object::new(crate::world::object_type::CREATURE, "corpse"));
        assert!(world.ensure_creature(id));
        world.rules.creatures.get_mut(&id).unwrap().effects.restore(
            EffectSpec::new(1014, DurationType::Temporary, 2.0, id), 2.0,
        );
        world.script.state.mark_dead(id, true);
        world.tick(0.1);
        assert!(!world.take_anim_events().iter().any(|event| matches!(event, AnimEvent::Disabled { who, .. } if *who == id)));
    }

    /// An instant knockback (effect 1057) holds the creature's queue for the length of its one-shot and tells the view
    /// (pass 68). Needs no install: the one-shot has the default length without a tree.
    #[test]
    fn a_knocked_back_creature_runs_no_commands_until_its_one_shot_ends() {
        use crate::animation::AnimEvent;
        let mut world = crate::world::test_world();
        let id = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        assert!(world.ensure_creature(id));
        let timer = wait(5.0);
        world.add_command(id, &timer, false, false, None);
        world.stagger(id, 273);
        world.push_anim_event(AnimEvent::Knockback { who: id });
        world.tick(0.1);
        assert!(world.is_disabled(id));
        assert_eq!(status_of(&timer), Status::Pending, "the queue is held");
        world.tick(DEFAULT_ANIMATION_SECONDS + 0.5);
        assert!(!world.is_disabled(id), "the one-shot is over");
        world.tick(0.1);
        assert_eq!(status_of(&timer), Status::Running);
    }

    /// A 10 by 10 grid of 1 m cells with a wall of blocked cells in column 5, rows 0 to 7.
    fn walled_grid() -> NavMesh {
        let mut cells = vec![1u8; 100];
        for row in 0..8 {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], cells);
        NavMesh::from_parts(grid, Collision::default())
    }

    /// A 10 by 10 m grid of open cells with a floor of two triangles at `z` over all of it.
    fn floored_grid(z: f32) -> NavMesh {
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], vec![1u8; 100]);
        let floor = Collision::from_triangles(vec![
            [[0.0, 0.0, z], [10.0, 0.0, z], [0.0, 10.0, z]],
            [[10.0, 0.0, z], [10.0, 10.0, z], [0.0, 10.0, z]],
        ]);
        NavMesh::from_parts(grid, floor)
    }

    #[test]
    fn a_walker_under_the_floor_snaps_up_to_it() {
        // The walker is 12.5 m under the floor, and its step goes to a cell with no floor a step above it:
        // the far probe finds the floor and the walker is put on it (the engine's snap, pass 77).
        let nav = floored_grid(0.0);
        let stepped = step_to(&nav, [2.5, 2.5, -12.5], [3.5, 2.5, 0.0]).expect("the step is taken");
        assert_eq!(stepped, [3.5, 2.5, 0.0]);
    }

    #[test]
    fn a_walker_with_no_floor_under_it_keeps_its_height() {
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], vec![1u8; 100]);
        let nav = NavMesh::from_parts(grid, Collision::default());
        let stepped = step_to(&nav, [2.5, 2.5, -12.5], [3.5, 2.5, 0.0]).expect("the step is taken");
        assert_eq!(stepped, [3.5, 2.5, -12.5]);
    }

    #[test]
    fn a_placement_under_the_floor_is_put_on_it() {
        let nav = floored_grid(0.0);
        assert_eq!(floor_z(nav.collision(), [2.5, 2.5, -12.5], -12.5), 0.0);
        // Within the probe above the reference, the floor is the one found by the near probe, as before.
        assert_eq!(floor_z(nav.collision(), [2.5, 2.5, 1.0], 1.0), 0.0);
    }

    fn place(world: &mut World, id: ObjectId, at: Vec3) {
        world.object_mut(id).expect("object").position = at;
    }

    #[test]
    fn commands_run_in_the_order_they_were_added_and_the_front_flag_goes_first() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let (a, b, c, d) = (wait(1.0), wait(1.0), wait(1.0), wait(1.0));
        assert!(world.add_command(pc, &a, false, false, None));
        assert!(world.add_command(pc, &b, false, false, None));
        // A priority of 5 orders nothing and clears nothing.
        assert!(world.add_command(pc, &c, false, false, Some(5)));
        assert!(world.add_command(pc, &d, false, true, None));
        assert!(
            !world.add_command(pc, &a, false, false, None),
            "queued twice"
        );

        let queue = world.command_queue(pc);
        assert!(Rc::ptr_eq(&queue[0], &d));
        assert!(Rc::ptr_eq(&queue[1], &a));
        assert!(Rc::ptr_eq(&queue[2], &b));
        assert!(Rc::ptr_eq(&queue[3], &c));
    }

    #[test]
    fn the_front_flag_waits_for_the_running_command_and_priority_two_clears_it() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let long = wait(3.0);
        world.add_command(pc, &long, false, false, None);
        world.tick(1.0);
        assert_eq!(status_of(&long), Status::Running);

        // At the front but behind the running command, which keeps running.
        let polite = wait(0.5);
        world.add_command(pc, &polite, false, true, None);
        world.tick(0.5);
        assert_eq!(status_of(&long), Status::Running);
        assert_eq!(status_of(&polite), Status::Pending);

        // Priority 2 cancels the running command and the waiting ones, and then runs.
        let quick = wait(0.5);
        world.add_command(pc, &quick, false, false, Some(2));
        assert_eq!(status_of(&long), Status::Cancelled);
        assert_eq!(status_of(&polite), Status::Cancelled);
        world.tick(0.5);
        assert_eq!(status_of(&quick), Status::Done);
        assert_eq!(quick.borrow().result, 1);
        assert!(Rc::ptr_eq(&world.previous_command(pc).unwrap(), &quick));
    }

    #[test]
    fn a_static_command_survives_clearing() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let (keep, drop) = (wait(1.0), wait(1.0));
        keep.borrow_mut().is_static = true;
        world.add_command(pc, &keep, false, false, None);
        world.add_command(pc, &drop, false, false, None);
        world.clear_commands(pc, true);
        assert_eq!(status_of(&drop), Status::Cancelled);
        assert_eq!(status_of(&keep), Status::Pending);
        assert_eq!(world.command_queue(pc).len(), 1);
    }

    /// A priority of -1 reads the `commands` sheet (M2DA 94): Wait and Attack are 1 in both columns, Use Ability is 2
    /// (1 when the head command is a Use Ability too), Move To Point 2. Run on the old code (-1 cleared nothing), the
    /// three waits stayed queued.
    #[test]
    fn a_priority_of_minus_one_takes_the_commands_sheet_add_behavior() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let sheet = |text: &str| aurora::gda::Table::parse(text.as_bytes()).expect("a 2DA");
        world.script.twodas.preset(
            "m2da_",
            sheet("2DA V2.0\n\n  ID Worksheet\n 0 94 commands\n"),
        );
        world.script.twodas.preset(
            "commands",
            sheet(
                "2DA V2.0\n\n  ID AddBehavior AddBehaviorSelf\n\
                 0 1 1 1\n1 13 1 1\n2 20 2 2\n3 25 2 1\n",
            ),
        );
        let (a, b, c) = (wait(1.0), wait(1.0), wait(1.0));
        world.add_command(pc, &a, false, false, Some(-1));
        world.add_command(pc, &b, false, false, Some(-1));
        // The pending wait is not running, so the next wait replaces it.
        assert_eq!(status_of(&a), Status::Cancelled);
        world.tick(0.25);
        assert_eq!(status_of(&b), Status::Running);
        // A running wait is kept; the wait added now is the only one behind it.
        world.add_command(pc, &c, false, false, Some(-1));
        let d = wait(1.0);
        world.add_command(pc, &d, false, false, Some(-1));
        assert_eq!(status_of(&b), Status::Running);
        assert_eq!(status_of(&c), Status::Cancelled);
        assert_eq!(world.command_queue(pc).len(), 2);
        // Move To Point is 2: it clears the running command too.
        let walk = walk_to([5.0, 0.0, 0.0]);
        world.add_command(pc, &walk, false, false, Some(-1));
        assert_eq!(status_of(&b), Status::Cancelled);
        assert_eq!(world.command_queue(pc).len(), 1);
        // Another priority is taken as given: 0 clears nothing.
        let e = wait(1.0);
        world.add_command(pc, &e, false, false, Some(0));
        assert_eq!(world.command_queue(pc).len(), 2);
    }

    #[test]
    fn a_wait_takes_its_time_and_fires_command_complete() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let w = wait(0.5);
        world.add_command(pc, &w, false, false, None);
        // The COMMAND_PENDING signal from adding it is dispatched in the first tick.
        assert_eq!(world.tick(0.25), 1);
        assert_eq!(status_of(&w), Status::Running);
        // The second tick finishes the wait and dispatches COMMAND_COMPLETE.
        assert_eq!(world.tick(0.25), 1);
        assert_eq!(status_of(&w), Status::Done);
        assert_eq!(w.borrow().result, 1);
        assert_eq!(world.tick(1.0), 0);
    }

    #[test]
    fn an_animation_command_reports_what_it_plays_and_for_how_long() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let anim = new_command(
            CommandType::PlayAnimation,
            Body::Animate {
                animation: 640,
                seconds: 2.0,
            },
        );
        world.add_command(pc, &anim, false, false, None);
        assert_eq!(world.playing_animation(pc), None);
        world.tick(0.5);
        let (id, played) = world.playing_animation(pc).expect("playing");
        assert_eq!(id, 640);
        assert!((played - 0.5).abs() < 1e-4, "{played}");
        world.tick(1.4);
        assert!(world.playing_animation(pc).is_some());
        world.tick(0.2);
        assert_eq!(status_of(&anim), Status::Done);
        assert_eq!(world.playing_animation(pc), None);
    }

    #[test]
    fn an_unsheathe_command_draws_the_weapons_and_a_sheathe_puts_them_away() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        assert!(!world.weapons_unsheathed(pc), "sheathed by default");
        let draw = new_command(CommandType::UnsheatheWeapons, Body::Draw { drawn: true });
        world.add_command(pc, &draw, false, false, None);
        world.tick(0.25);
        assert_eq!(status_of(&draw), Status::Done);
        assert_eq!(draw.borrow().result, 1);
        assert!(world.weapons_unsheathed(pc));
        let sheathe = new_command(CommandType::SheatheWeapons, Body::Draw { drawn: false });
        world.add_command(pc, &sheathe, false, false, None);
        world.tick(0.25);
        assert_eq!(status_of(&sheathe), Status::Done);
        assert!(!world.weapons_unsheathed(pc));
    }

    /// Pass 608: a creature in combat counts as drawn (the play view shows its weapons out), and a sheathe command
    /// does not hold while the fight lasts.
    #[test]
    fn a_creature_in_combat_has_its_weapons_drawn() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.rules.creatures.entry(pc).or_default();
        assert!(!world.weapons_unsheathed(pc));
        world.set_combat_state(pc, 1);
        assert!(world.weapons_unsheathed(pc), "in combat");
        world.set_weapons_unsheathed(pc, false);
        assert!(
            world.weapons_unsheathed(pc),
            "a sheathe does not hold in combat"
        );
        world.set_combat_state(pc, 0);
        assert!(!world.weapons_unsheathed(pc), "out of combat, sheathed");
    }

    /// Pass 676: a creature placed with `WeaponsDrawn` (the weapon-set record's byte +10) is not sheathed when its combat
    /// ends (`0x6abbf0` queues the sheathe only when that byte is clear); a draw (`0x6a7f30`) clears the byte, so the
    /// next fight's end sheathes it.
    #[test]
    fn a_creature_placed_with_its_weapons_drawn_is_not_sheathed_when_a_fight_ends() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.set_weapons_unsheathed(pc, true);
        world.rules.creatures.get_mut(&pc).unwrap().kept_drawn = true;
        world.set_combat_state(pc, 1);
        assert!(
            !world.rules.creatures[&pc].kept_drawn,
            "the draw on entering combat clears the byte"
        );
        world.set_combat_state(pc, 0);
        assert!(
            !world.weapons_unsheathed(pc),
            "the first fight's end sheathes it"
        );
        // Placed drawn again (the byte set, no draw since): the leave of a combat state it never entered does nothing
        world.set_weapons_unsheathed(pc, true);
        world.rules.creatures.get_mut(&pc).unwrap().kept_drawn = true;
        world.set_combat_state(pc, 2);
        assert!(
            world.weapons_unsheathed(pc),
            "a state change out of 'no combat' with the byte set keeps the weapons out"
        );
    }

    /// The exe's trigger (setter 0x6ae0a0): a change into combat draws the weapons, a change out of it sheathes them,
    /// also the weapons a script drew outside combat (0x6aba40 draws, 0x6abbf0 sheathes); no change does nothing.
    #[test]
    fn a_change_of_combat_state_draws_and_sheathes_the_weapons() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.rules.creatures.entry(pc).or_default();
        world.set_weapons_unsheathed(pc, true); // CommandUnsheatheWeapons outside combat
        world.set_combat_state(pc, 1);
        assert!(
            world.rules.creatures[&pc].weapons_drawn,
            "drawn by the entry"
        );
        world.set_combat_state(pc, 0);
        assert!(
            !world.rules.creatures[&pc].weapons_drawn,
            "sheathed by the leave"
        );
        world.set_weapons_unsheathed(pc, true);
        world.set_combat_state(pc, 0); // no change: the setter does nothing
        assert!(
            world.weapons_unsheathed(pc),
            "a state set again changes nothing"
        );
    }

    #[test]
    fn a_command_completing_carries_its_type_to_the_scripts() {
        // rules_core's COMMAND_COMPLETE case returns at once when integer 0 is 0.
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let w = wait(0.1);
        world.add_command(pc, &w, false, false, None);
        world.tick(0.1);
        world.tick(0.1);
        assert_eq!(status_of(&w), Status::Done);
        assert_eq!(w.borrow().ty as i32, 13);
    }

    #[test]
    fn time_left_over_in_a_tick_goes_to_the_next_command() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let (a, b) = (wait(0.5), wait(0.5));
        world.add_command(pc, &a, false, false, None);
        world.add_command(pc, &b, false, false, None);
        world.tick(1.0);
        assert_eq!(status_of(&a), Status::Done);
        assert_eq!(status_of(&b), Status::Done);
        assert!(world.command_queue(pc).is_empty());
    }

    #[test]
    fn cancelling_the_running_command_starts_the_next() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let (a, b) = (wait(5.0), wait(0.5));
        world.add_command(pc, &a, false, false, None);
        world.add_command(pc, &b, false, false, None);
        world.tick(0.1);
        let current = world.current_command(pc).unwrap();
        assert!(Rc::ptr_eq(&current, &a));
        assert!(world.cancel_command(pc, &a));
        assert_eq!(status_of(&a), Status::Cancelled);
        world.tick(0.5);
        assert_eq!(status_of(&b), Status::Done);
        assert!(world.previous_command(pc).is_some());
    }

    /// A grid of `columns` by `rows` open cells of 1 m.
    fn open_grid(columns: usize, rows: usize) -> NavMesh {
        let cells = vec![1u8; columns * rows];
        let grid = NavGrid::from_cells(columns, rows, 1.0, [0.0, 0.0, 0.0], cells);
        NavMesh::from_parts(grid, Collision::default())
    }

    #[test]
    fn a_ground_spell_approach_stops_at_casting_range() {
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(24, 10));
        let pc = world.create_fake_pc();
        let point = [19.5, 5.5, 0.0];
        for start in [1.5, 14.5] {
            place(&mut world, pc, [start, 5.5, 0.0]);
            let cmd = new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::PointInRange { point, range: 8.0 }],
                    fast: false,
                    straight: false,
                },
            );
            world.add_command(pc, &cmd, false, false, None);
            for _ in 0..240 {
                world.tick(0.05);
                if status_of(&cmd) == Status::Done {
                    break;
                }
            }
            assert_eq!(cmd.borrow().result, 1);
            let distance = dist2(world.object(pc).unwrap().position, point);
            assert!((distance - (point[0] - start).min(8.0)).abs() < 0.25, "{distance}");
        }
    }

    /// Run `cmd` for `owner` until it is done, and return the closest the walker came to `other`.
    fn closest_approach(world: &mut World, owner: ObjectId, other: ObjectId, cmd: &Handle) -> f32 {
        let mut closest = f32::MAX;
        for _ in 0..600 {
            world.tick(0.05);
            let a = world.object(owner).unwrap().position;
            let b = world.object(other).unwrap().position;
            closest = closest.min(dist2(a, b).sqrt());
            if status_of(cmd) == Status::Done {
                break;
            }
        }
        closest
    }

    #[test]
    fn a_route_goes_round_a_creature_standing_on_it() {
        // The exe stamps every creature into the NAVI cells it plans over (0xa469c0) and charges a detour for each
        // stamped cell (0xa456e0): with room to spare, the walker goes round the creature, not through it
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(20, 11));
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        place(&mut world, pc, [0.5, 5.5, 0.0]);
        place(&mut world, other, [10.0, 5.5, 0.0]);
        let cmd = walk_to([19.5, 5.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        let closest = closest_approach(&mut world, pc, other, &cmd);
        assert_eq!(cmd.borrow().result, 1);
        assert!(closest >= 1.2, "passed {closest:.2} m from the creature");
    }

    #[test]
    fn a_route_goes_through_a_creature_when_there_is_no_way_round() {
        // The cost is a preference, not a wall: in a corridor one cell wide the walker still gets through
        let mut world = crate::world::test_world();
        let mut cells = vec![10u8; 20 * 11];
        for c in 0..20 {
            cells[5 * 20 + c] = 1;
        }
        let grid = NavGrid::from_cells(20, 11, 1.0, [0.0, 0.0, 0.0], cells);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        place(&mut world, pc, [0.5, 5.5, 0.0]);
        place(&mut world, other, [10.0, 5.5, 0.0]);
        let cmd = walk_to([19.5, 5.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        closest_approach(&mut world, pc, other, &cmd);
        assert_eq!(cmd.borrow().result, 1);
        let p = world.object(pc).unwrap().position;
        assert!(dist2(p, [19.5, 5.5, 0.0]) < 1e-3, "{p:?}");
    }

    #[test]
    fn a_ghost_is_not_in_the_way() {
        // SetCreatureIsGhost stamps nothing (0xa62a00 passes the flag to 0xa469c0)
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(20, 11));
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        world.creation.ghosts.insert(other);
        place(&mut world, pc, [0.5, 5.5, 0.0]);
        place(&mut world, other, [10.0, 5.5, 0.0]);
        let cmd = walk_to([19.5, 5.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        let closest = closest_approach(&mut world, pc, other, &cmd);
        assert!(closest < 0.2, "{closest}");
    }

    #[test]
    fn a_walker_in_combat_does_not_go_round_creatures() {
        // A melee approach ends inside the ring of its target, among the other fighters: the walks of a creature in
        // combat keep to their straight routes (the port's rule; the exe's lighter stamps for fighters are not read)
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(20, 11));
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        world.rules.creatures.entry(pc).or_default().combat_state = 1;
        place(&mut world, pc, [0.5, 5.5, 0.0]);
        place(&mut world, other, [10.0, 5.5, 0.0]);
        let cmd = walk_to([19.5, 5.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        let closest = closest_approach(&mut world, pc, other, &cmd);
        assert!(closest < 0.2, "{closest}");
    }

    fn key_walk_to(point: Vec3) -> Handle {
        new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point(point)],
                fast: false,
                straight: true,
            },
        )
    }

    #[test]
    fn a_key_walk_stops_at_a_creature_instead_of_walking_through_it() {
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(20, 11));
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        let other = world.create_fake_pc();
        place(&mut world, pc, [0.5, 5.5, 0.0]);
        place(&mut world, other, [10.0, 5.5, 0.0]);
        let cmd = key_walk_to([19.5, 5.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        let closest = closest_approach(&mut world, pc, other, &cmd);
        // two bodies of max(0.1, 0.6 * 0.35) = 0.21 m
        assert!(
            closest >= 0.41,
            "walked to {closest:.2} m from the creature"
        );
    }

    #[test]
    fn a_straight_walk_of_a_creature_outside_the_party_ignores_bodies() {
        // CommandFly and other scripted straight walks are not the hero's key walk
        let mut world = crate::world::test_world();
        world.set_navmesh(open_grid(20, 11));
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        let flyer = world.create_fake_pc();
        let other = world.create_fake_pc();
        place(&mut world, flyer, [0.5, 8.5, 0.0]);
        place(&mut world, other, [10.0, 8.5, 0.0]);
        let cmd = key_walk_to([19.5, 8.5, 0.0]);
        world.add_command(flyer, &cmd, false, false, None);
        let closest = closest_approach(&mut world, flyer, other, &cmd);
        assert!(closest < 0.2, "{closest}");
    }

    #[test]
    fn creatures_standing_on_the_route_do_not_block_a_walk() {
        // A swarm on the route, enemies and friends alike, costs the walker a detour where there is one and never
        // stops it (the melee ring spreads attackers; it does not wall anybody in)
        let mut world = crate::world::test_world();
        world.set_navmesh(walled_grid());
        let pc = world.create_fake_pc();
        place(&mut world, pc, [0.5, 9.5, 0.0]);
        for i in 0..8 {
            let crowd = world.create_fake_pc();
            place(&mut world, crowd, [2.0 + i as f32, 9.5, 0.0]);
        }
        let goal = [8.5, 9.5, 0.0];
        let cmd = walk_to(goal);
        world.add_command(pc, &cmd, false, false, None);
        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 400 {
            world.tick(0.1);
            ticks += 1;
        }
        assert_eq!(cmd.borrow().result, 1);
        let p = world.object(pc).unwrap().position;
        assert!(dist2(p, goal) < 1e-3, "{p:?}");
    }

    #[test]
    fn a_walk_reaches_its_goal_around_a_wall_on_the_navmesh() {
        let mut world = crate::world::test_world();
        world.set_navmesh(walled_grid());
        let pc = world.create_fake_pc();
        place(&mut world, pc, [1.5, 1.5, 0.0]);
        let goal = [8.5, 1.5, 0.0];
        let cmd = walk_to(goal);
        world.add_command(pc, &cmd, false, false, None);

        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 2000 {
            world.tick(0.05);
            let p = world.object(pc).unwrap().position;
            // The wall is column 5 (x from 5 to 6) for rows 0 to 7: the walker never stands in it.
            assert!(
                !((5.0..6.0).contains(&p[0]) && p[1] < 8.0),
                "walked into the wall at {p:?}"
            );
            ticks += 1;
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1);
        let p = world.object(pc).unwrap().position;
        assert!(
            (p[0] - goal[0]).abs() < 1e-4 && (p[1] - goal[1]).abs() < 1e-4,
            "{p:?}"
        );
        // The straight line is 7 m; going round the wall takes longer than that at running speed.
        assert!(world.now().as_secs_f32() > 7.0 / RUN_SPEED);
    }

    /// A walled grid with a closed door in its wall (column 5, rows 3 to 6) and the door's
    /// placeable in the world. The test opens the door when the walk uses it.
    fn walk_through_a_door(usable: bool, party: bool) -> (World, ObjectId, ObjectId, Handle) {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        if party {
            world.enter_module(pc);
        }
        let door = world.insert(Object::new(crate::world::object_type::PLACEABLE, "door"));
        let placed = world.object_mut(door).expect("door");
        placed.usable = usable;
        placed.active = true;
        let mut cells = vec![1u8; 100];
        for row in (0..10).filter(|r| !(3..7).contains(r)) {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], cells);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        world.set_placeable_box(door, [5.0, 3.0, 0.0], [6.0, 7.0, 2.0], true, true, None);
        place(&mut world, pc, [1.5, 4.5, 0.0]);
        let cmd = walk_to([8.5, 4.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        (world, pc, door, cmd)
    }

    #[test]
    fn route_refresh_keeps_the_footprint_and_rechecks_world_changes() {
        let (mut world, _, door, _) = walk_through_a_door(true, true);
        let cell = (5, 4);
        let mesh = |world: &World| world.actions.navmesh_for(world.current_area()).unwrap().clone();

        let initial = mesh(&world);
        assert_eq!(initial.door_at(cell), Some(door));
        world.refresh_door_routing();
        assert_eq!(mesh(&world), initial);

        let object = world.object_mut(door).unwrap();
        object.overrides.placeable_state = Some(crate::placeable::LOCKED_STATE);
        world.refresh_door_routing();
        assert_eq!(mesh(&world).door_at(cell), None);
        assert!(!mesh(&world).is_walkable([5.5, 4.5, 0.0]));

        world.object_mut(door).unwrap().active = false;
        world.refresh_door_routing();
        assert!(mesh(&world).is_walkable([5.5, 4.5, 0.0]));

        let object = world.object_mut(door).unwrap();
        object.active = true;
        object.overrides.placeable_state = None;
        world.refresh_door_routing();
        assert_eq!(mesh(&world), initial);
    }

    #[test]
    fn a_party_member_walks_through_a_closed_door_by_using_it() {
        let (mut world, pc, door, cmd) = walk_through_a_door(true, true);
        let mut opened = false;
        for _ in 0..2000 {
            world.tick(0.05);
            if !opened && world.dispatched.contains(&(door, EventType::USE)) {
                // The door's script opens it: its box stops blocking.
                world.set_placeable_blocking(door, false);
                opened = true;
            }
            if status_of(&cmd) == Status::Done {
                break;
            }
        }
        assert!(opened, "the walk used the door");
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1);
        assert!(world.object(pc).unwrap().position[0] > 6.0);
    }

    #[test]
    fn a_walk_does_not_use_a_door_that_is_not_usable_or_not_the_party() {
        for (usable, party) in [(false, true), (true, false)] {
            let (mut world, _, door, cmd) = walk_through_a_door(usable, party);
            for _ in 0..500 {
                world.tick(0.05);
            }
            assert!(
                !world.dispatched.contains(&(door, EventType::USE)),
                "usable {usable}, party {party}: no use"
            );
            assert_eq!(status_of(&cmd), Status::Done);
            assert_eq!(cmd.borrow().result, 0, "usable {usable}, party {party}");
        }
    }

    /// A placeable that a script deactivates (SetObjectActive 0) stops blocking the walk: the ruined temple's
    /// `urn200ip_wall` stands across the arrival's way and the arrival script switches it off. A box that is
    /// set blocking walls the walk off while the placeable is active, and the walk goes through once it is not.
    #[test]
    fn an_inactive_placeable_does_not_block_the_walk() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let wall = world.insert(Object::new(crate::world::object_type::PLACEABLE, "wall"));
        world.object_mut(wall).expect("wall").active = true;
        // An open grid with a placeable box across column 5, whole height.
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        world.set_placeable_box(wall, [5.0, 0.0, 0.0], [6.0, 10.0, 2.0], true, false, None);
        place(&mut world, pc, [1.5, 4.5, 0.0]);

        let blocked = walk_to([8.5, 4.5, 0.0]);
        world.add_command(pc, &blocked, false, false, None);
        for _ in 0..800 {
            world.tick(0.05);
        }
        assert_eq!(status_of(&blocked), Status::Done);
        assert_eq!(
            blocked.borrow().result,
            0,
            "the active box walls the walk off"
        );

        world.debug_set_object_active(wall, false);
        let open = walk_to([8.5, 4.5, 0.0]);
        world.add_command(pc, &open, false, false, None);
        for _ in 0..800 {
            world.tick(0.05);
            if status_of(&open) == Status::Done {
                break;
            }
        }
        assert_eq!(status_of(&open), Status::Done);
        assert_eq!(
            open.borrow().result,
            1,
            "the inactive placeable does not block"
        );
    }

    /// A click on a usable placeable sends PLACEABLE_ONCLICK (78) to it, with the clicker as the creator
    /// (`Placeable::click` in the exe). A script that queues nothing for the clicker leaves the queue alone.
    #[test]
    fn a_click_on_a_placeable_sends_onclick_with_the_clicker_as_creator() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let chest = world.insert(Object::new(crate::world::object_type::PLACEABLE, "chest"));
        world.object_mut(chest).expect("chest").usable = true;
        let queued = world.click_placeable(pc, chest);
        assert!(world
            .dispatched
            .contains(&(chest, EventType::PLACEABLE_ONCLICK)));
        assert!(!queued, "no script queued a command for the clicker");
        assert!(world.command_queue(pc).is_empty());
    }

    /// Pass 751: a click sends CLICK (15) to the placeable before PLACEABLE_ONCLICK.
    #[test]
    fn a_click_on_a_placeable_also_sends_click() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let chest = world.insert(Object::new(crate::world::object_type::PLACEABLE, "chest"));
        world.click_placeable(pc, chest);
        let at = |kind| world.dispatched.iter().position(|&e| e == (chest, kind));
        assert!(at(EventType::CLICK).unwrap() < at(EventType::PLACEABLE_ONCLICK).unwrap());
    }

    /// Pass 751: a walk stopped by a closed door sends BLOCKED (10) to the walker.
    #[test]
    fn a_walk_stopped_by_a_door_sends_blocked_to_the_walker() {
        let (mut world, pc, _door, _cmd) = walk_through_a_door(true, true);
        for _ in 0..200 {
            world.tick(0.05);
        }
        assert!(world.dispatched.contains(&(pc, EventType::BLOCKED)));
    }

    #[test]
    fn a_scripted_use_delivers_its_requested_interaction() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let door = world.insert(Object::new(crate::world::object_type::PLACEABLE, "exit"));
        for requested in [15, 0] {
            let cmd = new_command(CommandType::UseObject, Body::Use { target: door });
            cmd.borrow_mut().ints.insert(0, requested);
            world.add_command(pc, &cmd, false, false, None);
            world.tick(0.05);
            assert_eq!(status_of(&cmd), Status::Done);
            assert_eq!(world.game.int(door, PLACEABLE_ACTION), requested);
        }
    }

    /// Pass 751: a use that leaves a locked chest locked sends LOCKED (22) and FAIL_TO_OPEN (13) to it; the lock
    /// coming off sends UNLOCKED (23) (queued, as the script that sets the state is running).
    #[test]
    fn a_use_of_a_locked_chest_sends_locked_and_fail_to_open_and_the_unlock_sends_unlocked() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let chest = world.insert(Object::new(crate::world::object_type::PLACEABLE, "chest"));
        {
            let object = world.object_mut(chest).expect("chest");
            object.usable = true;
            object.position = [3.5, 3.5, 0.0];
        }
        world.set_placeable_state(chest, crate::placeable::LOCKED_STATE);
        place(&mut world, pc, [3.0, 3.0, 0.0]);
        let cmd = new_command(CommandType::UseObject, Body::Use { target: chest });
        world.add_command(pc, &cmd, false, false, None);
        for _ in 0..200 {
            world.tick(0.05);
            if status_of(&cmd) == Status::Done {
                break;
            }
        }
        assert!(world.dispatched.contains(&(chest, EventType::USE)));
        assert!(world.dispatched.contains(&(chest, EventType::LOCKED)));
        assert!(world.dispatched.contains(&(chest, EventType::FAIL_TO_OPEN)));
        while world.queue.pop_signal().is_some() {}
        world.set_placeable_state(chest, 0);
        let signal = world.queue.pop_signal().expect("UNLOCKED is queued");
        assert_eq!(signal.event.event_type, EventType::UNLOCKED);
        assert_eq!(signal.event.recipient(), chest);
    }

    /// Pass 751: a walker that reaches the waypoint it was sent to gets REACHED_WAYPOINT (79); a point goal sends none.
    #[test]
    fn a_walker_reaching_a_waypoint_gets_reached_waypoint() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let waypoint = world.insert(Object::new(crate::world::object_type::WAYPOINT, "wp"));
        world.object_mut(waypoint).expect("waypoint").position = [4.5, 2.5, 0.0];
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        place(&mut world, pc, [1.5, 2.5, 0.0]);
        let point = walk_to([2.5, 2.5, 0.0]);
        world.add_command(pc, &point, false, false, None);
        for _ in 0..100 {
            world.tick(0.05);
        }
        assert!(!world
            .dispatched
            .contains(&(pc, EventType::REACHED_WAYPOINT)));
        let cmd = new_command(
            CommandType::MoveToObject,
            Body::Walk {
                goals: vec![Goal::Object {
                    target: waypoint,
                    range: 0.5,
                }],
                fast: true,
                straight: false,
            },
        );
        world.add_command(pc, &cmd, false, false, None);
        for _ in 0..400 {
            world.tick(0.05);
            if status_of(&cmd) == Status::Done {
                break;
            }
        }
        assert_eq!(cmd.borrow().result, 1);
        assert!(world
            .dispatched
            .contains(&(pc, EventType::REACHED_WAYPOINT)));
    }

    /// Using a placeable whose own footprint is solid (a chest, a raised entrance): the planner cannot
    /// stand in it, so the route ends at the nearest cell, and the use goes ahead from there when that
    /// cell is within use range of the placeable.
    #[test]
    fn a_use_of_a_solid_placeable_goes_ahead_from_the_nearest_cell_in_range() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let chest = world.insert(Object::new(crate::world::object_type::PLACEABLE, "chest"));
        {
            let object = world.object_mut(chest).expect("chest");
            object.usable = true;
            object.position = [7.5, 5.5, 0.0];
        }
        let grid = NavGrid::from_cells(14, 12, 1.0, [0.0; 3], vec![1u8; 14 * 12]);
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        world.set_placeable_box(chest, [6.5, 4.5, 0.0], [8.5, 6.5, 2.0], true, false, None);
        place(&mut world, pc, [1.5, 5.5, 0.0]);
        let cmd = new_command(CommandType::UseObject, Body::Use { target: chest });
        world.add_command(pc, &cmd, false, false, None);
        for _ in 0..2000 {
            world.tick(0.05);
            if status_of(&cmd) == Status::Done {
                break;
            }
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1, "the use went ahead");
        assert!(world.dispatched.contains(&(chest, EventType::USE)));
        let p = world.object(pc).unwrap().position;
        assert!(p[0] < 6.5, "the walker stands in front of the chest: {p:?}");
    }

    #[test]
    fn a_use_is_in_range_at_the_footprint_of_a_placeable_not_only_its_centre() {
        // The exe approaches a placeable at its footprint, not at its centre (exe 0x74f240 measures the
        // approach from the footprint box of 0x74dfb0). The top ballista of Fort Drakon's roof has its
        // centre at (50.7,-112.8) and a box whose north edge is at y -109.1: a walker 0.4 m off that edge
        // stands 4.1 m from the centre and must count as in range.
        let mut world = crate::world::test_world();
        let ballista = world.insert(Object::new(
            crate::world::object_type::PLACEABLE,
            "cli220ip_ballista_top",
        ));
        world.object_mut(ballista).expect("ballista").position = [50.7, -112.8, 0.0];
        world.set_placeable_box(
            ballista,
            [48.0, -114.6, 0.0],
            [52.2, -109.1, 2.0],
            true,
            false,
            None,
        );
        let goal = Goal::Object {
            target: ballista,
            range: USE_RANGE,
        };
        let pc = world.create_fake_pc();
        place(&mut world, pc, [50.8, -108.7, 0.0]);
        let me = world.object(pc).unwrap().position;
        assert!(
            world.in_use_range(me, &goal),
            "0.4 m off the footprint is in range"
        );
        place(&mut world, pc, [50.8, -104.0, 0.0]);
        let me = world.object(pc).unwrap().position;
        assert!(
            !world.in_use_range(me, &goal),
            "5 m off the footprint is not in range"
        );
    }

    /// Pass 254: a goal nobody can stand on (inside a wall) is moved to the nearest standable point by the exe
    /// (0x73e370), so the order ends done next to the wall; a goal that can be stood on but not reached still fails.
    #[test]
    fn a_walk_to_a_goal_inside_a_wall_ends_done_beside_it() {
        let mut world = crate::world::test_world();
        world.set_navmesh(walled_grid());
        let pc = world.create_fake_pc();
        place(&mut world, pc, [1.5, 1.5, 0.0]);
        let cmd = walk_to([5.5, 2.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        for _ in 0..400 {
            world.tick(0.1);
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1, "done beside the wall");
        let p = world.object(pc).unwrap().position;
        assert!(dist2(p, [5.5, 2.5, 0.0]) <= SNAP_GOAL, "{p:?}");
    }

    #[test]
    fn a_walk_with_no_path_fails() {
        let mut cells = vec![1u8; 100];
        for row in 0..10 {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], cells);
        let mut world = crate::world::test_world();
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        place(&mut world, pc, [1.5, 1.5, 0.0]);
        let cmd = walk_to([8.5, 1.5, 0.0]);
        world.add_command(pc, &cmd, false, false, None);
        // The walk goes to the nearest point it can reach (the wall's near side), then fails.
        for _ in 0..200 {
            world.tick(0.1);
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 0);
        let p = world.object(pc).unwrap().position;
        assert!(p[0] < 5.0 && p[0] > 3.0, "stops by the wall: {p:?}");
    }

    /// Pass 782: a walk the party leader cannot finish says "cannot do" (`ss_types` 30), as one queued sound set entry.
    #[test]
    fn a_failed_walk_of_the_leader_plays_cannot_do() {
        let mut cells = vec![1u8; 100];
        for row in 0..10 {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], cells);
        let mut world = crate::world::test_world();
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world
            .game
            .set(pc, "SoundSet", nwscript::Variable::String("ss_test".into()));
        place(&mut world, pc, [1.5, 1.5, 0.0]);
        world.add_command(pc, &walk_to([8.5, 1.5, 0.0]), false, false, None);
        for _ in 0..200 {
            world.tick(0.1);
        }
        let asked = world.take_sound_requests().into_iter().any(|r| {
            matches!(r, crate::game_state::SoundRequest::PlaySet { entry: 30, object, .. } if object == pc)
        });
        assert!(asked, "the leader's failed walk queues CANNOT DO");
    }

    #[test]
    fn a_failed_continuous_steering_walk_is_silent() {
        let mut cells = vec![1u8; 100];
        for row in 0..10 {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], cells);
        let mut world = crate::world::test_world();
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world.game.set(pc, "SoundSet", nwscript::Variable::String("ss_test".into()));
        place(&mut world, pc, [4.0, 1.5, 0.0]);
        let cmd = new_command(CommandType::MoveToLocation, Body::Walk {
            goals: vec![Goal::Point([8.5, 1.5, 0.0])], fast: false, straight: true,
        });
        cmd.borrow_mut().silent_walk_failure = true;
        world.add_command(pc, &cmd, false, false, None);
        for _ in 0..200 { world.tick(0.1); }
        assert_eq!(cmd.borrow().result, 0);
        assert!(!world.take_sound_requests().into_iter().any(|r| {
            matches!(r, crate::game_state::SoundRequest::PlaySet { entry: 30, object, .. } if object == pc)
        }));
    }

    /// Pass 671: the speed of a move follows the exe's controller (`0xa63120`): the combat column in the combat
    /// stance whatever the mode, else the walk or the run column; a column of 0 keeps the port's constants.
    #[test]
    fn a_moves_speed_is_the_rows_column_for_its_stance_and_mode() {
        let human = Speeds {
            walk: 1.54,
            run: 6.0,
            combat: 4.66,
            strafe: 3.0,
        };
        assert_eq!(human.of_move(false, false), 1.54);
        assert_eq!(human.of_move(true, false), 6.0);
        assert_eq!(human.of_move(false, true), 4.66);
        assert_eq!(human.of_move(true, true), 4.66);
        let none = Speeds {
            walk: 0.0,
            run: 0.0,
            combat: 0.0,
            strafe: 0.0,
        };
        assert_eq!(none.of_move(false, false), WALK_SPEED);
        assert_eq!(none.of_move(true, false), RUN_SPEED);
        assert_eq!(none.of_move(true, true), RUN_SPEED);
    }

    /// Pass 741: the pace eases at 8 m/s^2 (`0xa635d0`), up and down, and the walk's average pace is the ramp's.
    #[test]
    fn the_pace_eases_towards_its_target_at_eight_metres_per_second_squared() {
        let (average, end) = eased_pace(0.0, 4.66, 0.25);
        assert_eq!(end, 2.0);
        assert_eq!(average, 1.0);
        let (average, end) = eased_pace(0.0, 1.54, 1.0);
        assert_eq!((average, end), (0.77, 1.54));
        let (_, end) = eased_pace(6.0, 1.54, 0.25);
        assert_eq!(end, 4.0);
        assert_eq!(eased_pace(3.0, 3.0, 0.5), (3.0, 3.0));
    }

    #[test]
    fn a_walk_without_a_navmesh_goes_straight_at_walking_speed() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        place(&mut world, pc, [0.0, 0.0, 0.0]);
        let cmd = new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point([5.0, 0.0, 0.0])],
                fast: false,
                straight: false,
            },
        );
        world.add_command(pc, &cmd, false, false, None);
        world.tick(1.0);
        let p = world.object(pc).unwrap().position;
        assert!((p[0] - WALK_SPEED).abs() < 1e-4, "{p:?}");
        assert_eq!(status_of(&cmd), Status::Running);
    }

    /// Pass 657: a `MOVEMENT_SPEED` effect (effect type 9) scales the pace by its engine float 1, as the stealth skill
    /// builds it (`skill_stealth` 0x1117: 0.6, plus 0.2 per talent rank). Before, the float was never read.
    #[test]
    fn a_movement_speed_effect_slows_a_walk_by_its_factor() {
        use crate::rules::effects::{
            DurationType, EffectSpec, MOVEMENT_SPEED, MOVEMENT_SPEED_DEBUFF,
        };
        // Pass 765: the debuff (type 11, Blizzard, Grease, the monster slows) scales the pace the same way
        for kind in [MOVEMENT_SPEED, MOVEMENT_SPEED_DEBUFF] {
            let mut world = crate::world::test_world();
            let pc = world.create_fake_pc();
            assert!(world.ensure_creature(pc));
            place(&mut world, pc, [0.0, 0.0, 0.0]);
            let mut spec = EffectSpec::new(kind, DurationType::Temporary, 30.0, pc);
            spec.payload.engine.floats.insert(1, 0.6);
            world.apply_effect(pc, spec);
            let cmd = new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point([5.0, 0.0, 0.0])],
                    fast: false,
                    straight: false,
                },
            );
            world.add_command(pc, &cmd, false, false, None);
            world.tick(1.0);
            let p = world.object(pc).unwrap().position;
            assert!((p[0] - 0.6 * WALK_SPEED).abs() < 1e-3, "{p:?}");
        }
    }

    #[test]
    fn a_walker_faces_its_direction_of_travel() {
        let mut world = crate::world::test_world();
        for (goal, travel) in [
            ([5.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
            ([0.0, -5.0, 0.0], [0.0, -1.0, 0.0]),
        ] {
            let pc = world.create_fake_pc();
            place(&mut world, pc, [0.0, 0.0, 0.0]);
            let cmd = new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point(goal)],
                    fast: false,
                    straight: true,
                },
            );
            world.add_command(pc, &cmd, false, false, None);
            world.tick(0.1);
            let f = crate::facing::forward(world.object(pc).unwrap().orientation);
            assert!((f[0] - travel[0]).abs() < 1e-4, "{goal:?}: {f:?}");
            assert!((f[1] - travel[1]).abs() < 1e-4, "{goal:?}: {f:?}");
        }
    }

    /// Pass 739: Move Away respects a hold (`commands` row 16 `RespectHoldPosition`): a held walker told to back off stays
    /// put and the order ends -9; without the hold it walks (the test above). Needs the install's `commands` table, or reads as
    /// respecting it (the table-less default), so it runs without one.
    #[test]
    fn a_held_follower_does_not_back_off() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        let walker = world.create_fake_pc();
        place(&mut world, target, [0.0, 0.0, 0.0]);
        place(&mut world, walker, [3.0, 0.0, 0.0]);
        world.party_held.push(walker);
        let cmd = new_command(
            CommandType::MoveAwayFromObject,
            Body::Walk {
                goals: vec![Goal::Away {
                    target,
                    distance: 13.0,
                }],
                fast: true,
                straight: true,
            },
        );
        world.add_command(walker, &cmd, false, false, None);
        for _ in 0..20 {
            world.tick(0.1);
        }
        assert_eq!(world.object(walker).unwrap().position[0], 3.0);
        assert_eq!(cmd.borrow().result, -9);
    }

    #[test]
    fn a_walk_away_ends_its_distance_from_the_target_not_from_the_walker() {
        // CommandMoveAwayFromObject(target, 13): the scripts order it when the walker is nearer
        // than 13 m (rules_core 0x2997E), and the point is 13 m from the target on the walker's
        // side. A walker 3 m from the target ends 13 m from it, not 16 m.
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        let walker = world.create_fake_pc();
        place(&mut world, target, [0.0, 0.0, 0.0]);
        place(&mut world, walker, [3.0, 0.0, 0.0]);
        let cmd = new_command(
            CommandType::MoveAwayFromObject,
            Body::Walk {
                goals: vec![Goal::Away {
                    target,
                    distance: 13.0,
                }],
                fast: true,
                straight: true,
            },
        );
        world.add_command(walker, &cmd, false, false, None);
        for _ in 0..200 {
            world.tick(0.1);
        }
        assert_eq!(status_of(&cmd), Status::Done);
        let p = world.object(walker).unwrap().position;
        let from_target = (p[0] * p[0] + p[1] * p[1]).sqrt();
        assert!(
            (from_target - 13.0).abs() < 0.05,
            "the walker stopped {from_target} m from the target, not 13 m: {p:?}"
        );
    }

    #[test]
    fn set_facing_turns_the_forward_vector_and_gets_back_the_angle() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.set_facing(pc, 30.0);
        // The default flag reads back what was set; the flag-0 read is the mirror, 180 - 30.
        assert!((world.facing_of(pc).unwrap() - 30.0).abs() < 1e-3);
        let f = crate::facing::forward(world.object(pc).unwrap().orientation);
        assert!(
            (f[0] + 0.5).abs() < 1e-4 && (f[1] + 0.866_025).abs() < 1e-4,
            "{f:?}"
        );
    }

    #[test]
    fn modifier_appends_then_restores_replacement() {
        let mut world = crate::world::test_world();
        let owner = world.create_fake_pc();
        let order = || new_command(CommandType::Attack, Body::Attack { target: owner });
        world.add_command(owner, &order(), true, false, None);
        world.with_queue_modifier(true, |w| w.add_player_ability_command(owner, &order()));
        assert_eq!(world.command_queue(owner).len(), 2);
        world.add_player_ability_command(owner, &order());
        assert_eq!(world.command_queue(owner).len(), 1);
    }

    #[test]
    fn player_ability_replaces_the_running_approach_but_keeps_a_committed_swing() {
        for swung in [false, true] {
            let mut world = crate::world::test_world();
            let owner = world.create_fake_pc();
            let enemy = world.create_fake_pc();
            world.set_party(vec![owner]);
            let attack = new_command(CommandType::Attack, Body::Attack { target: enemy });
            world.add_command(owner, &attack, true, false, None);
            attack.borrow_mut().status = Status::Running;
            attack.borrow_mut().run.swung = swung;
            let pending = new_command(CommandType::Attack, Body::Attack { target: enemy });
            world.add_command(owner, &pending, true, false, None);

            world.use_ability_at(owner, 10601, [4.0, 0.0, 0.0]).unwrap();
            let queue = world.command_queue(owner);
            assert_eq!(queue.len(), 1 + usize::from(swung));
            assert_eq!(status_of(&pending), Status::Cancelled);
            assert_eq!(status_of(&attack), if swung { Status::Running } else { Status::Cancelled });
            assert!(matches!(queue.last().unwrap().borrow().body, Body::Ability(_)));
        }
    }

    #[test]
    fn an_attack_walks_into_range_then_finishes_after_its_swing() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, target, [6.0, 0.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);

        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 500 {
            world.tick(0.1);
            ticks += 1;
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1);
        // The attacker stands on its slot of the target's melee ring, 1.3 m from it
        let p = world.object(attacker).unwrap().position;
        let gap = (p[0] - 6.0).hypot(p[1]);
        assert!((gap - crate::melee::BASE_RADIUS).abs() < 0.05, "{p:?}");
        assert!(world.rules.creatures[&attacker].action.is_none());
    }

    #[test]
    fn an_attacker_within_reach_swings_before_it_reaches_its_slot() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        // 2.0 m between the centres is inside the exe's reach (1.5 m and the two body radii, exe 0x6a8380), but
        // 0.7 m short of the slot on the ring at 1.3 m
        place(&mut world, target, [2.0, 0.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        world.tick(0.1);
        assert!(
            world
                .rules
                .creatures
                .get(&attacker)
                .is_some_and(|c| c.action.is_some()),
            "the attacker walked instead of swinging"
        );
    }

    /// A held follower whose attack respects the hold does not walk to a target out of its reach: the order ends at
    /// once with -9 and the follower stands where it was.
    #[test]
    fn a_held_fighter_out_of_reach_does_not_walk_to_its_target() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, target, [6.0, 0.0, 0.0]);
        world.party_held.push(attacker);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        for _ in 0..50 {
            world.tick(0.1);
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, -9);
        assert_eq!(world.object(attacker).unwrap().position, [0.0, 0.0, 0.0]);
    }

    /// Pass 732: Use Ability respects a hold as Attack does (both rows' `RespectHoldPosition` is 1): a held follower does not
    /// walk to a target out of the ability's reach, and the order ends with -9; a free one walks. The install's table is not
    /// loaded here, and a missing row reads as respecting the hold.
    #[test]
    fn a_held_caster_does_not_walk_to_its_target_for_an_ability() {
        for held in [true, false] {
            let mut world = crate::world::test_world();
            let caster = world.create_fake_pc();
            let target = world.create_fake_pc();
            place(&mut world, caster, [0.0, 0.0, 0.0]);
            place(&mut world, target, [40.0, 0.0, 0.0]);
            if held {
                world.party_held.push(caster);
            }
            let usage = crate::abilities::AbilityUse {
                ability: 100_000,
                target,
                location: None,
            };
            let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
            world.add_command(caster, &cmd, false, false, None);
            for _ in 0..10 {
                world.tick(0.1);
            }
            let x = world.object(caster).unwrap().position[0];
            if held {
                assert_eq!(status_of(&cmd), Status::Done);
                assert_eq!(cmd.borrow().result, -9);
                assert_eq!(x, 0.0);
            } else {
                assert!(x > 0.0, "a free caster walks: {x}");
            }
        }
    }

    /// A held follower swings at a target in reach from where it stands, without walking to its slot, and the order ends
    /// with the swing (result 1).
    #[test]
    fn a_held_fighter_in_reach_swings_where_it_stands() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, target, [2.0, 0.0, 0.0]);
        world.party_held.push(attacker);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 500 {
            world.tick(0.1);
            ticks += 1;
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1);
        assert_eq!(world.object(attacker).unwrap().position, [0.0, 0.0, 0.0]);
    }

    /// A fake creature with a bow (base item 19, `Range` 45) in its main hand: the ranged branch of an attack.
    fn give_a_bow(world: &mut World, owner: ObjectId) {
        use crate::rules::items::{BaseItemDef, Item};
        world.rules.tables.base_items.insert(
            19,
            BaseItemDef {
                id: 19,
                item_type: 6,
                equippable_slots: 1,
                range: 45.0,
                ..Default::default()
            },
        );
        let bow = ObjectId(0x7001);
        world.rules.items.insert(
            bow,
            Item {
                base_item: 19,
                ..Default::default()
            },
        );
        let creature = world.rules.creatures.entry(owner).or_default();
        creature.inventory.carried.push(bow);
        assert!(creature
            .inventory
            .equip(bow, crate::rules::items::slot::MAIN_HAND));
    }

    /// A held archer shoots a target within its bow's range from where it stands, and one beyond the range ends the
    /// order with -9 without a step (the ranged branch of the hold, pass 638).
    #[test]
    fn a_held_archer_shoots_in_range_and_does_not_walk_out_of_it() {
        for (x, result) in [(5.0, 1), (80.0, -9)] {
            let mut world = crate::world::test_world();
            let attacker = world.create_fake_pc();
            let target = world.create_fake_pc();
            give_a_bow(&mut world, attacker);
            place(&mut world, attacker, [0.0, 0.0, 0.0]);
            place(&mut world, target, [x, 0.0, 0.0]);
            world.party_held.push(attacker);
            let cmd = new_command(CommandType::Attack, Body::Attack { target });
            world.add_command(attacker, &cmd, false, false, None);
            let mut ticks = 0;
            while status_of(&cmd) != Status::Done && ticks < 500 {
                world.tick(0.1);
                ticks += 1;
            }
            assert_eq!(status_of(&cmd), Status::Done, "target at {x}");
            assert_eq!(cmd.borrow().result, result, "target at {x}");
            assert_eq!(world.object(attacker).unwrap().position, [0.0, 0.0, 0.0]);
        }
    }

    /// Pass 722: each shot of a bow takes one arrow off the quiver in slot 2 (exe `0x6a6740`), and when the last is gone
    /// a fresh stack of arrows takes its place (`0x6a0750`, the equip handler's call), so an archer never runs dry.
    #[test]
    fn a_shot_takes_an_arrow_off_the_stack_and_the_last_one_makes_a_fresh_stack() {
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = crate::world::test_world();
        let archer = world.create_fake_pc();
        let target = world.create_fake_pc();
        give_a_bow(&mut world, archer);
        place(&mut world, archer, [0.0, 0.0, 0.0]);
        place(&mut world, target, [20.0, 0.0, 0.0]);
        // the bow's Ammo is the arrow (27), a stack of 99
        world
            .rules
            .tables
            .base_items
            .get_mut(&19)
            .expect("bow")
            .ammo = 27;
        world.rules.tables.base_items.insert(
            27,
            BaseItemDef {
                id: 27,
                item_type: 7,
                equippable_slots: 1 << slot::RANGED_AMMO,
                max_stack: 99,
                ..Default::default()
            },
        );
        let bow = world.rules.weapon_item(archer, 1).expect("the bow");
        world.make_ammunition(archer, bow);
        let (quiver, stack) = world.ammunition_of(archer).expect("arrows");
        assert_eq!(stack, 99);
        assert_eq!(
            world
                .inventory_of(archer)
                .and_then(|i| i.equipped.get(&slot::RANGED_AMMO).copied()),
            Some(quiver)
        );
        world.spend_ammunition(archer);
        assert_eq!(world.ammunition_of(archer), Some((quiver, 98)));
        world.set_item_stack(quiver, 1);
        world.spend_ammunition(archer);
        let (fresh, count) = world.ammunition_of(archer).expect("a fresh stack");
        assert_ne!(fresh, quiver, "the spent stack is gone");
        assert_eq!(count, 99);
        // a creature with no ranged weapon has nothing to spend
        let walker = world.create_fake_pc();
        world.spend_ammunition(walker);
        assert_eq!(world.ammunition_of(walker), None);
    }

    /// Control: the same archer, not held, walks to a target beyond its range.
    #[test]
    fn an_archer_that_is_not_held_walks_into_range() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        give_a_bow(&mut world, attacker);
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, target, [80.0, 0.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        for _ in 0..30 {
            world.tick(0.1);
        }
        assert_ne!(world.object(attacker).unwrap().position, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn six_attackers_on_one_target_stand_on_six_different_slots() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        place(&mut world, target, [0.0, 0.0, 0.0]);
        let attackers: Vec<ObjectId> = (0..6)
            .map(|i| {
                let a = world.create_fake_pc();
                // All six come from the same side
                place(&mut world, a, [6.0, 0.1 * i as f32, 0.0]);
                let cmd = new_command(CommandType::Attack, Body::Attack { target });
                world.add_command(a, &cmd, false, false, None);
                a
            })
            .collect();
        for _ in 0..100 {
            world.tick(0.1);
        }
        let spots: Vec<Vec3> = attackers
            .iter()
            .map(|&a| world.object(a).unwrap().position)
            .collect();
        for (i, a) in spots.iter().enumerate() {
            let radius = a[0].hypot(a[1]);
            assert!((radius - crate::melee::BASE_RADIUS).abs() < 0.1, "{a:?}");
            for b in &spots[i + 1..] {
                assert!(
                    dist2(*a, *b) > 0.3,
                    "two attackers share a spot: {a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn an_attacker_waits_outside_a_full_ring_and_goes_in_when_a_slot_frees() {
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        place(&mut world, target, [0.0, 0.0, 0.0]);
        // 40 slots, 2 per human-sized attacker: 20 fill the ring
        let mut crowd = Vec::new();
        for i in 0..20 {
            let a = world.create_fake_pc();
            let angle = i as f32 * std::f32::consts::TAU / 20.0;
            place(&mut world, a, [3.0 * angle.cos(), 3.0 * angle.sin(), 0.0]);
            let cmd = new_command(CommandType::Attack, Body::Attack { target });
            world.add_command(a, &cmd, false, false, None);
            assert!(matches!(
                world.melee_place(a, target),
                Some(crate::melee::Place::Slot(_))
            ));
            crowd.push(a);
        }
        let late = world.create_fake_pc();
        place(&mut world, late, [4.0, 0.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(late, &cmd, false, false, None);
        match world.melee_place(late, target) {
            Some(crate::melee::Place::Wait(p)) => {
                let r = p[0].hypot(p[1]);
                assert!(r > crate::melee::BASE_RADIUS + 1.0, "{p:?}");
            }
            other => panic!("expected to wait, got {other:?}"),
        }
        // One of the crowd dies: its slots free up
        world.script.state.mark_dead(crowd[0], true);
        assert!(matches!(
            world.melee_place(late, target),
            Some(crate::melee::Place::Slot(_))
        ));
    }

    #[test]
    fn attackers_of_a_dragon_stand_at_its_feet_not_at_its_body() {
        use crate::melee::ExtraRing;
        let mut world = crate::world::test_world();
        let target = world.create_fake_pc();
        place(&mut world, target, [0.0, 0.0, 0.0]);
        // The four feet of the dragon's rings (data of appearance 66): hooks at (+-3.93, 2.60) and (+-2.07, -1.65)
        let appearance = crate::script::funcs_state::appearance_of(&world, target);
        let ring = |body_part, start, end| ExtraRing {
            body_part,
            radius: 0.3,
            update_always: true,
            disabled: (start, end),
        };
        world.melee.extras.insert(
            appearance,
            vec![
                ring(40, 180.0, 270.0),
                ring(41, 90.0, 180.0),
                ring(42, -90.0, 0.0),
                ring(43, 0.0, 90.0),
            ],
        );
        // An attacker on the front right comes to the front right foot's ring, 1.6 m from the hook
        let a = world.create_fake_pc();
        place(&mut world, a, [6.0, 4.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(a, &cmd, false, false, None);
        let Some(crate::melee::Place::Slot(p)) = world.melee_place(a, target) else {
            panic!("expected a slot");
        };
        let radius = crate::melee::BASE_RADIUS + 0.3;
        let at = |hook: [f32; 2]| (p[0] - hook[0]).hypot(p[1] - hook[1]);
        // The creature's own facing is the default (its model +Y is world +Y when the orientation is the identity)
        let near = [
            [3.9271, 2.6048],
            [-3.9271, 2.6048],
            [2.0662, -1.649],
            [-2.0662, -1.649],
        ]
        .iter()
        .any(|h| (at(*h) - radius).abs() < 0.05);
        assert!(near, "{p:?} is on no foot's ring");
        // Its place is outside the dragon's body ring (1.3 m round the root)
        assert!(p[0].hypot(p[1]) > 2.0, "{p:?}");
        // A second attacker takes another run, a repeated ask keeps the first
        assert_eq!(
            world.melee_place(a, target),
            Some(crate::melee::Place::Slot(p))
        );
        let b = world.create_fake_pc();
        place(&mut world, b, [6.0, 4.5, 0.0]);
        world.add_command(b, &cmd, false, false, None);
        let Some(crate::melee::Place::Slot(q)) = world.melee_place(b, target) else {
            panic!("expected a slot");
        };
        assert!((p[0] - q[0]).hypot(p[1] - q[1]) > 0.2, "{p:?} {q:?}");
    }

    #[test]
    fn an_attack_that_ends_without_a_swing_is_reported_as_failed() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        world.script.state.mark_dead(target, true);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        world.tick(0.1);
        assert!(world.last_attack_failed(attacker, target));
        assert!(!world.last_attack_failed(attacker, attacker));
    }

    #[test]
    fn an_attack_on_a_dead_target_fails_at_once() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        world.script.state.mark_dead(target, true);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        world.tick(0.1);
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(
            cmd.borrow().result,
            -3,
            "an unattackable target (0x7a99b0's -3)"
        );
    }

    #[test]
    fn an_attack_on_a_creature_that_turns_hostile_later_swings_once_in_reach() {
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let target = world.create_fake_pc();
        // Another group, friendly to the attacker's group 0 until the area's script makes the two hostile
        world.script.state.cache_group(target, 1);
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, target, [6.0, 0.0, 0.0]);
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        for _ in 0..3 {
            world.tick(0.1);
        }
        assert_eq!(status_of(&cmd), Status::Running, "still walking in");
        world.script.factions.insert((0, 1), 1);
        assert!(world.is_hostile_to(attacker, target));

        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 500 {
            world.tick(0.1);
            ticks += 1;
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(cmd.borrow().result, 1, "the attack swung");
        let p = world.object(attacker).unwrap().position;
        // It ends on its slot, 1.3 m from the target
        assert!(
            ((p[0] - 6.0).hypot(p[1]) - crate::melee::BASE_RADIUS).abs() < 0.05,
            "{p:?}"
        );
    }

    #[test]
    fn an_attack_in_reach_waits_for_a_swing_still_in_flight_instead_of_failing() {
        // Pass 353: the hero swings at one darkspawn, and autofight orders the next one before that swing resolves.
        // The order used to end at once as a failed approach ("no route"), so autofight left the target alone for a
        // minute. The swing in flight holds the attacker until tick_rules clears its action; then the order swings.
        let mut world = crate::world::test_world();
        let attacker = world.create_fake_pc();
        let first = world.create_fake_pc();
        let target = world.create_fake_pc();
        place(&mut world, attacker, [0.0, 0.0, 0.0]);
        place(&mut world, first, [-2.0, 0.0, 0.0]);
        place(&mut world, target, [2.0, 0.0, 0.0]);
        assert!(
            world.start_attack(attacker, first),
            "the first swing starts"
        );
        let cmd = new_command(CommandType::Attack, Body::Attack { target });
        world.add_command(attacker, &cmd, false, false, None);
        world.tick(0.1);
        assert_eq!(
            status_of(&cmd),
            Status::Running,
            "the order waits for the swing in flight"
        );
        assert_eq!(cmd.borrow().result, 0);

        let mut ticks = 0;
        while status_of(&cmd) != Status::Done && ticks < 500 {
            world.tick(0.1);
            ticks += 1;
        }
        assert_eq!(status_of(&cmd), Status::Done);
        assert_eq!(
            cmd.borrow().result,
            1,
            "the order swings once the first has resolved"
        );
    }

    #[test]
    fn equip_and_unequip_move_a_carried_item() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let item = world.create_item(pc, "", "sword", 1).expect("item");
        let equip = new_command(CommandType::EquipItem, Body::Equip { item, slot: 3 });
        world.add_command(pc, &equip, false, false, None);
        world.tick(0.1);
        assert_eq!(equip.borrow().result, 1);
        assert_eq!(
            world.rules.creatures[&pc].inventory.equipped.get(&3),
            Some(&item)
        );

        let unequip = new_command(CommandType::UnequipItem, Body::Unequip { item });
        world.add_command(pc, &unequip, false, false, None);
        world.tick(0.1);
        assert_eq!(unequip.borrow().result, 1);
        assert!(world.rules.creatures[&pc].inventory.equipped.is_empty());
        assert!(world.rules.creatures[&pc].inventory.carried.contains(&item));
    }

    #[test]
    fn turn_and_jump_happen_at_once() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.set_facing(pc, 0.0);
        let turn = new_command(CommandType::Turn, Body::Turn { degrees: 90.0 });
        world.add_command(pc, &turn, false, false, None);
        world.tick(0.0);
        assert_eq!(status_of(&turn), Status::Done);
        assert!((world.facing_of(pc).unwrap() - 90.0).abs() < 1e-3);

        let jump = new_command(
            CommandType::JumpToLocation,
            Body::Jump {
                goal: Goal::Point([7.0, 7.0, 0.0]),
            },
        );
        world.add_command(pc, &jump, false, false, None);
        world.tick(0.0);
        assert_eq!(world.object(pc).unwrap().position, [7.0, 7.0, 0.0]);
    }

    /// The hero in follower state 3 (the wake talk's deselect) stays where he is when the party is jumped (pass 734).
    #[test]
    fn a_jump_for_the_hero_in_follower_state_3_is_refused() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        world.set_hero_for_tests(pc);
        world.game.set_int(pc, "FollowerState", 3);
        let jump = new_command(
            CommandType::JumpToLocation,
            Body::Jump {
                goal: Goal::Point([7.0, 7.0, 0.0]),
            },
        );
        world.add_command(pc, &jump, false, false, None);
        world.tick(0.0);
        assert_ne!(world.object(pc).unwrap().position, [7.0, 7.0, 0.0]);
        assert_eq!(jump.borrow().result, 0);
    }

    /// A cutscene's start clears the commands its actors had before it, and keeps the jump the script
    /// queued after LoadCutscene (the third door's trigger moves the party that way).
    #[test]
    fn a_cutscene_start_clears_the_earlier_commands_and_keeps_a_later_jump() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let earlier = wait(5.0);
        world.add_command(pc, &earlier, false, false, None);
        let snapshot = world.queued_commands();
        let jump = new_command(
            CommandType::JumpToLocation,
            Body::Jump {
                goal: Goal::Point([7.0, 7.0, 0.0]),
            },
        );
        world.add_command(pc, &jump, false, false, None);
        world.clear_commands_queued_before(pc, &snapshot);
        assert_eq!(status_of(&earlier), Status::Cancelled);
        assert_eq!(world.command_queue(pc).len(), 1);
        world.tick(0.0);
        assert_eq!(world.object(pc).unwrap().position, [7.0, 7.0, 0.0]);
    }

    /// A held owner (a cutscene's actor) runs nothing while the hold lasts, and its queue runs once it ends.
    #[test]
    fn a_held_owner_runs_no_command_until_the_hold_ends() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let jump = new_command(
            CommandType::JumpToLocation,
            Body::Jump {
                goal: Goal::Point([7.0, 7.0, 0.0]),
            },
        );
        world.add_command(pc, &jump, false, false, None);
        world.hold_commands_for_cutscene(vec![pc]);
        world.tick(0.0);
        assert_eq!(status_of(&jump), Status::Pending);
        assert_ne!(world.object(pc).unwrap().position, [7.0, 7.0, 0.0]);
        world.hold_commands_for_cutscene(Vec::new());
        world.tick(0.0);
        assert_eq!(world.object(pc).unwrap().position, [7.0, 7.0, 0.0]);
    }

    #[test]
    fn a_removed_owner_loses_its_queue_and_a_dead_owner_keeps_it_unrun() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let w = wait(0.5);
        world.add_command(pc, &w, false, false, None);
        world.script.state.mark_dead(pc, true);
        world.tick(1.0);
        assert_eq!(status_of(&w), Status::Pending);
        world.remove(pc);
        assert!(world.command_queue(pc).is_empty());
        world.tick(1.0);
    }

    /// Pass 784 (GUESSED rule): a creature held by a grab stands at the grabber's hold point, facing the grabber.
    #[test]
    fn a_grabbed_creature_is_held_ahead_of_its_grabber() {
        use crate::rules::effects::{DurationType, EffectSpec};
        let mut world = crate::world::test_world();
        with_effect_rows(&mut world);
        let mut make = |at: Vec3| {
            let id = world.insert(crate::world::Object::new(
                crate::world::object_type::CREATURE,
                "c",
            ));
            assert!(world.ensure_creature(id));
            world.object_mut(id).unwrap().position = at;
            id
        };
        let (grabber, victim) = (make([0.0, 0.0, 0.0]), make([6.0, 6.0, 0.0]));
        world.face_direction(grabber, [1.0, 0.0, 0.0]);
        let put = |world: &mut World, who: ObjectId, kind: i32, other: ObjectId| {
            let mut spec = EffectSpec::new(kind, DurationType::Permanent, 0.0, grabber);
            spec.objects.insert(1, other);
            world
                .rules
                .creatures
                .get_mut(&who)
                .expect("the creature")
                .effects
                .restore(spec, f32::INFINITY);
        };
        put(&mut world, victim, 1028, grabber);
        world.tick(0.1);
        assert_eq!(
            world.object(victim).unwrap().position[0],
            6.0,
            "no GRABBING yet"
        );
        put(&mut world, grabber, 1029, victim);
        world.tick(0.1);
        let held = world.object(victim).unwrap().position;
        assert!(
            (held[0] - GRAB_HOLD).abs() < 1e-4 && held[1].abs() < 1e-4,
            "{held:?}"
        );
    }

    /// Pass 784 (GUESSED rule): an effect's engine vector shoves the target away from the point, to the wall at most.
    #[test]
    fn a_shove_runs_away_from_its_origin_and_stops_at_a_wall() {
        let mut cells = vec![1u8; 100];
        for row in 0..10 {
            cells[row * 10 + 5] = 10;
        }
        let grid = NavGrid::from_cells(10, 10, 1.0, [0.0, 0.0, 0.0], cells);
        let mut world = crate::world::test_world();
        world.set_navmesh(NavMesh::from_parts(grid, Collision::default()));
        let pc = world.create_fake_pc();
        place(&mut world, pc, [2.5, 5.5, 0.0]);
        world.shove_from(pc, [0.5, 5.5, 0.0], 4.0);
        let x = world.object(pc).unwrap().position[0];
        assert!(x > 3.0 && x < 5.0, "pushed east, stopped by the wall: {x}");
        world.shove_from(pc, [x, 5.5, 0.0], 4.0);
        assert_eq!(
            world.object(pc).unwrap().position[0],
            x,
            "no direction on the origin"
        );
    }
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;

    use aurora::dao::index_dao;

    use super::*;
    use crate::area::load_area;
    use crate::campaigns::Campaigns;
    use crate::world::object_type;

    /// Real data: the Dalish forest walk from the start (64.4, 145.9, z -12.5) to the start trigger's
    /// footprint (122, 76). The walker's z must follow the terrain the whole way (the start is 6 cm under
    /// it), and the walk must end inside the trigger's box (`bed100tr_start`, x 119.8..124.1, y 73.5..78.0,
    /// z -2.25..1.76), so the trigger's ENTER and EXIT can fire (pass 77).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_dalish_walk_follows_the_forest_ground_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = index_dao(&game).expect("index the install");
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("bed100ar_forest_clearing")
            .expect("the forest node");
        let area = load_area(&rm, &node.area, &node.environment).expect("load the forest");
        let nav = NavMesh::build(&rm, &area).expect("navmesh");
        let start = [64.3608f32, 145.8607, -12.530367];
        let route = nav
            .find_route(start, [122.0, 76.0, start[2]], &[])
            .expect("a route from the start");
        assert!(route.reached, "the route reaches the trigger's footprint");

        let mut walker = Object::new(object_type::CREATURE, "hero");
        walker.position = start;
        // The ground under a walker is its NAVI cell's height. The cells are 0.5 m, and on the forest's slopes the
        // walker stands up to 0.72 m from its cell (pass 77), so the bound is 1 m: a walker left under the ground
        // is about 12 m off (pass 76). The bilinear terrain is not used: it reads high at a cliff's edge.
        let grid = nav.grid();
        let cell_ground = |p: Vec3| {
            let (c, r) = grid.cell_at(p)?;
            let h = grid.heights.get(r * grid.columns + c)?;
            Some(f32::from(*h) * crate::physics::NAVI_HEIGHT_UNIT)
        };
        let (mut next, mut worst, mut steps, mut worst_at) = (1, 0.0f32, 0, start);
        while next < route.points.len() {
            steps += 1;
            assert!(steps < 100_000, "the walk does not end");
            match advance_along(&mut walker, Some(&nav), &route.points, &mut next, 0.1, &[]) {
                Follow::Moved { .. } => {}
                Follow::Blocked { .. } => panic!("the walk is blocked at {:?}", walker.position),
            }
            if let Some(ground) = cell_ground(walker.position) {
                let off = (walker.position[2] - ground).abs();
                if off > worst {
                    worst = off;
                    worst_at = walker.position;
                }
            }
        }
        let [x, y, z] = walker.position;
        assert!(
            worst <= 1.0,
            "the walker's z is off its ground cell by {worst} m at {worst_at:?}"
        );
        assert!(
            (119.8..=124.1).contains(&x) && (73.5..=78.0).contains(&y),
            "the walk ends at ({x:.2}, {y:.2}), outside the trigger's footprint"
        );
        assert!(
            (-2.25..=1.76).contains(&z),
            "the walker's z {z:.2} is outside the trigger's z band"
        );
    }
}
