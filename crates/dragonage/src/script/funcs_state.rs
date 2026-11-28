//! Routines whose engine side is not ported yet: follower and game state, conversations, saves,
//! interaction, pools, combat commands and the warning print. Effects, items and damage are in
//! `funcs_rules`.
//!
//! Each routine records what the script set in [`StateStore`], on the world, and returns a
//! default of its return type when nothing has been set. The C++ left them unimplemented, so the
//! defaults are inferred from the return types and the real call sites. Unverified against the
//! engine. Nothing reads most of this state yet; it is kept for the code that will.

use crate::det::{HashMap, HashSet};
use nwscript::{Error, FunctionContext, ObjectId, Variable};

use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetFollowerState", get_follower_state),
    ("GetGameMode", get_game_mode),
    ("BeginConversation", begin_conversation),
    ("ClearAmbientDialogs", clear_ambient_dialogs),
    ("DoAutoSave", do_auto_save),
    ("SetObjectInteractive", set_object_interactive),
    ("RevealCurrentMap", reveal_current_map),
    ("SetTrainingMode", set_training_mode),
    ("CreatePool", create_pool),
    ("GetCombatState", get_combat_state),
    ("SetCreatureGoreLevel", set_creature_gore_level),
    ("Warning", warning),
    ("GetAppearanceType", get_appearance_type),
    ("Random", random),
    ("SetCreatureIsStatue", set_creature_is_statue),
    ("SetMapPinState", set_map_pin_state),
    ("GetMapPinState", get_map_pin_state),
    ("GetCreatureGoreLevel", get_creature_gore_level),
    ("ApplyEffectVisualEffect", apply_effect_visual_effect),
    ("StorePartyInventory", store_party_inventory),
    ("RestorePartyInventory", restore_party_inventory),
    ("StoreFollowerInventory", store_follower_inventory),
    ("RestoreFollowerInventory", restore_follower_inventory),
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

/// A conversation a script began. Nothing shows it yet.
#[derive(Debug, Clone, PartialEq)]
pub struct ConversationRequest {
    pub speaker: ObjectId,
    pub listener: ObjectId,
    pub resref: String,
}

/// The state the routines of this module record.
#[derive(Default)]
pub struct StateStore {
    /// Group ids read from blueprints, by object.
    groups: HashMap<ObjectId, i32>,
    /// Objects a script marked dead.
    dead: HashSet<ObjectId>,
    /// Objects a script made non-interactive. Absent means interactive.
    non_interactive: HashSet<ObjectId>,
    /// Creatures' gore levels, as SetCreatureGoreLevel set them.
    gore: HashMap<ObjectId, f32>,
    /// Creatures a script made statues.
    statues: HashSet<ObjectId>,
    /// Map pin states, as SetMapPinState set them.
    map_pins: HashMap<ObjectId, i32>,
    /// State of the generator behind Random. Zero means not seeded yet.
    rng: u64,
    pub(crate) game_mode: i32,
    /// Last explicit save policy from a game mode. GUI and camera overlays inherit it.
    pub(crate) player_save_blocked: bool,
    pub(crate) autosaves: u32,
    /// `ClearAmbientDialogs` calls since the play layer last took them: the creature, or `INVALID` for everyone
    /// (see `World::take_ambient_clears`).
    pub(crate) ambient_clears: Vec<ObjectId>,
    /// An autosave was asked for since the front end last took it (`DoAutoSave`, see `World::take_autosave`).
    pub(crate) autosave_due: bool,
    pub(crate) map_revealed: bool,
    /// `SaveGamePostCampaign` was called since the front end last took it (`World::take_post_campaign`).
    pub(crate) post_campaign_due: bool,
    /// `TakeScreenshot` or `Screenshot` was called since the front end last took it (`World::take_screenshot_request`).
    pub(crate) screenshot_due: bool,
    /// The Ostagar tutorial's step (`SetTrainingMode(n)`, 0 off): a non-zero value sends TRAINING_BEGIN with `n` to
    /// `genev_tutorial` (see [`World::begin_training`]).
    pub(crate) training_mode: i32,
    /// The step `BeginTrainingStep(step, event, default)` waits in, and the event that moves it on (see
    /// [`World::training_event`]).
    pub(crate) training_wait: Option<(i32, i32)>,
    pub(crate) conversations: Vec<ConversationRequest>,
    /// Whether a conversation runs in the play layer. The app sets it when a talk starts and clears it when the
    /// talk ends; GetGameMode answers 4 (the dialog state) while it runs.
    pub(crate) talking: bool,
    /// The two actors that entered the foreground conversation. Ambient barks use no dialogue state.
    pub(crate) dialogue_participants: Option<[ObjectId; 2]>,
    /// Whether the running conversation is ambient (DialogIsAmbient reads it: the engine keeps it at
    /// game+0x214, set when a conversation starts from the dialog's `Ambient` flag).
    pub(crate) dialog_ambient: bool,
    /// The `param` of the conversation condition or action that is running (GetConversationEntryParameter reads
    /// it: object manager +0x210, set by 0x7eedc0 when a line's script is called).
    pub(crate) conversation_param: i32,
    pub(crate) pools: Vec<String>,
}

