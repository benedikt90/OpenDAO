//! Input: the clicks, keys and wheel of the player, and the orders they give the party.
//!
//! The window's events come in through `cursor_moved`, `button`, `wheel` and `key`, and the party
//! selection through `select_slot`, `toggle_select_all` and `release_all`. A click or a key gives
//! an order (`order`): a walk to a point (`walk_to`), a use or talk on an object (`interact`,
//! `use_object`, `finish_arrival`, `auto_door`), or an attack. `steer` walks the hero with W/A/S/D,
//! and `take_back_to_menu` leaves the play.

use std::rc::Rc;

use dragonage::actions::USE_RANGE;
use dragonage::actions::{new_command, Body, CommandType, Goal, Handle, Status};
use dragonage::events::{Event, EventType};
use dragonage::quickbar::{TARGET_FRIENDLY, TARGET_GROUND, TARGET_HOSTILE, TARGET_SELF};
use dragonage::world::object_type;
use flash::avm::HostValue;
use glam::{Mat4, Vec3};
use nwscript::ObjectId;
use viewer::camera::{Camera, UP};
use viewer::window::Live;
use winit::event::MouseButton;
use winit::keyboard::KeyCode;

use crate::area_scene::InstanceKind;
use crate::frontend::flash_key;
use crate::options_file::{bound_keys, is_bound, is_rebound, party_slot, quickslot};
use crate::screens::GameScreens;

use super::navbar;
use super::{
    Arrival, Play, Then, CLICK_SLOP, DOOR_REACH, MAX_AUTO_DOORS, MAX_DISTANCE, MAX_PITCH,
    MIN_DISTANCE, MIN_PITCH, PAN_PER_SECOND, STEER_METRES, STEER_TURN_DEGREES, TURN_PER_PIXEL,
};

/// Metres between the hero and a party member it talks to: a click on a companion walks the hero to this gap.
const FOLLOWER_TALK_GAP: f32 = 1.5;

/// The callback and target-type mask from RequestTarget (0x664840).
pub(super) struct ScriptTarget {
    pub mask: i32,
    pub radius: f32,
    pub event: EventType,
    pub recipient: ObjectId,
    pub script: String,
}

const TARGET_PLACEABLE: i32 = 8;
const TARGET_AREA_OF_EFFECT: i32 = 16;
const TARGET_DEAD: i32 = 64;
const TARGET_PARTY: i32 = 128;

/// The ground direction the held keys ask for, relative to the camera's heading `yaw` (degrees): `up` is the camera's
/// forward, `right` its right, and a diagonal is the two added and normalised, so up+left is a 45 degree step and not
/// two steps. None when no key that moves is held, or when the held keys cancel out (up and down).
fn ground_direction(
    yaw: f32,
    held: impl Fn(KeyCode) -> bool,
    [up, down, right_key, left]: [Vec<KeyCode>; 4],
) -> Option<Vec3> {
    let held = |keys: Vec<KeyCode>| keys.into_iter().any(&held);
    let forward = Vec3::new(yaw.to_radians().cos(), yaw.to_radians().sin(), 0.0);
    let right = forward.cross(UP);
    let mut direction = Vec3::ZERO;
    if held(up) {
        direction += forward;
    }
    if held(down) {
        direction -= forward;
    }
    if held(right_key) {
        direction += right;
    }
    if held(left) {
        direction -= right;
    }
    (direction != Vec3::ZERO).then(|| direction.normalize())
}

/// A number option, `default` (the exe's, registration `0x5e7dd0`) when nobody set it.
fn option(name: &str, default: f64) -> f64 {
    crate::options_file::value(name).unwrap_or(default)
}

/// The camera turn (yaw, pitch degrees) of a right-button drag of `(dx, dy)` pixels: `TURN_PER_PIXEL` scaled by
/// `ControlOptions.MouseSensitivity` (exe default 1.0, so the shipped feel is the default), each axis flipped by its
/// `InvertXAxis` / `InvertYAxis` switch. GUESSED: the exe's mouse-look scale is not decoded, the option scales the port's.
pub(super) fn orbit_turn(
    dx: f32,
    dy: f32,
    sensitivity: f32,
    invert_x: bool,
    invert_y: bool,
) -> (f32, f32) {
    let flip = |inverted: bool| if inverted { -1.0 } else { 1.0 };
    (
        -dx * TURN_PER_PIXEL * sensitivity * flip(invert_x),
        dy * TURN_PER_PIXEL * sensitivity * flip(invert_y),
    )
}

/// The fraction of the camera distance one wheel notch zooms: 0.05 per unit of `ControlOptions.MouseZoomSensitivity`
/// (exe default 2.0, which is the 0.1 the port shipped with; GUESSED scale).
pub(super) fn zoom_per_step(sensitivity: f32) -> f32 {
    0.05 * sensitivity
}

#[derive(Clone, Copy, Debug)]
pub(super) enum WorldClick {
    Select((f64, f64)),
    Order((f64, f64)),
    /// The historical replay command acts on HUD controls, a waiting target or the world.
    Replay((f64, f64)),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SelectionBox {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl SelectionBox {
    fn between(a: (f64, f64), b: (f64, f64)) -> Self {
        Self {
            left: a.0.min(b.0),
            right: a.0.max(b.0),
            top: a.1.min(b.1),
            bottom: a.1.max(b.1),
        }
    }

    fn contains(self, (x, y): (f64, f64)) -> bool {
        (self.left..=self.right).contains(&x) && (self.top..=self.bottom).contains(&y)
    }
}

fn dragged(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() > CLICK_SLOP || (a.1 - b.1).abs() > CLICK_SLOP
}

/// The button a press means with `ControlOptions.SwapMouseButtons` on: left and right trade places.
pub(super) fn swap_buttons(button: MouseButton, swap: bool) -> MouseButton {
    match (swap, button) {
        (true, MouseButton::Left) => MouseButton::Right,
        (true, MouseButton::Right) => MouseButton::Left,
        _ => button,
    }
}

/// The ground direction the held steering keys ask for (see [`ground_direction`]): W (`RunCharacterForward`) is the
/// camera's forward, E and D its right, Q and A its left, unless the Controls tab bound other keys.
pub(super) fn steer_direction(yaw: f32, held: impl Fn(KeyCode) -> bool) -> Option<Vec3> {
    ground_direction(yaw, held, crate::options_file::steer_keys())
}

/// The ground direction the held pan keys (the arrows, or the keys the Controls tab bound to `PanCameraUp`...) pan the
/// camera's look point to (see [`ground_direction`]): Up is the camera's forward, Right its right, so the view moves the
/// way the keys point on the screen.
pub(super) fn pan_direction(yaw: f32, held: impl Fn(KeyCode) -> bool) -> Option<Vec3> {
    ground_direction(yaw, held, crate::options_file::pan_keys())
}

/// Whether a move runs: the ToggleRunWalk default, and Shift does the other. The default is run: in the original a 3 s
/// W hold from Slot_3 moved the hero 15.2 m (about 5 m/s, pass 518). The original binds no walk modifier (Shift + A/D
/// pan the camera there), so Shift walking is the port's own extra.
fn runs(run_default: bool, shift: bool) -> bool {
    run_default != shift
}

/// Whether the key walk under way (heading `walk`) still serves the held `direction`: the heading turned less than
/// `STEER_TURN_DEGREES`. No walk under way is not kept.
pub(super) fn steer_keeps_its_walk(walk: Option<Vec3>, direction: Vec3) -> bool {
    walk.is_some_and(|heading| {
        heading.normalize().dot(direction) >= (STEER_TURN_DEGREES.to_radians()).cos()
    })
}

/// The digit of a number key, 1 to 9, as its reply number minus one.
pub(super) fn digit(code: KeyCode) -> Option<usize> {
    Some(match code {
        KeyCode::Digit1 => 0,
        KeyCode::Digit2 => 1,
        KeyCode::Digit3 => 2,
        KeyCode::Digit4 => 3,
        KeyCode::Digit5 => 4,
        KeyCode::Digit6 => 5,
        KeyCode::Digit7 => 6,
        KeyCode::Digit8 => 7,
        KeyCode::Digit9 => 8,
        _ => return None,
    })
}

/// The door `auto` uses for a failed walk: the nearest of `doors` (distance, tracked index, object)
/// that the goal has not used yet, while it has used fewer than `cap` doors. None when there is no
/// such door in reach, so the walk is given up.
fn pick_auto_door(
    doors: &[(f32, usize, ObjectId)],
    used: &[ObjectId],
    cap: usize,
) -> Option<usize> {
    if used.len() >= cap {
        return None;
    }
    doors
        .iter()
        .filter(|(_, _, object)| !used.contains(object))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, index, _)| *index)
}