impl StateStore {
    pub(crate) fn cached_group(&self, id: ObjectId) -> Option<i32> {
        self.groups.get(&id).copied()
    }

    pub(crate) fn cache_group(&mut self, id: ObjectId, group: i32) {
        self.groups.insert(id, group);
    }

    pub(crate) fn is_dead(&self, id: ObjectId) -> bool {
        self.dead.contains(&id)
    }

    /// Whether the object can be interacted with. Objects are, unless SetObjectInteractive cleared it.
    pub(crate) fn is_interactive(&self, id: ObjectId) -> bool {
        !self.non_interactive.contains(&id)
    }

    pub(crate) fn set_interactive(&mut self, id: ObjectId, interactive: bool) {
        if interactive {
            self.non_interactive.remove(&id);
        } else {
            self.non_interactive.insert(id);
        }
    }

    pub fn mark_dead(&mut self, id: ObjectId, dead: bool) {
        if dead {
            self.dead.insert(id);
        } else {
            self.dead.remove(&id);
        }
    }

    /// The creatures with a gore level above zero, by object id.
    pub(crate) fn gored(&self) -> Vec<(ObjectId, f32)> {
        let mut all: Vec<_> = self
            .gore
            .iter()
            .filter(|(_, &level)| level > 0.0)
            .map(|(&id, &level)| (id, level))
            .collect();
        all.sort_by_key(|(id, _)| id.0);
        all
    }

    pub(crate) fn gore_level(&self, id: ObjectId) -> f32 {
        self.gore.get(&id).copied().unwrap_or(0.0)
    }

    /// Whether a script made the creature a statue (`SetCreatureIsStatue`).
    pub(crate) fn is_statue(&self, id: ObjectId) -> bool {
        self.statues.contains(&id)
    }

    pub(crate) fn set_statue(&mut self, id: ObjectId, on: bool) {
        if on {
            self.statues.insert(id);
        } else {
            self.statues.remove(&id);
        }
    }

    /// The gore level of a creature, held to 0..1 (SetCreatureGoreLevel, and a cutscene's gore track).
    pub fn set_gore_level(&mut self, id: ObjectId, level: f32) {
        self.gore.insert(id, level.clamp(0.0, 1.0));
    }