impl Play {
    pub(super) fn append_order(&self) -> bool {
        viewer::features::COMMAND_QUEUE.on()
            && match crate::options_file::value("GameOptions.QueueModifier").unwrap_or_default()
                as u8
            {
                1 => {
                    self.keys.contains(&KeyCode::AltLeft) || self.keys.contains(&KeyCode::AltRight)
                }
                2 => {
                    self.keys.contains(&KeyCode::ShiftLeft)
                        || self.keys.contains(&KeyCode::ShiftRight)
                }
                _ => self.ctrl_down(),
            }
    }

    pub(crate) fn orders(&self) -> String {
        if !viewer::features::COMMAND_QUEUE.on()
            || !self.hud_shown
            || self.game_modal()
            || self.cinematic_input_blocked()
            || self.talk.is_some()
        {
            return String::new();
        }
        let mut lines = Vec::new();
        for (i, id) in std::iter::once(self.hero)
            .chain(self.followers.iter().copied())
            .take(4)
            .enumerate()
        {
            let queue = self.world.command_queue(id);
            let names: Vec<_> = queue
                .iter()
                .filter_map(|c| {
                    let c = c.borrow();
                    if !c.player_issued || c.silent_walk_failure {
                        return None;
                    }
                    Some(match &c.body {
                        Body::Walk { .. } => "MOVE".to_string(),
                        Body::Attack { .. } => "ATTACK".to_string(),
                        Body::Ability(a) => format!("CAST {}", a.ability),
                        Body::Use { .. } => "USE".to_string(),
                        _ => return None,
                    })
                })
                .collect();
            if !names.is_empty() {
                lines.push(format!("{}  {}", i + 1, names.join(" > ")))
            }
        }
        lines.join("\n")
    }

    /// Queue `handle` as the leader's order, replacing the orders it has.
    pub(super) fn order(&mut self, handle: Handle, then: Then) {
        let lead = self.lead();
        if self.append_order()
            && matches!(then, Then::Nothing)
            && !handle.borrow().silent_walk_failure
        {
            self.attacking = None;
            self.attack_prefix = None;
            self.world.add_command(lead, &handle, true, false, None);
            self.world
                .player_command_added(lead, handle.borrow().ty as i32);
            return;
        }
        self.attacking = None;
        self.attack_prefix = None;
        self.steer_heading = None;
        // The point the walk is for, so `auto` can walk there again after a door
        let goal = match &handle.borrow().body {
            Body::Walk { goals, .. } => match goals.first() {
                Some(Goal::Point(point)) => Some(*point),
                Some(Goal::Object { target, .. }) => self.world.object(*target).map(|o| o.position),
                _ => None,
            },
            _ => None,
        };
        if goal != self.auto_goal {
            self.auto_doors.clear();
        }
        self.auto_goal = goal;
        self.world.clear_commands(lead, true);
        self.world.add_command(lead, &handle, true, false, None);
        let command_type = handle.borrow().ty as i32;
        self.arrival = Some(Arrival { handle, then });
        // The leader acknowledges the order: `player_core` answers PLAYER_COMMAND_ADDED (94) with a bark (pass 749;
        // the exe's sender is 0x73cd7a, called from the player's command queue). Pass 798: the event's integer is the
        // command type, which the handler's probability lookup reads (`World::player_command_added`).
        self.world.player_command_added(lead, command_type);
    }

    pub(super) fn walk_to(&mut self, point: [f32; 3]) {
        self.walk_by(point, false);
    }

    /// A walk to `point`, over the navmesh (`straight` false) or on the straight line (`straight`, the key walk: the
    /// original's direct movement goes straight and checks each step, it does not plan a route).
    fn walk_by(&mut self, point: [f32; 3], straight: bool) {
        // The tutorial's move-order step waits for the player's first order (pass 749)
        self.world
            .training_event(EventType::TRAINING_MOVEMENT_COMMAND_ISSUED);
        let fast = self.run_requested();
        let here = self
            .world
            .object(self.lead())
            .map(|o| o.position)
            .unwrap_or_default();
        let metres = Vec3::from(here)
            .truncate()
            .distance(Vec3::from(point).truncate());
        self.log(format_args!(
            "{} to {:.1}, {:.1} ({metres:.1} m away)",
            if fast { "running" } else { "walking" },
            point[0],
            point[1]
        ));
        let walk = |to: [f32; 3]| {
            let command = new_command(
                CommandType::MoveToLocation,
                Body::Walk {
                    goals: vec![Goal::Point(to)],
                    fast,
                    straight,
                },
            );
            command.borrow_mut().silent_walk_failure = straight;
            command
        };
        let lead = self.lead();
        let selected = self.world.selected_members();
        // A group can exclude the hero even though party_leader falls back to the hero for
        // multi-selection. Never give that unselected hero a movement order.
        let others = if selected.contains(&lead) {
            self.order(walk(point), Then::Nothing);
            selected
                .into_iter()
                .filter(|&m| m != lead)
                .collect::<Vec<_>>()
        } else {
            self.arrival = None;
            selected
        };
        // The other selected members go with it, spread round the point.
        for (i, member) in others.into_iter().enumerate() {
            let angle = (i as f32 + 1.0) * 2.1;
            let to = [
                point[0] + angle.cos() * 1.6,
                point[1] + angle.sin() * 1.6,
                point[2],
            ];
            if !self.append_order() || straight {
                self.world.clear_commands(member, true);
            }
            self.world.add_command(member, &walk(to), true, false, None);
        }
    }

    /// The hero's reaction to a click on the object `index` of the tracked list.
    pub(super) fn interact(&mut self, index: usize) {
        let kind = self.tracked[index].kind;
        let object = self.tracked[index].object;
        if self.object_of(index as u32 + 1).is_none() {
            return;
        }
        if self.world.is_dead(object) && self.world.is_lootable(object) {
            self.use_object(object, Then::Nothing);
            return;
        }
        match kind {
            InstanceKind::Waypoint(_) => {
                if let Some(position) = self.world.object(object).map(|o| o.position) {
                    self.walk_to(position);
                }
            }
            InstanceKind::Creature(_) if self.attack_hostile(object) => {}
            InstanceKind::Creature(_) => {
                let resref = self.creature_conversation(object).to_owned();
                if resref.is_empty() {
                    self.use_object(object, Then::Nothing);
                } else {
                    self.walk_then_talk(object, resref);
                }
            }
            InstanceKind::Placeable(_) => {
                // Only a usable placeable is clickable (C++ Object::isClickable). Its USE script
                // runs on arrival and starts any conversation itself, as placeable_core and the
                // door scripts do with BeginConversation, so nothing else is started here.
                // The click sends PLACEABLE_ONCLICK (78) first. A script that queues a command for the hero (a golem's
                // CommandUseAbility on its door) walks the hero itself, so the walk-and-use is not started then.
                // A trap a party member has found is clickable though its flag is not (pass 722): `placeable_core`'s trap
                // handler (0x26B15..0x26CDB) turns a found trap interactive, and the port's detection only sets the variable
                let clickable = self.world.object(object).is_some_and(|o| o.usable)
                    || self.world.found_trap(object);
                if clickable {
                    let lead = self.lead();
                    if !self.world.click_placeable(lead, object) {
                        self.use_object(object, Then::Nothing);
                    }
                } else {
                    // Pass 741: the click is dropped, as the original drops a click on an object that is not interactive. The
                    // Branka journal of Ortan Thaig is `Useable 0` in its template until `orzar_core` (event 85) calls
                    // `SetObjectInteractive`, which is why a `play use` of it gave no order from 55 m and ran from 24 m.
                    self.log(format_args!(
                        "use: {object:?} is not interactive, the click does nothing"
                    ));
                }
            }
            // A party member: the hero walks to a point beside it, then the member's DIALOGUE event runs (its script
            // starts the camp talk). A walk to the member as an object goal fails (the planner gives no arrival, see
            // the pass 277 notes), so the goal is a point 1.5 m from it on the hero's side. A click on the hero does nothing.
            InstanceKind::Follower(_) => {
                let (Some(hero), Some(npc)) = (
                    self.world.object(self.hero).map(|o| o.position),
                    self.world.object(object).map(|o| o.position),
                ) else {
                    return;
                };
                let (dx, dy) = (hero[0] - npc[0], hero[1] - npc[1]);
                let dist = dx.hypot(dy);
                let stand = if dist > FOLLOWER_TALK_GAP {
                    [
                        npc[0] + dx / dist * FOLLOWER_TALK_GAP,
                        npc[1] + dy / dist * FOLLOWER_TALK_GAP,
                        npc[2],
                    ]
                } else {
                    hero
                };
                let handle = new_command(
                    CommandType::MoveToLocation,
                    Body::Walk {
                        goals: vec![Goal::Point(stand)],
                        fast: false,
                        straight: false,
                    },
                );
                self.order(handle, Then::Click { npc: object });
            }
            InstanceKind::Hero => {}
        }
    }