    /// Drop what is kept for an object that has been removed from the world.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.groups.remove(&id);
        self.dead.remove(&id);
        self.non_interactive.remove(&id);
        self.gore.remove(&id);
        self.statues.remove(&id);
        self.map_pins.remove(&id);
    }

    /// Restart the script generator from `seed` (the harness's `DAO_SCRIPT_SEED`). A zero seed is the
    /// unseeded start: the generator then takes its default state.
    pub(crate) fn seed(&mut self, seed: u64) {
        self.rng = seed;
    }

    /// The next value of the generator, in `0..max`. Deterministic: the same script runs give the
    /// same numbers. `max` of 0 or less gives 0.
    pub(crate) fn random_below(&mut self, max: i32) -> i32 {
        if self.rng == 0 {
            self.rng = 0x2545_F491_4F6C_DD1D;
        }
        // xorshift64, which never reaches zero from a nonzero state.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        if max <= 0 {
            0
        } else {
            (self.rng % max as u64) as i32
        }
    }
}

/// Restart the script generator behind `Random` from `seed`. The harness's `DAO_SCRIPT_SEED` sets it, so the same
/// scenario run with different seeds rolls differently (the trips' random encounters, among others).
pub fn seed_script_random(world: &mut World, seed: u64) {
    world.script.state.seed(seed);
}

/// `Random(max)`: an int in `0..max`.
fn random(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let max = ctx.params[0].as_int()?;
    ctx.ret = Variable::Int(world.script.state.random_below(max));
    Ok(())
}

/// Statue state is kept for the renderer, which is not ported. Nonzero makes a statue.
fn set_creature_is_statue(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        let set = &mut world.script.state.statues;
        if flag == 0 {
            set.remove(&id);
        } else {
            set.insert(id);
        }
    }
    Ok(())
}

#[cfg(test)]
impl StateStore {
    pub(crate) fn clear_map_pin_for_tests(&mut self, pin: ObjectId) {
        self.map_pins.remove(&pin);
    }
}

impl World {
    /// The map-pin state a script set on `pin` (`SetMapPinState`: 0 or 1), None for a pin no script touched.
    pub fn map_pin_state(&self, pin: ObjectId) -> Option<i32> {
        self.script.state.map_pins.get(&pin).copied()
    }

    /// Set the map-pin state of `pin` as `SetMapPinState` does (a load puts a saved note's state back).
    pub fn set_map_pin_state(&mut self, pin: ObjectId, state: i32) {
        self.script.state.map_pins.insert(pin, (state != 0) as i32);
    }
}

/// `SetMapPinState(pin, state)` (handler 0x65ed90 -> 0x7c4930): the engine passes only whether
/// the state is nonzero to the pin.
fn set_map_pin_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = (ctx.params[1].as_int()? != 0) as i32;
    if let Some(id) = object_param(world, ctx, 0) {
        world.script.state.map_pins.insert(id, state);
    }
    Ok(())
}

/// `ApplyEffectVisualEffect(source, target, vfx, _, duration, _)`: queues the visual `vfx` (a
/// `vfx_base` id, the third argument; unverified, see `presentation-vfx-audio.md` 1.3) on the
/// target for the duration. The window plays it, see [`crate::effects_visual`]. The source and flags are not used.
/// The executable stores argument 3 as the effect duration type (0x65d3ed).
fn apply_effect_visual_effect(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    ctx.params[0].as_object()?;
    let target = ctx.params[1].as_object()?;
    let vfx = ctx.params[2].as_int()?;
    let duration_type = ctx.params[3].as_int()?;
    let duration = ctx.params[4].as_float()?;
    world.push_visual_request_typed(target, vfx, duration, duration_type);
    Ok(())
}

/// `StorePartyInventory(placeable)`: the party's items go into the placeable's container (handler 0x665cf0 moves
/// the party inventory into the store placeable; the port moves every pooled item, see `World::store_party_items`).
fn store_party_inventory(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.params[0].as_object()?;
    if let Some(container) = object_param(world, ctx, 0) {
        world.store_party_items(container);
    }
    Ok(())
}