    // The world resolves the instance override and blueprint fallback at load time.
    // Use the same record for the cursor and click, including after area changes.
    fn creature_conversation(&self, id: ObjectId) -> &str {
        self.world.object(id).map_or("", |o| o.conversation.as_str())
    }

    pub(super) fn available_speaker(&self, npc: ObjectId) -> bool {
        self.world.creature_can_be_targeted(npc) && !self.world.is_dead(npc)
    }

    /// The cursor the pointer shows, by its file's name (see [`crate::cursor::SHOWN`]), from what is under it: an
    /// enemy attacks, a creature that talks or a companion converses, and the ground with no floor under it is an
    /// invalid move. Decided each frame, since hostility is asked of the world. Over the ground, an area transition's
    /// footprint shows the area transition cursor. A usable placeable shows the `CursorID` of the action a USE on it is
    /// for (`placeable_interactions`: open, close, unlock or `disabled_unlock` without the key, use, chest for a loot,
    /// disarm for a trap a party member found, ...; see `World::placeable_cursor`). While an ability waits for a
    /// target, see [`Play::targeting_cursor`].
    pub(super) fn pointer_name(&mut self, camera: &Camera, size: (u32, u32)) -> &'static str {
        let Some(at) = self.cursor else {
            return "standard";
        };
        // A screen on display shows the cursor its movie asked for (`SetCursor`, the rollover cursor of the element under
        // the pointer: `standard` over a button, `ibeam` over a text field)
        if self.world_hover_blocked() {
            let cursor = if self.game_modal() {
                self.game_screens.as_ref().and_then(|game| game.cursor())
            } else if self.dialogue_shown() {
                self.dialogue
                    .as_ref()
                    .and_then(|dialogue| dialogue.screens.top_cursor())
            } else {
                None
            };
            return cursor.as_deref().map_or("standard", crate::cursor::shown);
        }
        if let Some(mask) = self.script_target.as_ref().map(|request| request.mask) {
            let floor = self.floor_at(camera, size, at);
            return match self.script_target_choice(mask, self.hover, floor) {
                Some((ObjectId::INVALID, _)) => "target",
                Some(_) => "target_creature",
                None if self.hover.is_some() => "target_creature_invalid",
                None => "target_inactive",
            };
        }
        if let Some(ability) = self.targeting {
            return self.targeting_cursor(ability, camera, size, at);
        }
        let Some(index) = self.hover.and_then(|index| self.object_of(index as u32 + 1)) else {
            return match self.floor_at(camera, size, at) {
                Some(point) if self.world.area_transition_at(point) => "area_transition",
                Some(_) => "standard",
                None => "invalid_move",
            };
        };
        let (kind, object) = (self.tracked[index].kind, self.tracked[index].object);
        let lead = self.lead();
        match kind {
            InstanceKind::Creature(_) if self.world.is_hostile_to(lead, object) => "attack",
            InstanceKind::Creature(_) | InstanceKind::Follower(_)
                if self.world.is_dead(object) && self.world.is_lootable(object) => "chest",
            InstanceKind::Creature(_) if !self.creature_conversation(object).is_empty() => "converse",
            InstanceKind::Follower(_) => "converse",
            InstanceKind::Placeable(_) => {
                // The cursor of the action a USE would be for (`placeable_interactions` `CursorID`); Unlock without
                // the key is its `Disabledcursorid`
                let usable = self.world.object(object).is_some_and(|o| o.usable)
                    || self.world.found_trap(object);
                // A trap nobody has found is not under the pointer for the exe's player: no cursor of its own
                let hidden_trap = self.world.trap_is_hidden(object);
                if !usable || hidden_trap {
                    return "standard";
                }
                let can_do = !self.world.is_locked(object) || self.world.door_openable(object);
                match self.world.placeable_cursor(object, can_do) {
                    Some(name) => crate::cursor::shown(&name),
                    None => "standard",
                }
            }
            _ => "standard",
        }
    }

    fn script_target_choice(
        &mut self,
        mask: i32,
        index: Option<usize>,
        floor: Option<[f32; 3]>,
    ) -> Option<(ObjectId, [f32; 3])> {
        let actor = self.world.selected_members().first().copied().unwrap_or(self.hero);
        self.target_choice(actor, mask, index, floor)
    }

    pub(super) fn target_choice(
        &mut self,
        actor: ObjectId,
        mask: i32,
        index: Option<usize>,
        floor: Option<[f32; 3]>,
    ) -> Option<(ObjectId, [f32; 3])> {
        if let Some(object) = index
            .and_then(|index| self.object_of(index as u32 + 1))
            .map(|index| self.tracked[index].object)
        {
            if let Some((object_type, position)) = self
                .world
                .object(object)
                .map(|target| (target.object_type, target.position))
            {
                let kind = match object_type {
                    object_type::PLACEABLE => TARGET_PLACEABLE,
                    object_type::AREA_OF_EFFECT => TARGET_AREA_OF_EFFECT,
                    object_type::CREATURE if self.world.is_dead(object) => TARGET_DEAD,
                    object_type::CREATURE if actor == object => TARGET_SELF | TARGET_PARTY,
                    object_type::CREATURE if self.world.is_hostile_to(actor, object) => {
                        TARGET_HOSTILE
                    }
                    object_type::CREATURE
                        if dragonage::hud_backend::party_slots(&self.world).contains(&object) =>
                    {
                        TARGET_FRIENDLY | TARGET_PARTY
                    }
                    object_type::CREATURE => TARGET_FRIENDLY,
                    _ => 0,
                };
                if mask & kind != 0 {
                    return Some((object, position));
                }
            }
        }
        floor
            .filter(|_| mask & TARGET_GROUND != 0)
            .map(|point| (ObjectId::INVALID, point))
    }

    pub(super) fn confirm_script_target(&mut self, index: Option<usize>, floor: Option<[f32; 3]>) {
        let Some(request) = self.script_target.as_ref() else {
            return;
        };
        let Some((object, point)) = self.script_target_choice(request.mask, index, floor) else {
            return;
        };
        let request = self.script_target.take().unwrap();
        if !self.world.contains(request.recipient) {
            return;
        }
        let actor = self
            .world
            .selected_members()
            .first()
            .copied()
            .unwrap_or(self.hero);
        let mut event = Event::new(request.event, actor, request.recipient);
        event.set_object(0, object);
        event.set_location(0, point);
        self.log(format_args!(
            "script targeting: event {} chose {object:?} at {point:?}",
            request.event.0
        ));
        if request.script.is_empty() {
            self.world.dispatch(event);
        } else {
            self.world.run_script(&request.script, &event.into_value());
        }
    }

    /// The cursor while `ability` waits for a target (`Play::targeting`), as `target_click` takes its target: a creature
    /// the ability can take shows the target cursor, one it cannot shows the invalid creature cursor, and the ground
    /// shows the ground target cursor when the ability takes a point. Anything else is the inactive target cursor.
    fn targeting_cursor(
        &mut self,
        ability: i32,
        camera: &Camera,
        size: (u32, u32),
        at: (f64, f64),
    ) -> &'static str {
        let lead = self.lead();
        let mask = self.world.ability_target_types(ability);
        let floor = (mask & TARGET_GROUND != 0)
            .then(|| self.floor_at(camera, size, at))
            .flatten();
        match self.target_choice(lead, mask, self.hover, floor) {
            Some((ObjectId::INVALID, _)) => "target",
            Some(_) => "target_creature",
            None if self.hover.is_some() => "target_creature_invalid",
            None => "target_inactive",
        }
    }

    /// The area an ability or script waiting for its target will cover: a flat slab of
    /// the ability's radius (`World::ability_aoe`: `AOE_Param1`, or the `persistent` row's `Radius`) under the pointer, on the
    /// creature it hovers or the floor. Hidden when nothing waits or the ability is single-target. GUESSED: a square slab
    /// stands for the circle (the scene has only box markers), and a cone is drawn as its radius too.
    pub(super) fn aim_preview(&mut self, live: &Live<'_>, camera: &Camera, size: (u32, u32)) {
        let Some(draw) = self.aim_draw else {
            return;
        };
        let shown = self
            .cursor
            .filter(|_| !self.world_pointer_blocked())
            .and_then(|at| {
                if let Some((mask, radius)) =
                    self.script_target.as_ref().map(|r| (r.mask, r.radius))
                {
                    if !radius.is_finite() || radius <= 0.0 {
                        return None;
                    }
                    let floor = self.floor_at(camera, size, at);
                    let (_, point) = self.script_target_choice(mask, self.hover, floor)?;
                    return Some((point, radius));
                }
                let ability = self.targeting?;
                let (kind, radius) = self.world.ability_aoe(ability);
                if kind == 0 || radius <= 0.0 {
                    return None;
                }
                let on_creature = self.hover.and_then(|i| {
                    let t = &self.tracked[i];
                    matches!(
                        t.kind,
                        InstanceKind::Creature(_) | InstanceKind::Follower(_)
                    )
                    .then(|| self.world.object(t.object).map(|o| o.position))
                    .flatten()
                });
                let centre = on_creature.or_else(|| self.floor_at(camera, size, at))?;
                Some((centre, radius))
            });
        match shown {
            Some((centre, radius)) => {
                if viewer::features::AIM_PREVIEW.on() {
                    live.set_hidden(draw, true);
                    self.preview = Some(self.footprint(live, centre, radius));
                    return;
                }
                live.set_transform(
                    draw,
                    Mat4::from_translation(Vec3::new(centre[0], centre[1], centre[2] + 0.05))
                        * Mat4::from_scale(Vec3::new(radius, radius, 0.02)),
                );
                live.set_hidden(draw, false);
            }
            None => live.set_hidden(draw, true),
        }
    }

    /// Walk into talking range of `object`, then talk (a click on a creature with a conversation; `play talkwalk`).
    pub(super) fn walk_then_talk(&mut self, object: ObjectId, resref: String) {
        let handle = new_command(
            CommandType::MoveToObject,
            Body::Walk {
                goals: vec![Goal::Object {
                    target: object,
                    range: USE_RANGE,
                }],
                fast: false,
                straight: false,
            },
        );
        self.order(
            handle,
            Then::Talk {
                npc: object,
                resref,
            },
        );
    }

    /// Walk to `object` and use it, which fires its USE event on arrival.
    pub(super) fn use_object(&mut self, object: ObjectId, then: Then) {
        let handle = new_command(CommandType::UseObject, Body::Use { target: object });
        self.order(handle, then);
    }

    pub(super) fn examine_placeable(&mut self, target: ObjectId) {
        let handle = new_command(CommandType::UseObject, Body::Use { target });
        handle.borrow_mut().ints.insert(0, dragonage::placeable::action::EXAMINE);
        self.order(handle, Then::Nothing);
    }

    /// The `Then` of a finished order: a conversation starts once the hero is in range.
    pub(super) fn finish_arrival(&mut self) {
        let Some(arrival) = self.arrival.as_ref() else {
            return;
        };
        let (status, result) = {
            let cmd = arrival.handle.borrow();
            (cmd.status, cmd.result)
        };
        match status {
            Status::Done => {
                let arrival = self.arrival.take().expect("checked above");
                let at = self
                    .world
                    .object(self.hero)
                    .map(|o| o.position)
                    .unwrap_or_default();
                self.log(format_args!(
                    "order {} at {:.1}, {:.1}",
                    if result == 1 { "done" } else { "failed" },
                    at[0],
                    at[1]
                ));
                match (result, arrival.then) {
                    // A script can hide or deactivate the speaker during the approach.
                    (1, Then::Talk { npc, resref }) if self.available_speaker(npc) => {
                        self.start_talk(npc, &resref, [self.hero, npc], false)
                    }
                    (1, Then::Click { npc }) if self.available_speaker(npc) => {
                        self.world.click_follower(self.hero, npc)
                    }
                    _ => {}
                }
                if result == 1 {
                    // Reaching the goal ends its doors; a door reached on the way does not.
                    if self
                        .auto_goal
                        .is_some_and(|g| (g[0] - at[0]).hypot(g[1] - at[1]) < 2.0)
                    {
                        self.auto_doors.clear();
                    }
                } else if self.auto_talk && self.auto_doors.len() < MAX_AUTO_DOORS {
                    self.auto_door(at);
                }
            }
            Status::Cancelled => self.arrival = None,
            _ => {}
        }
    }

    /// The creature of blueprint `resref` (or, when the save's copy carries another blueprint name, of tag `resref`: pass 714,
    /// Loghain's `gen00fl_loghain` is a tag) in the area that is nearest to `from`, if there is one.
    pub(super) fn nearest_creature_of(&self, from: ObjectId, resref: &str) -> Option<ObjectId> {
        let at = self.world.object(from)?.position;
        let dist2 = |p: [f32; 3]| (p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2);
        self.world
            .area_instances()
            .into_iter()
            .chain(self.world.party()) // a party member carries no area of its own in some saves (pass 714: Loghain)
            .filter_map(|id| self.world.object(id).map(|o| (id, o)))
            .filter(|(_, o)| {
                o.object_type == object_type::CREATURE && names_blueprint(&o.resref, &o.tag, resref)
            })
            // A staged copy can be closer than the live actor. Only an explicit
            // diagnostic talk may fall back to the staged one.
            .min_by(|(a_id, a), (b_id, b)| {
                self.available_speaker(*b_id).cmp(&self.available_speaker(*a_id))
                    .then_with(|| dist2(a.position).total_cmp(&dist2(b.position)))
            })
            .map(|(id, _)| id)
    }

    /// The Select action on the conversation screen. A line with no responses has the continue
    /// button, whose action sends SelectResponse 0; a line with responses takes the focused reply.
    /// A walk of the hero failed at `at` (a closed door stops it at the door's face): under `auto`,
    /// use the nearest door within reach and walk to the goal again once it has had time to open.
    pub(super) fn auto_door(&mut self, at: [f32; 3]) {
        use dragonage::world::object_type;
        let Some(goal) = self.auto_goal else {
            return;
        };
        let doors: Vec<(f32, usize, ObjectId)> = self
            .tracked
            .iter()
            .enumerate()
            .filter_map(|(index, t)| {
                let o = self.world.object(t.object)?;
                let is_door = o.object_type & object_type::PLACEABLE != 0
                    && (o.tag.contains("door") || o.tag.contains("_dr_"));
                let d = (o.position[0] - at[0]).hypot(o.position[1] - at[1]);
                (is_door && d <= DOOR_REACH).then_some((d, index, t.object))
            })
            .collect();
        let Some(index) = pick_auto_door(&doors, &self.auto_doors, MAX_AUTO_DOORS) else {
            return;
        };
        let object = self.tracked[index].object;
        let tag = self.world.object(object).map(|o| o.tag.clone());
        self.log(format_args!("auto: using the door {tag:?} on the way"));
        // `interact` orders a walk to the door, which sets the goal to the door (and clears the
        // doors of the goal): keep the doors used so far, and put the goal back below
        let used = std::mem::take(&mut self.auto_doors);
        self.interact(index);
        self.auto_doors = used;
        self.auto_doors.push(object);
        self.auto_again = Some(2.0);
        self.auto_goal = Some(goal);
    }

    /// Make the hero's steering by W, A, S and D: a step ahead, relative to the camera, while keys are held. The
    /// step is straight, and it is ordered again when the held direction turns (see `steer_keeps_its_walk`), so the
    /// hero follows the keys without stopping at each step. Released keys stop the hero where it is.
    pub(super) fn steer(&mut self) {
        if self.game_paused() || self.world_hover_blocked() {
            return;
        }
        let keys = &self.keys;
        let Some(direction) = steer_direction(self.yaw, |code| keys.contains(&code)) else {
            self.release_steer();
            return;
        };
        let lead = self.lead();
        let Some(here) = self.world.object(lead).map(|o| o.position) else {
            return;
        };
        let target = Vec3::from(here) + direction * STEER_METRES;
        if let Some(head) = self.world.current_command(lead) {
            let steering = self.steer_heading.is_some()
                && self.arrival.as_ref().is_some_and(|arrival| Rc::ptr_eq(&arrival.handle, &head));
            if !steering {
                return;
            }
            let fast = self.run_requested();
            let steady = steer_keeps_its_walk(self.steer_heading, direction);
            let near_end = match &mut head.borrow_mut().body {
                Body::Walk { fast: pace, goals, .. } => {
                    *pace = fast;
                    matches!(goals.first(), Some(Goal::Point(point)) if
                        Vec3::from(*point).truncate().distance(Vec3::from(here).truncate()) < 1.0)
                }
                _ => false,
            };
            if steady && !near_end {
                return;
            }
            // Extend the key walk before it runs out of distance rather than completing and
            // restarting the command every two metres. Keep group movement orders together.
            if self.world.selected_members() == [lead]
                && self.world.retarget_walk(lead, target.to_array(), fast)
            {
                self.steer_heading = Some(direction);
                return;
            }
            if steady {
                return;
            }
        }
        self.walk_by([target.x, target.y, here[2]], true);
        self.steer_heading = Some(direction);
    }

    /// The arrow keys pan the camera's look point over the ground, at a speed that grows with the camera distance (so a
    /// zoomed-out view pans as far as it shows). The look point stays panned until the area changes: there is no
    /// default key that centres it again.
    pub(super) fn pan_camera(&mut self, dt: f32) {
        if self.world_hover_blocked() {
            return;
        }
        let keys = &self.keys;
        let Some(direction) = pan_direction(self.yaw, |code| keys.contains(&code)) else {
            return;
        };
        self.pan += direction * self.distance * PAN_PER_SECOND * dt;
    }

    /// The keys are up: the hero's key walk ends where it is.
    fn release_steer(&mut self) {
        if self.steer_heading.take().is_some() {
            let lead = self.lead();
            if let Some(arrival) = &self.arrival {
                self.world.cancel_command(lead, &arrival.handle);
            }
        }
    }

    fn run_requested(&self) -> bool {
        let shift = self.keys.contains(&KeyCode::ShiftLeft) || self.keys.contains(&KeyCode::ShiftRight);
        runs(self.run_default, shift)
    }

    /// The pointer moved to window pixel `(x, y)`: it turns the camera while the right button is
    /// down, and it reaches the conversation screen when that is open.
    pub fn cursor_moved(&mut self, x: f64, y: f64) {
        let now = (x, y);
        if self.cinematic_input_blocked() {
            self.cursor = Some(now);
            return;
        }
        if self.right_press.is_some_and(|start| dragged(start, now)) {
            self.right_press = None;
        }
        if self.press.is_some_and(|start| dragged(start, now)) {
            self.selection_drag = true;
        }
        if let Some(last) = self
            .orbit_from
            .filter(|_| self.right_press.is_none() && !self.world_hover_blocked())
        {
            let dx = (now.0 - last.0) as f32;
            let dy = (now.1 - last.1) as f32;
            let (turn, tilt) = orbit_turn(
                dx,
                dy,
                option("ControlOptions.MouseSensitivity", 1.0) as f32,
                crate::options_file::flag("ControlOptions.InvertXAxis", false),
                crate::options_file::flag("ControlOptions.InvertYAxis", false),
            );
            self.yaw += turn;
            self.pitch = (self.pitch + tilt).clamp(MIN_PITCH, MAX_PITCH);
            self.orbit_from = Some(now);
        }
        self.cursor = Some(now);
        if self.dialogue_shown() {
            self.dialogue_pointer(now, None);
        } else if self.game_modal() {
            let size = self.size;
            if self.bar_over_book() {
                if let Some(hud) = self.hud.as_mut() {
                    hud.pointer_on(navbar::NAVBAR, now, size, None);
                }
            }
            if self.hud_drag || self.bar_holds {
                if let Some(hud) = self.hud.as_mut() {
                    hud.pointer_on(super::hud::QUICKBAR, now, size, None);
                }
            }
            if let Some(game) = self.game_screens.as_mut() {
                game.move_to(now, size);
            }
        } else if self.hud_active() {
            let size = self.size;
            if let Some(hud) = self.hud.as_mut() {
                hud.pointer(now, size, None);
            }
        }
    }

    /// Window clicks use the PC controls. Left selects party members or confirms targeting.
    /// Right issues a contextual order, cancels targeting, or rotates the camera when dragged.
    pub fn button(&mut self, button: MouseButton, pressed: bool) {
        if self.cinematic_input_blocked() {
            return;
        }
        let button = swap_buttons(
            button,
            crate::options_file::flag("ControlOptions.SwapMouseButtons", false),
        );
        let Some(at) = self.cursor else {
            return;
        };
        if self.dialogue_shown() {
            if button == MouseButton::Left {
                self.dialogue_button(at, pressed);
            }
            return;
        }
        // A GUI screen over the world takes the left button; the world does not see the click
        if button == MouseButton::Left && self.game_modal() {
            let size = self.size;
            // The navbar over a book screen takes the press on its buttons, and its release
            if self.bar_over_book() {
                if let Some(hud) = self.hud.as_mut() {
                    let on_bar = hud.pointer_on(navbar::NAVBAR, at, size, Some(pressed));
                    if pressed && on_bar {
                        self.bar_press = true;
                        return;
                    }
                    if !pressed && std::mem::take(&mut self.bar_press) {
                        return;
                    }
                }
            }
            // The quickbar under a book takes the click on its slots (a click uses the slot's ability: its PerformAbility);
            // with no drag on, the bar gets the press and its release, as the navbar does (pass 604 found it took no click)
            if self.bar_over_book() && !self.hud_drag && !self.bar_holds {
                if let Some(hud) = self.hud.as_mut() {
                    if pressed && hud.pointer_on(super::hud::QUICKBAR, at, size, Some(true)) {
                        self.slot_press = true;
                        return;
                    }
                    if !pressed && std::mem::take(&mut self.slot_press) {
                        hud.pointer_on(super::hud::QUICKBAR, at, size, Some(false));
                        return;
                    }
                }
            }
            if !pressed && self.bar_over_book() {
                // The release drops what the quickbar carries (an ability a drop displaced), else it is a drop on the bar
                if self.bar_holds {
                    if let Some(hud) = self.hud.as_mut() {
                        hud.pointer_on(super::hud::QUICKBAR, at, size, Some(false));
                    }
                } else {
                    self.drop_on_quickbar(at);
                }
            }
            if let Some(game) = self.game_screens.as_mut() {
                let over = game.button(at, size, pressed);
                // The party picker's scene shows through its screen: a press on no button is a click on the creature
                // under the pointer, if it is a candidate
                if pressed && !over && self.party_picker.is_shown() {
                    self.picker_clicks.push(at);
                }
            }
            return;
        }
        // The right button on a GUI screen's button is its secondary action (a click on an item row opens the item's
        // radial menu; the portraits' select-all toggle has no right-button action in its movie, pass 655); the world does not see it
        if button == MouseButton::Right && self.game_modal() {
            let size = self.size;
            if let Some(game) = self.game_screens.as_mut() {
                game.button_right(at, size, pressed);
            }
            return;
        }
        if button == MouseButton::Right && self.hud_active() {
            let size = self.size;
            if pressed {
                let took = self
                    .hud
                    .as_mut()
                    .is_some_and(|hud| hud.pointer_button(at, size, 2, true));
                self.right_on_hud = took;
                if took {
                    return;
                }
            } else if std::mem::take(&mut self.right_on_hud) {
                if let Some(hud) = self.hud.as_mut() {
                    hud.pointer_button(at, size, 2, false);
                }
                return;
            }
        }
        if button == MouseButton::Left && self.hud_active() {
            if pressed {
                if self
                    .hud
                    .as_mut()
                    .is_some_and(|hud| hud.pointer(at, self.size, Some(true)))
                {
                    self.left_on_hud = true;
                    return;
                }
            } else if std::mem::take(&mut self.left_on_hud) {
                if let Some(hud) = self.hud.as_mut() {
                    hud.pointer(at, self.size, Some(false));
                }
                self.select_hovered_member();
                return;
            }
        }
        if button == MouseButton::Right && pressed && self.cancel_targeting() {
            return;
        }
        match (button, pressed) {
            (MouseButton::Left, true) => {
                self.press = Some(at);
                self.selection_drag = false;
            }
            (MouseButton::Left, false) => {
                if let Some(start) = self.press.take() {
                    if self.selection_drag || dragged(start, at) {
                        if self.world_selection_allowed() {
                            self.select_box(SelectionBox::between(start, at));
                        }
                    } else {
                        self.clicks.push(WorldClick::Select(at));
                    }
                }
                self.selection_drag = false;
            }
            (MouseButton::Right, true) => {
                self.right_press = Some(at);
                self.orbit_from = Some(at);
            }
            (MouseButton::Right, false) => {
                if self
                    .right_press
                    .take()
                    .is_some_and(|start| !dragged(start, at))
                {
                    self.clicks.push(WorldClick::Order(at));
                }
                self.orbit_from = None;
            }
            _ => {}
        }
    }

    fn world_selection_allowed(&self) -> bool {
        self.targeting.is_none() && self.script_target.is_none() && !self.world_hover_blocked()
    }

    pub(super) fn selection_box(&self) -> Option<SelectionBox> {
        if !self.selection_drag || !self.world_selection_allowed() {
            return None;
        }
        Some(SelectionBox::between(self.press?, self.cursor?))
    }

    fn select_box(&mut self, rect: SelectionBox) {
        let lead_area = self.world.object(self.lead()).and_then(|o| o.area);
        let mut members = self
            .world
            .party()
            .into_iter()
            .filter(|&id| {
                self.world.object(id).is_some_and(|o| {
                    if !o.active || o.area != lead_area || self.world.is_down(id) {
                        return false;
                    }
                    let center = Vec3::from(o.position) + Vec3::Z * 0.9;
                    crate::screens::floaty::project(&self.target_view, self.size, center)
                        .is_some_and(|pixel| rect.contains(pixel))
                })
            })
            .collect::<Vec<_>>();
        if members.is_empty() {
            return;
        }
        if self.keys.contains(&KeyCode::ShiftLeft) || self.keys.contains(&KeyCode::ShiftRight) {
            let mut selected = self.world.selected_members();
            members.retain(|member| !selected.contains(member));
            selected.extend(members);
            members = selected;
        }
        self.world.player_select(&members);
    }

    /// The mouse wheel, in lines: forward for positive steps, zooms the camera in.
    pub fn wheel(&mut self, steps: f32) {
        let zoom = option("ControlOptions.MouseZoomSensitivity", 2.0) as f32;
        self.distance =
            (self.distance * (1.0 - zoom_per_step(zoom) * steps)).clamp(MIN_DISTANCE, MAX_DISTANCE);
        // The tutorial's first step waits for the closest zoom (TRAINING_MAXIMUM_ZOOM_IN, pass 749)
        if steps > 0.0 && self.distance <= MIN_DISTANCE {
            self.world
                .training_event(EventType::TRAINING_MAXIMUM_ZOOM_IN);
        }
    }

    /// The camera's distance from the hero (the tests ask: the wheel zooms it only with no screen open).
    #[cfg(test)]
    pub fn camera_distance(&self) -> f32 {
        self.distance
    }

    /// The mouse wheel at window pixel `at` of a window of `size` while a GUI screen is open over the world: the screen
    /// takes it (its list under the pointer scrolls), and the camera does not zoom. False when no screen is open.
    pub fn screen_wheel(&mut self, at: (f64, f64), size: (u32, u32), notches: i32) -> bool {
        if !self.game_modal() {
            return false;
        }
        if let Some(game) = self.game_screens.as_mut() {
            if notches != 0 {
                game.wheel(at, size, notches);
            }
        }
        true
    }

    pub fn type_text(&mut self, text: &str) -> bool {
        self.game_screens
            .as_mut()
            .is_some_and(|screens| screens.type_text(text))
    }

    /// A key pressed or released. Escape skips a spoken line or cutscene, or closes a GUI
    /// screen. With none of those it opens the in-game menu. It
    /// returns false only when the menu cannot be made, which is the caller's (the start menu). While a
    /// GUI screen is open the keys go to it. H shows and hides the HUD.
    pub fn key(&mut self, code: KeyCode, pressed: bool) -> bool {
        // ToggleMainMenu: the key the player chose for it acts as Escape (Escape stays the menu's key besides)
        let code = if code != KeyCode::Escape && is_rebound(code, "ToggleMainMenu") {
            KeyCode::Escape
        } else {
            code
        };
        // A release always ends the hold, even when a screen takes it: a key whose release went to the
        // screen would stay held, and its next press would look like a repeat and do nothing
        if !pressed {
            self.keys.remove(&code);
        }
        // Enter or Space presses the script's dialog box's OK (the box's own text field takes Enter only when
        // it has one; a plain box answers its first button). A window click on the button gives the same answer.
        if pressed && matches!(code, KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space) {
            if let Some(game) = self.game_screens.as_mut() {
                if game.answer_dialog(0) {
                    return true;
                }
            }
        }
        if pressed && code == KeyCode::Escape {
            if self.cancel_targeting() {
                return true;
            }
            // Escape drops a drag a screen holds back where it came from, before it closes anything
            if self.game_screens.as_mut().is_some_and(|g| g.abort_drag()) {
                return true;
            }
            if self.skip_dialogue_line() {
                return true;
            }
            // Escape ends a movie the cutscene plays first; the cutscene goes on from there
            if self.skip_cinematic_movie() {
                return true;
            }
            if let Some(cutscene) = self.cutscene.as_mut() {
                if cutscene.skip_to_marker(&mut self.world) {
                    return true;
                }
            }
            if let Some(cutscene) = self.cutscene.take() {
                cutscene.skip(&mut self.world);
                return true;
            }
            // Escape closes the top GUI screen, and with none open it opens the in-game menu
            if let Some(game) = self.game_screens() {
                game.escape();
                self.keys.clear();
                return true;
            }
            return false;
        }
        // F11 opens the screenshots gallery: the exe's start menu reaches it through the online features screen
        // (`GUICommunityFeatures`, out of scope), so the port gives it a key of its own (GUESSED)
        if pressed && code == KeyCode::F11 && !self.cinematic_active() && self.talk.is_none() {
            self.open_screenshots();
            return true;
        }
        // A cutscene pauses the talk: its hidden screen takes no keys, and a digit queues no reply for later
        if self.dialogue_open() && self.cinematic_active() {
            return true;
        }
        if self.talk.is_some() {
            if let Some(reply) = digit(code).or((code == KeyCode::Digit0).then_some(9)) {
                if pressed && self.keys.insert(code) && self.talk_has_replies() {
                    self.choices.push_back(reply);
                }
                return true;
            }
        }
        if self.dialogue_open() {
            if self.dialogue_line_in_progress() {
                return true;
            }
            // The screen takes the keys its focus uses (arrows, Enter)
            if let (Some(key), Some(player)) = (
                flash_key(code),
                self.dialogue.as_mut().and_then(|d| d.screens.top()),
            ) {
                if pressed {
                    player.key_down(key, 0);
                } else {
                    player.key_up(key, 0);
                }
            }
            if pressed
                && !self.keys.contains(&code)
                && matches!(code, KeyCode::Enter | KeyCode::NumpadEnter | KeyCode::Space)
            {
                self.dialogue_select();
            }
            if pressed {
                self.keys.insert(code);
            } else {
                self.keys.remove(&code);
            }
            return true;
        }
        // A book on display takes the navbar's keys (I, J, K, P, C, M): its own key closes it and another book's key
        // switches to it, as the bar's buttons do (`toggle_full_screen`). The press and the release are the bar's, so
        // the book does not see them.
        if let Some(screen) = super::navbar::book_key(code) {
            if self.top_book().is_some() {
                if pressed && self.keys.insert(code) {
                    self.toggle_full_screen(screen);
                }
                return true;
            }
        }
        if self.cinematic_input_blocked() {
            return true;
        }
        // A modal GUI takes the remaining keys before they reach the world.
        if self.game_modal() {
            if let Some(game) = self.game_screens.as_mut() {
                game.key(code, pressed);
            }
            return true;
        }
        if pressed {
            // A held key repeats: only the first press picks a reply or toggles the HUD
            let fresh = self.keys.insert(code);
            if fresh {
                if code == KeyCode::Backspace && viewer::features::COMMAND_QUEUE.on() {
                    for id in self.world.selected_members() {
                        let queue = self.world.command_queue(id);
                        if let Some(last) = queue.iter().rev().find(|c| {
                            let c = c.borrow();
                            c.player_issued
                                && !c.is_static
                                && (c.status == Status::Pending
                                    || matches!(c.body, Body::Walk { .. } | Body::Use { .. }))
                        }) {
                            self.world.cancel_command(id, last);
                            if self
                                .arrival
                                .as_ref()
                                .is_some_and(|a| Rc::ptr_eq(&a.handle, last))
                            {
                                self.arrival = None;
                            }
                        } else if queue.iter().any(|c| c.borrow().player_issued) {
                            self.world.cancel_approach(id);
                        }
                    }
                    self.attacking = None;
                    self.attack_prefix = None;
                    self.auto_goal = None;
                } else if let Some(slot) = quickslot(code) {
                    self.press_quickslot(slot);
                } else if is_bound(code, "ToggleInventory", KeyCode::KeyI) {
                    if self.talk.is_none() {
                        self.show_inventory(ObjectId::INVALID, ObjectId::INVALID);
                    }
                } else if is_bound(code, "TogglePause", KeyCode::Space) {
                    // TogglePause (`keybindings`: scan code 0x39): the world stops and the HUD shows PAUSED; a
                    // conversation's or a dialog box's Space (handled above) is not this one
                    self.user_paused = !self.user_paused;
                    if !self.user_paused {
                        self.world.training_event(EventType::TRAINING_UNPAUSE);
                    }
                    self.log(format_args!(
                        "the game is {}",
                        if self.user_paused {
                            "paused"
                        } else {
                            "running"
                        }
                    ));
                } else if is_bound(code, "HideMainInterface", KeyCode::KeyV) {
                    // HideMainInterface (`gui_options`: scan code 0x2f)
                    self.hud_shown = !self.hud_shown;
                } else if is_bound(code, "ToggleHoldParty", KeyCode::KeyH) {
                    // ToggleHoldParty (scan code 0x23)
                    self.toggle_hold();
                } else if is_bound(code, "ToggleTactics", KeyCode::Backslash) {
                    // ToggleTactics (scan code 0x2b)
                    self.open_tactics();
                } else if is_bound(code, "ToggleWorldMap", KeyCode::KeyN) {
                    // ToggleWorldMap (scan code 0x31): the exe's `ToggleFullScreenGUIMessage WorldMap`, as the bar's
                    // world map button sends it
                    self.toggle_full_screen("WorldMap");
                } else if is_bound(code, "ToggleJournal", KeyCode::KeyJ) {
                    self.open_journal();
                } else if is_bound(code, "ToggleMap", KeyCode::KeyM) {
                    self.toggle_area_map();
                } else if is_bound(code, "ToggleCharacterRecord", KeyCode::KeyC) {
                    self.open_character_record();
                } else if is_bound(code, "ToggleSkills", KeyCode::KeyK) {
                    // ToggleSkills (scan code 0x25) and ToggleSpellsTalents (0x19): the book's abilities pages
                    self.open_abilities(crate::screens::abilities::SKILLS);
                } else if is_bound(code, "ToggleSpellsTalents", KeyCode::KeyP) {
                    self.open_abilities(crate::screens::abilities::TALENTS);
                } else if let Some(slot) = party_slot(code) {
                    let shift = self.keys.contains(&KeyCode::ShiftLeft)
                        || self.keys.contains(&KeyCode::ShiftRight);
                    self.select_slot(slot, shift);
                } else if is_bound(code, "ToggleFullPartySelect", KeyCode::Equal)
                    || (code == KeyCode::KeyA && self.ctrl_down())
                {
                    // ToggleFullPartySelect: `=` and Ctrl+A (the table's secondary), or the keys it was rebound to
                    self.toggle_select_all();
                } else if let Some(slot) = (0..4).find(|slot| {
                    is_rebound(code, &format!("SelectPartyMember{}Inclusive", slot + 1))
                }) {
                    // SelectPartyMemberNInclusive on a key the player chose: the member joins the selection (the
                    // default, Shift with the slot key, is read above)
                    self.select_slot(slot, true);
                } else if is_bound(code, "SwapWeaponSets", KeyCode::Slash) {
                    // SwapWeaponSets (`gui_options`: scan code 0x35, the slash key)
                    self.swap_weapon_sets();
                } else if is_bound(code, "ToggleRunWalk", KeyCode::NumpadDivide) {
                    // ToggleRunWalk (`gui_options`: scan code 0xb5, the keypad slash)
                    self.toggle_run_walk();
                } else if code == KeyCode::BracketRight {
                    // The next hostile in view (see `cycle_target`); the install binds no key to it, so `]` is the port's
                    self.cycle_target(1);
                } else if code == KeyCode::BracketLeft {
                    self.cycle_target(-1);
                } else if is_bound(code, "ZoomIn", KeyCode::PageDown) {
                    // ZoomIn (scan code 0xd1), the secondary key of the wheel's zoom: one notch
                    self.wheel(1.0);
                } else if is_bound(code, "ZoomOut", KeyCode::PageUp) {
                    // ZoomOut (scan code 0xc9)
                    self.wheel(-1.0);
                }
            }
        } else {
            self.keys.remove(&code);
        }
        true
    }

    /// Whether a Control key is held.
    fn ctrl_down(&self) -> bool {
        self.keys.contains(&KeyCode::ControlLeft) || self.keys.contains(&KeyCode::ControlRight)
    }

    /// Whether a HighlightObjects key (Tab unless rebound) is held: the name plates of all show.
    pub(super) fn highlight_held(&self) -> bool {
        bound_keys("HighlightObjects", KeyCode::Tab)
            .iter()
            .any(|key| self.keys.contains(key))
    }

    /// Whether a conversation shows a reply menu now: the digit keys pick from it.
    pub(super) fn talk_has_replies(&self) -> bool {
        !self.dialogue_line_in_progress() && self.talk
            .as_ref()
            .is_some_and(|talk| !talk.replies.is_empty())
    }

    /// Whether the in-game menu asked to go back to the start menu (its Exit Game, once confirmed). Taken
    /// once: the front end then leaves the game.
    pub fn take_back_to_menu(&mut self) -> bool {
        let credits_open = self
            .game_screens
            .as_ref()
            .is_some_and(|game| game.has_screen("credits"));
        if start_menu_due(self.start_menu, credits_open) {
            self.start_menu = None;
            return true;
        }
        self.game_screens
            .as_mut()
            .is_some_and(GameScreens::take_back_to_menu)
    }

    /// The commands the in-game save screen sent (Load Game, Save Game, Delete Save) since the last call. The
    /// front end carries them out: loading a save replaces the whole play view.
    pub fn take_save_commands(&mut self) -> Vec<(String, Vec<String>)> {
        self.game_screens
            .as_mut()
            .map(GameScreens::take_save_commands)
            .unwrap_or_default()
    }

    /// The key the Controls tab of an Options screen on display waits for, if this press is it (see `GuiManager::take_remap`).
    pub fn take_remap(&mut self, code: KeyCode) -> bool {
        self.game_screens
            .as_mut()
            .is_some_and(|game| game.take_remap(code))
    }

    /// Whether the in-game screen `movie` (`saveload`, `menu`) is on display.
    #[cfg(test)]
    pub fn has_screen(&self, movie: &str) -> bool {
        self.game_screens
            .as_ref()
            .is_some_and(|game| game.has_screen(movie))
    }

    /// Close the in-game screen that is on top (the save screen, after the save it made).
    pub fn close_top_screen(&mut self) {
        if let Some(game) = self.game_screens.as_mut() {
            game.hide_top();
        }
    }

    /// Re-read the saves folder into the in-game save screen (after a delete).
    pub fn refresh_save_list(&mut self) {
        if let Some(game) = self.game_screens.as_mut() {
            game.refresh_save_list();
        }
    }

    /// Select the party member in HUD slot `slot` (F1 to F4); with `add` (Shift) it joins the
    /// selection (`SelectPartyMemberNInclusive`), and selecting a selected member alone leaves it.
    pub fn select_slot(&mut self, slot: usize, add: bool) {
        let party = self.world.party();
        let Some(&member) = party.get(slot) else {
            return;
        };
        if self.world.is_dead(member) {
            return;
        }
        let mut chosen = if add {
            self.world.selected_members()
        } else {
            Vec::new()
        };
        if add && chosen.contains(&member) && chosen.len() > 1 {
            chosen.retain(|&m| m != member);
        } else if !chosen.contains(&member) {
            chosen.push(member);
        }
        self.world.player_select(&chosen);
        self.log(format_args!("selected {chosen:?}"));
    }

    /// `=` or the portraits' toggle: select the whole party, or only the hero when all are selected.
    pub fn toggle_select_all(&mut self) {
        let party = self.world.party();
        if self.world.selected_members().len() == party.len() && party.len() > 1 {
            self.world.player_select(&party[..1]);
        } else {
            let all = party.clone();
            self.world.player_select(&all);
        }
        self.log(format_args!("selected {:?}", self.world.selected_members()));
    }

    /// Release every held key and button (the game is left).
    pub fn release_all(&mut self) {
        self.keys.clear();
        self.press = None;
        self.right_press = None;
        self.selection_drag = false;
        self.left_on_hud = false;
        self.right_on_hud = false;
        self.orbit_from = None;
    }
}

impl Play {
    /// ToggleRunWalk: the party's orders run or walk by default (see [`runs`]). The log says which.
    fn toggle_run_walk(&mut self) {
        self.run_default = !self.run_default;
        self.log(format_args!(
            "the party {} by default",
            if self.run_default { "runs" } else { "walks" }
        ));
    }

    /// ToggleHoldParty: the followers hold their ground (see [`dragonage::world::World::hold_party`]), and the next
    /// press lets them follow again.
    pub fn toggle_hold(&mut self) {
        let hold = self.held.is_none();
        self.set_hold(hold);
    }

    /// Whether the party is on hold (see [`Play::toggle_hold`]).
    #[cfg(test)]
    pub fn is_held(&self) -> bool {
        self.held.is_some()
    }

    /// Put the party on hold or let it follow, and show the state on the portraits' hold button (`Party.HoldPositions`).
    pub(super) fn set_hold(&mut self, hold: bool) {
        match self.held.take() {
            Some(before) if !hold => {
                self.world.release_party(&before);
                self.log(format_args!("the party follows again"));
            }
            Some(before) => self.held = Some(before),
            None if hold => {
                self.held = Some(self.world.hold_party());
                self.log(format_args!("the party holds"));
            }
            None => {}
        }
        if let Some(hud) = self.hud.as_mut() {
            let held = self.held.is_some();
            hud.set_value_of(
                crate::hud::PORTRAITS,
                "Party.HoldPositions",
                HostValue::Boolean(held),
            );
        }
    }