/// `RestorePartyInventory(placeable)`: the items of the placeable's container go back to the party backpack. The
/// engine's handler (0x665df0) is not decoded beyond its shape (ROUTINES 347); this is the inverse of the store.
fn restore_party_inventory(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.params[0].as_object()?;
    if let Some(container) = object_param(world, ctx, 0) {
        world.restore_party_items(container);
    }
    Ok(())
}

/// `StoreFollowerInventory(creature, container)`: the creature's items (worn and carried) go into the container
/// (handler 0x665d50 -> 0x638eb0; the port's rule is in `World::store_follower_items`). The captured Warden's and
/// Alistair's gear goes this way when the fort's enter script runs (gaps/playthrough-blockers.md, pass 183).
fn store_follower_inventory(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    if let (Some(creature), Some(container)) =
        (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        world.store_follower_items(creature, container);
    }
    Ok(())
}

/// `RestoreFollowerInventory(creature, container)`: the container's items go back to the creature (handler
/// 0x665e50 -> 0x639290). An item worn when the store took it off is worn again in its slot (the port's rule is in
/// `World::restore_follower_items`); the others come back carried.
fn restore_follower_inventory(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    if let (Some(creature), Some(container)) =
        (object_param(world, ctx, 0), object_param(world, ctx, 1))
    {
        world.restore_follower_items(creature, container);
    }
    Ok(())
}

/// `GetFollowerState(creature)`: the state SetFollowerState stored for the creature. Handler 0x65e670 looks the
/// creature up in a map of the party manager (0x632810) and answers 0 when it has no entry. The port also answers
/// 1 for a party member other than the hero that no script has given a state yet, because the app puts the
/// party together without running the recruiting scripts (which would call SetFollowerState).
fn get_follower_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    // The hero is in the party too: `sys_reward_h` pays a party member only when its state is not 0, and the hero gets
    // its share of kill XP that way (see gaps/progression-and-quests.md G1). `World::follower_state` holds the rule.
    let state = match object_param(world, ctx, 0) {
        Some(id) => world.follower_state(id),
        None => 0,
    };
    ctx.ret = Variable::Int(state);
    Ok(())
}

/// `GetGameMode()` (0x65e490): the id of the current state of the GameModeController. A cutscene that plays is the
/// cutscene state (5: LoadCutscene 0x66d230 makes it current) and a running conversation is the dialog state (4:
/// BeginConversation 0x6976b0). Otherwise it is the mode the script set (SetGameMode 0x65e4e0).
fn get_game_mode(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.game_mode());
    Ok(())
}

/// `BeginConversation(initiator, owner, resref)` (handler 0x65d9a0 -> 0x6976b0 on the second
/// object): the conversation runs on the second object, which must be a live, active object, and
/// the call answers whether it started. When both objects are the same the initiator becomes the
/// hero. The resource name is cut at its first '.'. The request is queued for the UI to run;
/// nothing is queued, and 0 is returned, when the owner does not exist or is dead.
fn begin_conversation(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let resref = ctx.params[2].as_str()?;
    let resref = resref.split('.').next().unwrap_or_default().to_string();
    let first = ctx.params[0].as_object()?;
    let owner = ctx.params[1].as_object()?;
    let started = if object_param(world, ctx, 1).is_some() && !world.is_dead(owner) {
        let speaker = if first == owner {
            world.hero().unwrap_or(first)
        } else {
            first
        };
        world.script.state.conversations.push(ConversationRequest {
            speaker,
            listener: owner,
            resref,
        });
        true
    } else {
        false
    };
    ctx.ret = Variable::Int(started as i32);
    Ok(())
}

/// `ClearAmbientDialogs(object)` (handler 0x6510f0): clears the ambient dialog queue (for the
/// object, or for everyone when the object is invalid) and always returns 1. The play layer runs the ambient
/// conversations, so this only records the call (`World::take_ambient_clears`).
fn clear_ambient_dialogs(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let object = ctx.params[0].as_object()?;
    world.script.state.ambient_clears.push(object);
    ctx.ret = Variable::Int(1);
    Ok(())
}

/// `DoAutoSave` (0x660b20). The exe writes the save only when the autosave option is on; the front end does the
/// writing and the option check (it owns the screen and the saves folder), so this only asks for it.
fn do_auto_save(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.script.state.autosaves += 1;
    world.script.state.autosave_due = true;
    Ok(())
}

/// Nonzero makes the object interactive, zero makes it not.
fn set_object_interactive(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flag = ctx.params[1].as_int()?;
    if let Some(id) = object_param(world, ctx, 0) {
        // A placeable's interactive state is its usable flag: the template's Useable is the start, and the
        // script sets it again (the Proving gate's door is Useable 0 until the gate's plot makes it
        // interactive, `bdc100pt_gateguard`). The use path reads the same flag.
        if let Some(object) = world.object_mut(id) {
            if object.object_type & crate::world::object_type::PLACEABLE != 0 {
                // GUESSED (pass 752, `crate::guessed`): the Anvil's apparatus controls stay usable during its puzzle
                if flag != 0 || !world.guessed_keeps_usable(id) {
                    if let Some(object) = world.object_mut(id) {
                        object.usable = flag != 0;
                    }
                }
                return Ok(());
            }
        }
        world.script.state.set_interactive(id, flag != 0);
    }
    Ok(())
}

fn reveal_current_map(world: &mut World, _ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    world.script.state.map_revealed = true;
    Ok(())
}

fn set_training_mode(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mode = ctx.params[0].as_int()?;
    world.script.state.training_mode = mode;
    if mode == 0 {
        world.script.state.training_wait = None;
    } else {
        world.begin_training(mode);
    }
    Ok(())
}

/// Create a named pool. Returns 1 when it is new, else 0.
fn create_pool(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let name = ctx.params[0].as_str()?.to_string();
    let pools = &mut world.script.state.pools;
    let created = !pools.contains(&name);
    if created {
        pools.push(name);
    }
    ctx.ret = Variable::Int(created as i32);
    Ok(())
}

/// There is no combat model, so nothing is in combat.
fn get_combat_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = object_param(world, ctx, 0);
    ctx.ret = Variable::Int(
        id.and_then(|id| world.rules.creatures.get(&id))
            .map_or(0, |c| c.combat_state),
    );
    Ok(())
}

/// `SetCreatureGoreLevel(creature, level)` (handler 0x65d650 -> 0x747c40): the level is clamped
/// to 0..1 and copied into the seven blood fields of the creature's gore component.
fn set_creature_gore_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let level = ctx.params[1].as_float()?;
    if let Some(id) = object_param(world, ctx, 0) {
        world.script.state.set_gore_level(id, level);
    }
    Ok(())
}

/// `GetAppearanceType(object)` (handler 0x65d6d0): the appearance row of a creature (the word at
/// +0x58 of its appearance component) or of a placeable (+0x4f0); -1 for any other object or a
/// missing one. A row SetAppearanceType recorded wins; otherwise the blueprint's `Appearance_Type`
/// (in `Appearance Data`) or `Appearance`, and 0 when the object has no blueprint.
fn get_appearance_type(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.params[0].as_object()?;
    let appearance = object_param(world, ctx, 0).map_or(-1, |id| appearance_of(world, id));
    ctx.ret = Variable::Int(appearance);
    Ok(())
}