    /// The portraits' hold button sets `Party.HoldPositions` (its OnButtonAction holds, its OnSecondaryButtonAction
    /// lets go), so the button's value is taken as the party's order when it differs from the hold.
    pub fn hold_button(&mut self) {
        let Some(hud) = self.hud.as_ref() else {
            return;
        };
        if let HostValue::Boolean(hold) = hud.value_of(crate::hud::PORTRAITS, "Party.HoldPositions")
        {
            if hold != self.held.is_some() {
                self.set_hold(hold);
            }
        }
    }
}

/// Whether `ShowStartMenu` (see `Play::start_menu`) takes the game back to the start menu now: at once, or once the
/// credits it opened are closed.
fn start_menu_due(asked: Option<bool>, credits_open: bool) -> bool {
    asked.is_some_and(|after_credits| !(after_credits && credits_open))
}

#[cfg(test)]
mod run_walk_and_pan_tests {
    use super::*;

    /// Pass 796: the Controls options scale and flip the mouse look, scale the wheel zoom and swap the buttons; the
    /// exe's defaults (1.0, 2.0, off) are the port's old constants.
    #[test]
    fn the_mouse_options_scale_flip_and_swap() {
        assert_eq!(orbit_turn(10.0, 5.0, 1.0, false, false), (-3.0, 1.5));
        assert_eq!(orbit_turn(10.0, 5.0, 2.0, false, false), (-6.0, 3.0));
        assert_eq!(orbit_turn(10.0, 5.0, 1.0, true, true), (3.0, -1.5));
        assert!((zoom_per_step(2.0) - 0.1).abs() < 1e-6);
        assert!((zoom_per_step(3.0) - 0.15).abs() < 1e-6);
        assert_eq!(swap_buttons(MouseButton::Left, true), MouseButton::Right);
        assert_eq!(swap_buttons(MouseButton::Right, true), MouseButton::Left);
        assert_eq!(swap_buttons(MouseButton::Left, false), MouseButton::Left);
        assert_eq!(swap_buttons(MouseButton::Middle, true), MouseButton::Middle);
    }