pub(crate) fn appearance_of(world: &World, id: ObjectId) -> i32 {
    use crate::world::object_type;
    let Some(object) = world.object(id) else {
        return -1;
    };
    let creature = object.object_type & object_type::CREATURE != 0;
    let placeable = object.object_type & object_type::PLACEABLE != 0;
    if !creature && !placeable {
        return -1;
    }
    if creature {
        if let Some(&row) = world.creation.appearance.get(&id) {
            return row;
        }
    }
    let (ext, magic) = if creature {
        ("utc", b"UTC ")
    } else {
        ("utp", b"UTP ")
    };
    let Some(gff) = world.cached_blueprint(&object.resref, ext, magic) else {
        return 0;
    };
    let top = gff.top();
    if creature && top.has_field("Appearance Data") {
        if let Some(row) = top
            .strukt("Appearance Data")
            .ok()
            .and_then(|data| data.get_sint("Appearance_Type").ok().flatten())
        {
            return row as i32;
        }
    }
    top.get_uint("Appearance")
        .ok()
        .flatten()
        .map_or(0, |row| row as i32)
}

/// `GetMapPinState(pin)` (handler 0x65ee00): the state field of the map pin (+0x444), -1 for a
/// missing object. The state SetMapPinState recorded, or 0 for a pin it never touched (the
/// engine's initial value is not known).
fn get_map_pin_state(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let state = match object_param(world, ctx, 0) {
        Some(id) => world.script.state.map_pins.get(&id).copied().unwrap_or(0),
        None => -1,
    };
    ctx.ret = Variable::Int(state);
    Ok(())
}

/// The gore level SetCreatureGoreLevel recorded, or 0 if none was set (unverified default).
fn get_creature_gore_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let level = object_param(world, ctx, 0)
        .and_then(|id| world.script.state.gore.get(&id).copied())
        .unwrap_or(0.0);
    ctx.ret = Variable::Float(level);
    Ok(())
}

/// The warning text goes to the script log, as `WARNING: text`.
fn warning(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let text = ctx.params[0].as_str()?.to_string();
    world.script.push_log(format!("WARNING: {text}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    /// GetGameMode while a cutscene plays: LoadCutscene (0x66d230) makes the cutscene state current, which is
    /// mode 5, whatever mode the script last set.
    #[test]
    fn the_game_mode_is_the_cutscene_while_one_plays() {
        let mut world = crate::world::test_world();
        world.start_cutscene(
            "test",
            ObjectId::INVALID,
            crate::cutscene::Cutscene::default(),
        );
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetGameMode", vec![]), Variable::Int(5));
    }

    /// GetGameMode during a conversation: BeginConversation (0x6976b0) makes the dialog state current, mode 4.
    /// When the talk ends the answer is the mode the script set again.
    #[test]
    fn the_game_mode_is_the_dialog_while_a_conversation_runs() {
        let mut world = crate::world::test_world();
        world.set_talk_running(true);
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(invoke(&mut h, "GetGameMode", vec![]), Variable::Int(4));
        }
        world.set_talk_running(false);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetGameMode", vec![]), Variable::Int(0));
    }

    #[test]
    fn visual_effect_request_retains_engine_duration_type() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        {
            let mut host = DaHost::dao(&mut world);
            invoke(
                &mut host,
                "ApplyEffectVisualEffect",
                vec![
                    Variable::Object(pc),
                    Variable::Object(pc),
                    Variable::Int(3006),
                    Variable::Int(5),
                    Variable::Float(0.0),
                    Variable::Int(0),
                ],
            );
        }
        let visuals = world.take_visual_requests();
        assert_eq!(visuals.len(), 1);
        assert_eq!(visuals[0].vfx, 3006);
        assert_eq!(visuals[0].duration_type, 5);
    }

    #[test]
    fn gore_level_is_clamped_to_the_unit_interval() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        for (set, read) in [(3.5, 1.0), (-2.0, 0.0), (0.25, 0.25)] {
            invoke(
                &mut h,
                "SetCreatureGoreLevel",
                vec![Variable::Object(pc), Variable::Float(set)],
            );
            assert_eq!(
                invoke(&mut h, "GetCreatureGoreLevel", vec![Variable::Object(pc)]),
                Variable::Float(read)
            );
        }
    }

    /// Pass 798: the view draws the creatures with a gore level above zero, and none while the gore option is off.
    #[test]
    fn creatures_with_a_gore_level_are_listed_unless_gore_is_off() {
        let mut world = crate::world::test_world();
        let (a, b) = (world.create_fake_pc(), world.create_fake_pc());
        world.set_cutscene_gore(b, 0.5);
        world.set_cutscene_gore(a, 0.0);
        assert_eq!(world.gored_creatures(), vec![(b, 0.5)]);
        world.set_show_gore(false);
        assert!(world.gored_creatures().is_empty());
    }

    /// The hero is a party member, so its follower state is 1 (the state `sys_reward_h` needs to pay it a share of
    /// kill XP); a creature outside the party has 0, and a state a script set is kept.
    #[test]
    fn the_hero_is_in_the_party_with_follower_state_one() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        let ally = world.create_fake_pc();
        let foe = world.create_fake_pc();
        world.set_party(vec![hero, ally]);
        let state = |world: &mut World, id: ObjectId| {
            let mut h = DaHost::dao(world);
            invoke(&mut h, "GetFollowerState", vec![Variable::Object(id)])
        };
        assert_eq!(state(&mut world, hero), Variable::Int(1));
        assert_eq!(state(&mut world, ally), Variable::Int(1));
        assert_eq!(state(&mut world, foe), Variable::Int(0));
    }

    #[test]
    fn appearance_type_is_minus_one_for_anything_but_a_creature_or_placeable() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let wp = world.insert(crate::world::Object::new(
            crate::world::object_type::WAYPOINT,
            "wp",
        ));
        let mut h = DaHost::dao(&mut world);
        let ask = |h: &mut DaHost<'_>, id: ObjectId| {
            invoke(h, "GetAppearanceType", vec![Variable::Object(id)])
        };
        assert_eq!(ask(&mut h, wp), Variable::Int(-1));
        assert_eq!(ask(&mut h, ObjectId::INVALID), Variable::Int(-1));
        // A creature with no blueprint answers 0.
        assert_eq!(ask(&mut h, pc), Variable::Int(0));
    }

    #[test]
    fn map_pin_state_is_a_flag_and_minus_one_without_the_object() {
        let mut world = crate::world::test_world();
        let pin = world.create_fake_pc();
        let mut h = DaHost::dao(&mut world);
        invoke(
            &mut h,
            "SetMapPinState",
            vec![Variable::Object(pin), Variable::Int(5)],
        );
        assert_eq!(
            invoke(&mut h, "GetMapPinState", vec![Variable::Object(pin)]),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "GetMapPinState",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Int(-1)
        );
    }

    #[test]
    fn clear_ambient_dialogs_always_answers_one_and_is_taken_by_the_play_layer() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "ClearAmbientDialogs",
                vec![Variable::Object(ObjectId::INVALID)]
            ),
            Variable::Int(1)
        );
        assert_eq!(world.take_ambient_clears(), vec![ObjectId::INVALID]);
        assert!(world.take_ambient_clears().is_empty());
    }

    #[test]
    fn begin_conversation_queues_a_request_for_a_live_speaker() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let other = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            let started = invoke(
                &mut h,
                "BeginConversation",
                vec![
                    Variable::Object(pc),
                    Variable::Object(other),
                    Variable::String("arl100_talk".into()),
                ],
            );
            assert_eq!(started, Variable::Int(1));
            // The owner (second object) must exist; the extension of the name is cut off.
            let refused = invoke(
                &mut h,
                "BeginConversation",
                vec![
                    Variable::Object(pc),
                    Variable::Object(ObjectId::INVALID),
                    Variable::String("x".into()),
                ],
            );
            assert_eq!(refused, Variable::Int(0));
            let with_extension = invoke(
                &mut h,
                "BeginConversation",
                vec![
                    Variable::Object(other),
                    Variable::Object(pc),
                    Variable::String("arl100_talk.dlg".into()),
                ],
            );
            assert_eq!(with_extension, Variable::Int(1));
        }
        assert_eq!(
            world.script.state.conversations,
            vec![
                ConversationRequest {
                    speaker: pc,
                    listener: other,
                    resref: "arl100_talk".into(),
                },
                ConversationRequest {
                    speaker: other,
                    listener: pc,
                    resref: "arl100_talk".into(),
                },
            ]
        );
    }

    #[test]
    fn saves_and_map_reveals_are_recorded() {
        let mut world = crate::world::test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "DoAutoSave", vec![]);
            invoke(&mut h, "DoAutoSave", vec![]);
            invoke(&mut h, "RevealCurrentMap", vec![]);
            invoke(&mut h, "SetTrainingMode", vec![Variable::Int(1)]);
            invoke(&mut h, "SaveGamePostCampaign", vec![]);
        }
        assert!(
            world.take_post_campaign(),
            "the post-campaign save is asked for once"
        );
        assert!(!world.take_post_campaign());
        assert_eq!(world.script.state.autosaves, 2);
        assert!(world.script.state.map_revealed);
        assert_eq!(world.script.state.training_mode, 1);
    }

    /// Pass 751: `TakeScreenshot` and `Screenshot` ask the front end for the Print Screen shot, once per ask.
    #[test]
    fn the_screenshot_routines_ask_for_the_print_screen_shot() {
        let mut world = crate::world::test_world();
        assert!(!world.take_screenshot_request());
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "TakeScreenshot", vec![]);
        }
        assert!(world.take_screenshot_request());
        assert!(!world.take_screenshot_request(), "taken once");
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "Screenshot", vec![]);
        }
        assert!(world.take_screenshot_request());
    }

    /// Two `DoAutoSave` calls in a frame ask for one autosave, and the ask is taken once.
    #[test]
    fn auto_save_asks_the_front_end_once_per_frame() {
        let mut world = crate::world::test_world();
        assert!(!world.take_autosave());
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "DoAutoSave", vec![]);
            invoke(&mut h, "DoAutoSave", vec![]);
        }
        assert!(world.take_autosave());
        assert!(!world.take_autosave());
    }

    #[test]
    fn create_pool_is_one_only_the_first_time() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(
            invoke(
                &mut h,
                "CreatePool",
                vec![Variable::String("p".into()), Variable::Int(1)]
            ),
            Variable::Int(1)
        );
        assert_eq!(
            invoke(
                &mut h,
                "CreatePool",
                vec![Variable::String("p".into()), Variable::Int(1)]
            ),
            Variable::Int(0)
        );
    }

    #[test]
    fn random_is_in_range_and_repeatable() {
        let mut a = StateStore::default();
        let mut b = StateStore::default();
        for _ in 0..100 {
            let x = a.random_below(6);
            assert!((0..6).contains(&x));
            assert_eq!(x, b.random_below(6));
        }
        assert_eq!(a.random_below(0), 0);
    }

    /// The harness's seed restarts the generator: the same seed repeats the numbers, another seed gives other ones, and
    /// the seeded values stay in range.
    #[test]
    fn a_seed_repeats_the_numbers_and_another_seed_changes_them() {
        let draw = |seed: u64| {
            let mut store = StateStore::default();
            store.seed(seed);
            (0..16)
                .map(|_| store.random_below(100))
                .collect::<Vec<i32>>()
        };
        assert_eq!(draw(7), draw(7));
        assert_ne!(draw(7), draw(8));
        assert!(draw(7).iter().all(|x| (0..100).contains(x)));
    }

    #[test]
    fn warning_goes_to_the_log() {
        let mut world = crate::world::test_world();
        {
            let mut h = DaHost::dao(&mut world);
            invoke(&mut h, "Warning", vec![Variable::String("careful".into())]);
        }
        assert_eq!(world.script_log(), ["WARNING: careful"]);
    }
}