    #[test]
    fn selection_drag_accepts_either_direction_and_ignores_small_pointer_jitter() {
        let start = (120.0, 80.0);
        assert!(!dragged(start, (120.0 + CLICK_SLOP, 80.0)));
        assert!(dragged(start, (120.0, 80.0 + CLICK_SLOP + 1.0)));
        let rect = SelectionBox::between(start, (20.0, 30.0));
        assert!(rect.contains((20.0, 30.0)));
        assert!(rect.contains((120.0, 80.0)));
        assert!(rect.contains((70.0, 50.0)));
        assert!(!rect.contains((19.0, 50.0)));
    }

    #[test]
    fn shift_runs_only_when_the_party_walks_by_default() {
        assert!(runs(false, true));
        assert!(!runs(false, false));
        assert!(!runs(true, true));
        assert!(runs(true, false));
    }

    #[test]
    fn arrows_pan_with_the_heading_and_wasd_does_not() {
        let held = |keys: &'static [KeyCode]| move |code: KeyCode| keys.contains(&code);
        // At heading 0 the camera looks along +X, so Up is +X and Right is -Y (as D steers)
        let up = pan_direction(0.0, held(&[KeyCode::ArrowUp])).unwrap();
        assert!((up - Vec3::X).length() < 1e-5, "{up:?}");
        let right = pan_direction(0.0, held(&[KeyCode::ArrowRight])).unwrap();
        assert!((right - Vec3::NEG_Y).length() < 1e-5, "{right:?}");
        assert_eq!(pan_direction(0.0, held(&[KeyCode::KeyW])), None);
        assert_eq!(
            pan_direction(0.0, held(&[KeyCode::ArrowUp, KeyCode::ArrowDown])),
            None
        );
    }
}

#[cfg(test)]
mod auto_door_tests {
    use super::*;

    #[test]
    fn a_failed_walk_uses_each_door_once_for_its_goal_and_then_gives_up() {
        let near = ObjectId(1);
        let far = ObjectId(2);
        let doors = [(1.0, 0, near), (4.0, 1, far)];
        assert_eq!(pick_auto_door(&doors, &[], 6), Some(0));
        assert_eq!(pick_auto_door(&doors, &[near], 6), Some(1));
        assert_eq!(pick_auto_door(&doors, &[near, far], 6), None);
        // The cap stops a walk even when a new door is in reach.
        let more = [(0.5, 2, ObjectId(3))];
        assert_eq!(pick_auto_door(&more, &[near, far], 2), None);
        assert_eq!(pick_auto_door(&more, &[near], 2), Some(2));
        assert_eq!(pick_auto_door(&[], &[], 6), None);
    }

    #[test]
    fn show_start_menu_waits_for_the_credits_it_opened() {
        assert!(!start_menu_due(None, false));
        assert!(start_menu_due(Some(false), true));
        assert!(!start_menu_due(Some(true), true));
        assert!(start_menu_due(Some(true), false));
    }
}

/// A creature answers to a blueprint name when its resref or its tag is the name (a talk script gives a companion's tag).
fn names_blueprint(resref: &str, tag: &str, name: &str) -> bool {
    resref == name || tag == name
}

#[cfg(test)]
mod blueprint_name_tests {
    use super::names_blueprint;

    /// Pass 714: `play talk gen00fl_loghain` found no creature (the save's Loghain has another resref), the hero spoke instead.
    #[test]
    fn a_creature_answers_to_its_resref_or_its_tag() {
        assert!(names_blueprint("gen00fl_dog", "gen00fl_dog", "gen00fl_dog"));
        assert!(names_blueprint(
            "loghain_x",
            "gen00fl_loghain",
            "gen00fl_loghain"
        ));
        assert!(names_blueprint(
            "gen00fl_loghain",
            "other",
            "gen00fl_loghain"
        ));
        assert!(!names_blueprint("loghain_x", "other", "gen00fl_loghain"));
    }
}
