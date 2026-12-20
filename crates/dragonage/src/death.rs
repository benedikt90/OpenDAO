//! Dying, death and recovery: what happens when a creature's health runs out.
//!
//! The scripts drive the sequence, and the port sends its events. When health reaches 0 the port signals DYING
//! (1023) to the creature with event object 0 = the killer and 1 = the creature. `creature_core`'s DYING branch
//! (code 0x436) reads object 0 as the killer: when it is a follower, `sys_reward_h` pays kill XP to the party
//! (`IsFollower` is the gate, verified by a DAO_TRACE run; gaps/progression-and-quests.md G1).
//!
//! A party member does not die at 0 health. It is dying: down, not dead, and it takes no part in combat. The
//! party goes on until every member is down; then the death screen opens (`World::party_wiped`, the game over).
//! When combat ends (no living enemy in combat, `World::tick_death`) the dying members get up with
//! [`RECOVERY_HEALTH`] and AFTER_DEATH (1013) is signalled to each with integer 0 = 1. `player_core` handles
//! AFTER_DEATH (its branch at code 0x1072, in `0x15E4E`): when integer 0 is nonzero it runs
//! `sys_injury.DetermineInjury`, which picks an `injuries` row and the scripts apply it (verified by a DAO_TRACE
//! run: the hero gets "Bleeding" through Engine_ApplyEffectOnObject). A companion gets the same, when its event script
//! is `player_core` (addparty's SetEventScript; `party::World::join_party` sets it): a downed companion is injured the
//! same way (DAO_TRACE: Oghren's "incurred 1.000000 injuries", pass 168). A companion still on its blueprint's
//! `creature_core` selects no injury.
//!
//! Any other creature dies: it is marked dead and DEATH (4) is signalled, which `creature_core` handles (XP, the
//! body bag, the loot). Its AFTER_DEATH follows after [`DEATH_ANIMATION_SECONDS`] with integer 0 = 0.
//!
//! Unverified (the engine's own rules are not traced; see `gaps/progression-and-quests.md` G7): the death
//! animation length, the health a party member gets up with, and the order DYING and DEATH are handled in
//! (the port sends DYING first, and marks a non-party creature dead before its scripts run).

use crate::det::HashMap;
use nwscript::ObjectId;

use crate::actions::Body;
use crate::animation::{AnimEvent, DeathBlowAnimation};
use crate::events::{Event, EventType};
use crate::rules::tables::{HEALTH, MANA_STAMINA};
use crate::rules::Action;
use crate::script::funcs_group::group_peek;

/// Property 14, Regeneration_Health (`properties` row 14): health added per regeneration tick out of combat (every 3 s).
pub const REGENERATION_HEALTH: i32 = 14;
/// Property 28, Regeneration_Health_Combat (`properties` row 28): health added per regeneration tick in combat (every 2 s).
pub const REGENERATION_HEALTH_COMBAT: i32 = 28;
/// Property 29, Regeneration_Stamina (`properties` row 29): mana or stamina added per tick out of combat.
pub const REGENERATION_STAMINA: i32 = 29;
/// Property 30, Regeneration_Stamina_Combat (`properties` row 30): mana or stamina added per tick in combat.
pub const REGENERATION_STAMINA_COMBAT: i32 = 30;
/// Milliseconds between two regeneration ticks out of combat (0x71b0e0: 3000).
pub const REGENERATION_INTERVAL_MS: i64 = 3000;
/// Milliseconds between two regeneration ticks in combat (0x71b0e0: 2000).
pub const REGENERATION_INTERVAL_COMBAT_MS: i64 = 2000;
use crate::world::World;

/// The script's game modes (`GetGameMode`, `SetGameMode`), which are the values of `GameModeController.CurrentGameMode`
/// the HUD movies read: 0 the world is played, 1 a fight is on.
pub(crate) const GAME_MODE_EXPLORE: i32 = 0;
pub(crate) const GAME_MODE_COMBAT: i32 = 1;

/// Seconds from DEATH to AFTER_DEATH for a creature that dies (unverified: the death animation's length is not read).
pub const DEATH_ANIMATION_SECONDS: f32 = 2.0;

/// Seconds between the last enemy leaving combat and the dying getting up (GUESSED: the exe's rule is unread; the length of
/// the downed pose before the get-up).
pub const GET_UP_DELAY: f32 = 2.0;

/// The health a party member has when it gets up after combat (stand-in, unverified).
pub const RECOVERY_HEALTH: f32 = 1.0;

/// The `vfx_base` rows of the blood pools a death leaves, by `apr_base` `BloodPool` 1, 2 and 3: "blood pool small /
/// medium / Large for death" (1127, 1126, 1125; type D, `fxa_Bl_Pool_{S,M,L}_P`). The column's values as sizes are a
/// guess (humans and elves 1, the ogres and dragons 3), not read from the exe.
pub const BLOOD_POOL_VISUALS: [i32; 3] = [1127, 1126, 1125];

/// Seconds a blood pool lasts on the corpse: an hour stands in for the rest of the area (the pool's own `.dura` is not
/// used for a corpse). Unverified.
pub const BLOOD_POOL_SECONDS: f32 = 3600.0;

/// The visual row of a blood pool of `BloodPool` value `pool` (see [`BLOOD_POOL_VISUALS`]), or None for no pool.
pub fn blood_pool_visual(pool: i32) -> Option<i32> {
    usize::try_from(pool - 1)
        .ok()
        .and_then(|i| BLOOD_POOL_VISUALS.get(i).copied())
}

/// Seconds from the last perceived hostile of the party to the exit from combat (SetGameMode 0): the 2000 chain's
/// DelayEvent (`player_core` event 26 and module_core 0xB26 send it at 3.0 s, and re-send at 1.0 s while the party
/// still fights, which is not modelled here).
pub const GAME_MODE_EXIT_SECONDS: f32 = 3.0;

/// What a creature is doing in the world (see [`World::activity`]).
#[derive(Debug, Default, PartialEq)]
pub struct Activity {
    /// The commands it has queued, the running one included.
    pub commands: usize,
    /// The creatures it perceives, and the ones that perceive it.
    pub perceives: Vec<ObjectId>,
    pub perceived_by: Vec<ObjectId>,
    /// Whether it has a swing out (its rules action is an attack).
    pub swings: bool,
    /// The creatures whose queued attack or swing names it.
    pub attacked_by: Vec<ObjectId>,
}

/// The party members that are dying, each with the creature that brought it down, and when no party member has
/// perceived a live hostile since (the start of the exit from combat, see [`World::tick_game_mode`]).
#[derive(Default)]
pub struct DeathState {
    dying: HashMap<ObjectId, ObjectId>,
    /// Seconds left before the dying get up, once no enemy is in combat ([`GET_UP_DELAY`]); `None` while a fight goes on.
    get_up_in: Option<f32>,
    exit_since: Option<std::time::Duration>,
}

/// The AFTER_DEATH event for `target`, made by `creator`. Integer 0 is 1 when the scripts should pick an injury.
fn after_death(target: ObjectId, creator: ObjectId, injury: bool) -> Event {
    let mut event = Event::new(EventType::AFTER_DEATH, creator, target);
    event.set_object(0, target);
    event.set_object(1, creator);
    event.set_int(0, injury as i32);
    event
}

impl World {
    /// Whether `id` is a party member that is down but not dead: it went to zero health and has not been given
    /// health back since (a script that restores it above zero ends the dying: the entry is stale).
    pub fn is_dying(&self, id: ObjectId) -> bool {
        self.death.dying.contains_key(&id) && self.rules.current(id, HEALTH) <= 0.0
    }

    /// Mark `id` as dying (down, not dead), brought down by `killer`, as the damage path does (tests only).
    #[cfg(test)]
    pub(crate) fn set_dying_for_tests(&mut self, id: ObjectId, killer: ObjectId) {
        self.death.dying.insert(id, killer);
        self.rules.set_current(id, HEALTH, 0.0);
    }

    /// Whether `id` is down: dead or dying. A down creature takes no part in combat.
    pub fn is_down(&self, id: ObjectId) -> bool {
        self.is_dead(id) || self.is_dying(id)
    }

    /// What `id` is doing in the world now: its queued commands, the creatures it perceives and those that perceive it
    /// (as of the last perception update), whether it has a swing out, and the creatures whose queued attack or swing
    /// names it. A dead creature has none of these (`tests/dead_on_load_real.rs`).
    pub fn activity(&self, id: ObjectId) -> Activity {
        let mut attacked_by = Vec::new();
        let mut perceived_by = Vec::new();
        for other in self.area_instances() {
            if other == id {
                continue;
            }
            let queued = self
                .command_queue(other)
                .iter()
                .any(|c| matches!(c.borrow().body, Body::Attack { target } if target == id));
            let swinging = matches!(
                self.rules.creatures.get(&other).and_then(|c| c.action),
                Some(Action::Attack { target, .. }) if target == id
            );
            if queued || swinging {
                attacked_by.push(other);
            }
            if self.ai.perceives(other, id) {
                perceived_by.push(other);
            }
        }
        Activity {
            commands: self.command_queue(id).len(),
            perceives: self.ai.perceived_by(id),
            perceived_by,
            swings: self
                .rules
                .creatures
                .get(&id)
                .is_some_and(|c| c.action.is_some()),
            attacked_by,
        }
    }

    /// Whether `id` is immortal: its script override (SetImmortal, read by `IsImmortal`), else the blueprint's
    /// `Immortal` field. An immortal creature is not killed: its health stops at 1 ([`World::damage_creature`])
    /// and KillCreature refuses it ([`World::kill_creature`]).
    pub fn is_immortal(&self, id: ObjectId) -> bool {
        self.object(id)
            .and_then(|object| object.overrides.immortal)
            .unwrap_or_else(|| {
                crate::script::funcs_query::blueprint_int(self, id, "Immortal") != 0
                    || self.is_harrowing_witness(id)
            })
    }

    /// Irving and the Harrowing's sacrificial mages (`cir240cr_irving`, `cir240cr_sacrificial_mage` scripts): GUESSED
    /// (pass 733) immortal, since their blueprints say neither Immortal nor Plot and the port's fight ended with all
    /// four dead (0 of 720, pass 717), while the talk after the Harrowing is Irving's. The exe's protection is unread.
    fn is_harrowing_witness(&self, id: ObjectId) -> bool {
        crate::script::funcs_query::blueprint_text(self, id, "EventScript")
            .eq_ignore_ascii_case("cir240cr_sacrificial_mage")
    }

    /// Health of `target` has run out, brought down by `creator`: signal DYING, then either make a party member
    /// dying, or mark any other creature dead and signal DEATH. Returns true if it was up until now.
    pub fn kill_creature(&mut self, target: ObjectId, creator: ObjectId) -> bool {
        self.kill_with(target, creator, None)
    }

    /// The `EFFECT_TYPE_DEATH` apply handler (`rules_core` 0x9884, `effect_death_h.Effects_HandleApplyEffectDeath`): a plot
    /// or immortal target is not killed; a creature already down is not killed again; a ghost (ability 150004,
    /// `TRAIT_GHOST`) is killed with a flash (vfx 1100); any other creature is killed, its mana and stamina emptied, and a
    /// killer with the `DEATH_BLOW` ability (3021) gains a fifth of the victim's maximum health as mana or stamina with
    /// vfx 90184. GUESSED: the victim's max health and the "mana or stamina" pool are read from the stack order of
    /// the script's `GetCreatureProperty(victim, 7, 2)`/`UpdateCreatureProperty(creator, 8, ..., 3)`; the property
    /// writes of the JSR calls at 0x9F6A to 0xB31A (death flags and cleanup) are not walked.
    pub fn apply_death_effect(&mut self, target: ObjectId, creator: ObjectId) -> bool {
        const GHOST: i32 = 150_004;
        const DEATH_BLOW: i32 = 3021;
        const GHOST_FLASH: i32 = 1100;
        const DEATH_BLOW_FLASH: i32 = 90_184;
        if crate::script::funcs_query::is_plot_of(self, target) || self.is_immortal(target) {
            return false;
        }
        if self.is_down(target) {
            return false;
        }
        let has = |w: &World, who: ObjectId, ability: i32| {
            w.rules
                .creatures
                .get(&who)
                .is_some_and(|c| c.abilities.contains(&ability))
        };
        if has(self, target, GHOST) {
            self.push_visual_request(target, GHOST_FLASH, 0.0);
        }
        let victim_health = self.rules.value(target, HEALTH);
        if !self.kill_creature(target, creator) {
            return false;
        }
        if has(self, target, GHOST) {
            return true;
        }
        self.rules.set_current(target, MANA_STAMINA, 0.0);
        if self.contains(creator) && has(self, creator, DEATH_BLOW) {
            let now = self.rules.current(creator, MANA_STAMINA);
            self.rules
                .set_current(creator, MANA_STAMINA, now + 0.2 * victim_health);
            self.push_visual_request(creator, DEATH_BLOW_FLASH, 0.0);
        }
        true
    }

    /// `CommandDeathBlow`: `creator` kills `target` with a deathblow. As [`World::kill_creature`],
    /// but the animation event is [`AnimEvent::DeathBlow`].
    pub fn deathblow(&mut self, target: ObjectId, creator: ObjectId, variant: i32) -> bool {
        self.kill_with(target, creator, Some(variant))
    }

    /// The ordinary beast branch of the native synchronized death selector (0x745e10).
    fn beast_deathblow(&self, target: ObjectId, attacker: ObjectId) -> Option<DeathBlowAnimation> {
        let tables = self.rules.tables();
        if !tables
            .beast_deathblow_appearances
            .contains(&self.appearance_type(target))
        {
            return None;
        }
        let item = self
            .rules
            .items
            .get(&self.rules.weapon_item(attacker, 1)?)?;
        let piercing = match tables.base_item(item.base_item)?.piercing_type {
            1 => true,
            2 => false,
            _ => return None,
        };
        tables
            .beast_deathblows
            .get(&(self.rules.weapon_style_code(attacker), piercing))
            .copied()
    }

    fn kill_with(&mut self, target: ObjectId, creator: ObjectId, blow: Option<i32>) -> bool {
        if !self.ensure_creature(target) || self.is_down(target) || self.is_immortal(target) {
            return false;
        }
        self.rules.set_current(target, HEALTH, 0.0);
        // The health handler's zero branch (DAOrigins.exe 0x6bc4b0) calls 0x6b8d20, which empties the creature's own
        // perceived set (+0xc18): a down creature perceives nothing, and a party member's stale set would keep
        // IsPartyPerceivingHostiles true (the party's update skips a down member).
        self.ai.clear_perceived(target);
        let mut dying = Event::new(EventType::DYING, creator, target);
        dying.set_object(0, creator);
        dying.set_object(1, target);
        // Object 0 is the killer (see the module docs): `creature_core` pays kill XP when it is a follower.
        self.signal_event(dying, None);
        // A summon is no party member when it dies (it has no dying state to wait in): it dies as any creature
        self.leave_summon(target);
        if self.party().contains(&target) {
            self.death.dying.insert(target, creator);
            return true;
        }
        self.script.state.mark_dead(target, true);
        let now = self.now();
        self.creation.died_at.insert(target, now.as_millis() as i64);
        self.heroic_kill(creator, target);
        // The blood pool the death leaves under the body: the appearance row's `BloodPool` (0 for none)
        self.leave_blood_pool(target);
        let animation = blow
            .filter(|&variant| variant == 0)
            .and_then(|_| self.beast_deathblow(target, creator));
        if let Some(object) = self.object_mut(target) {
            object.looping_animation = animation.map(|anim| anim.looping);
            object.synchronized_death = animation.map(|anim| (anim, creator));
        }
        self.push_anim_event(if blow.is_some() {
            AnimEvent::DeathBlow {
                who: target,
                attacker: creator,
                animation,
            }
        } else {
            AnimEvent::Death { who: target }
        });
        self.signal_event(Event::new(EventType::DEATH, creator, target), None);
        self.delay_event(
            DEATH_ANIMATION_SECONDS,
            after_death(target, creator, false),
            None,
        );
        true
    }

    /// Queue the appearance's blood pool, also when a saved corpse is restored.
    pub(crate) fn leave_blood_pool(&mut self, target: ObjectId) {
        let pool = self
            .rules
            .tables()
            .blood_pools
            .get(&self.appearance_type(target))
            .copied()
            .unwrap_or(0);
        if let Some(vfx) = blood_pool_visual(pool).filter(|_| self.show_gore) {
            self.push_visual_request(target, vfx, BLOOD_POOL_SECONDS);
        }
    }

    /// Whether the whole party is down: the death screen's condition (the port's rule, see
    /// `gaps/gui-screens.md` G6; the engine's own condition is not traced). False for an empty party. A member that is
    /// only dying gets up once no enemy is in combat (`tick_death`), so with no enemy in combat a party of dying
    /// members is not wiped; while an enemy fights on, or a member is dead, it is.
    pub fn party_wiped(&self) -> bool {
        let party = self.party();
        if party.is_empty() || !party.iter().all(|&member| self.is_down(member)) {
            return false;
        }
        party.iter().any(|&member| self.is_dead(member)) || self.enemies_in_combat()
    }

    /// Resume the party after its death (`GameModeController.DeathResurrectPartyMessage`): each member that is
    /// down is up again, with its maximum health. A stand-in: the port has no save to load, and the engine's
    /// resurrection routine (`HandleEvent_Resurrection`) is not run. Returns how many were brought back.
    pub fn resurrect_party(&mut self) -> usize {
        let down: Vec<ObjectId> = self
            .party()
            .into_iter()
            .filter(|&member| self.is_down(member))
            .collect();
        for &member in &down {
            self.script.state.mark_dead(member, false);
            self.death.dying.remove(&member);
            let max = self.rules.value(member, HEALTH);
            self.rules.set_current(member, HEALTH, max.max(1.0));
        }
        down.len()
    }

    /// Get the dying party members up once no living enemy is in combat: each gets [`RECOVERY_HEALTH`] and
    /// AFTER_DEATH with the injury flag, in party order. Called from [`World::tick`].
    /// The game mode goes back to exploration (0) when the fight is over. The combat scripts set mode 1 when a
    /// fight starts (`rules_core`, `WR_SetGameMode`), and no shipped script clears it again, so a placeable's
    /// "Cannot do this in combat" check (`placeable_core`, GetGameMode() == 1) kept refusing after the fight. The
    /// clearing is the port's model of the engine's combat end (inferred from the saves; see gaps/world-flow.md).
    /// Regenerate health and mana/stamina, the way the exe's creature update does (verified against DAOrigins.exe, sha
    /// 7e719cac). The per-frame update of a creature (0x6be4b0) calls the property holder's tick 0x71b0e0 with the frame's
    /// milliseconds and the creature's combat selector (`combat state == 1`). The holder adds the milliseconds to an
    /// accumulator (+0x58); while the accumulator is above the interval, 3000 ms out of combat or 2000 ms in combat, it
    /// subtracts the interval and, when the creature's health is above 0, calls every depletable (health and
    /// mana/stamina, the properties whose row has a NonCombatEffect or CombatEffect) through its vtable slot 0x34
    /// (0x79cad0). That adds the VALUE of the property the row names, once per tick, not per second: property 14
    /// (Regeneration_Health) out of combat and 28 (Regeneration_Health_Combat) in combat for health, 29 and 30 for
    /// mana/stamina. The value is added to the current value and clamped to the maximum (slot 0x28 0x79c4a0, slot 0x2c
    /// 0x79c8d0). A property id of 0 or less in the stat's slot adds nothing. A creature that is down gains nothing but
    /// its accumulator still runs.
    pub(crate) fn tick_regeneration(&mut self, dt: f32) {
        let step_ms = (dt * 1000.0).round() as i64;
        let ids: Vec<ObjectId> = self.rules.creatures.keys().copied().collect();
        for id in ids {
            if !self.object(id).is_some_and(|object| object.active) {
                continue;
            }
            // The original skips the creature update for a dialogue participant (0x6be500).
            // During a staged scene its bound actors stay under cinematic control as well.
            if self
                .script
                .state
                .dialogue_participants
                .is_some_and(|actors| actors.contains(&id))
                || self.game.cutscene_held.contains(&id)
            {
                continue;
            }
            let (in_combat, mut acc) = self
                .rules
                .creatures
                .get(&id)
                .map_or((false, 0), |c| (c.combat_state == 1, c.regen_ms));
            acc += step_ms;
            let interval = if in_combat {
                REGENERATION_INTERVAL_COMBAT_MS
            } else {
                REGENERATION_INTERVAL_MS
            };
            while acc > interval {
                acc -= interval;
                if self.is_down(id) || self.rules.current(id, HEALTH) <= 0.0 {
                    continue;
                }
                self.regeneration_tick(id, in_combat);
            }
            if let Some(creature) = self.rules.creatures.get_mut(&id) {
                creature.regen_ms = acc;
            }
        }
    }

    /// One regeneration tick of a creature: each pool gains the value of its regeneration property.
    fn regeneration_tick(&mut self, id: ObjectId, in_combat: bool) {
        let pools = [
            (HEALTH, REGENERATION_HEALTH, REGENERATION_HEALTH_COMBAT),
            (
                MANA_STAMINA,
                REGENERATION_STAMINA,
                REGENERATION_STAMINA_COMBAT,
            ),
        ];
        for (pool, out_of_combat, combat) in pools {
            let amount = self
                .rules
                .value(id, if in_combat { combat } else { out_of_combat });
            if amount == 0.0 {
                continue;
            }
            let current = self.rules.current(id, pool);
            if pool == HEALTH {
                crate::rules::stats::set_hp_cause(if in_combat {
                    "regeneration tick (combat)"
                } else {
                    "regeneration tick"
                });
            }
            self.rules.set_current(id, pool, current + amount);
        }
    }

    /// The exit from combat (the 2000 chain's SetGameMode 0): the mode goes back to exploration once no party member
    /// has perceived a live hostile for [`GAME_MODE_EXIT_SECONDS`]. The test is the exe's IsPartyPerceivingHostiles
    /// (any member perceives a creature it is hostile to). The creatures' combat states are not the test: the mode
    /// change to combat sets every party member's state to 1 (0x6996), so "any creature in combat" never let the mode
    /// drop, and a companion's state was the only thing that kept it.
    pub(crate) fn tick_game_mode(&mut self) {
        // Dialogue and cutscenes temporarily own the mode; do not let their duration
        // consume the combat exit delay or start a new fight underneath them.
        if self.script.state.talking || self.game.cutscene.is_some() {
            self.death.exit_since = None;
            return;
        }
        let attacking = self.party_is_under_direct_attack();
        if self.script.state.game_mode == GAME_MODE_EXPLORE && attacking {
            self.change_game_mode(GAME_MODE_COMBAT);
        }
        if self.script.state.game_mode != GAME_MODE_COMBAT
            || attacking || self.party_perceives_a_hostile() {
            self.death.exit_since = None;
            return;
        }
        let now = self.clock.now();
        let since = *self.death.exit_since.get_or_insert(now);
        if now.saturating_sub(since).as_secs_f32() >= GAME_MODE_EXIT_SECONDS {
            self.death.exit_since = None;
            self.change_game_mode(GAME_MODE_EXPLORE);
        }
    }

    /// A live hostile's current attack or targeted ability names a party member. This also
    /// catches a foe that can hit the party but is not currently in its perception list.
    fn party_is_under_direct_attack(&self) -> bool {
        let party = self.party();
        self.combat_enemies().into_iter().any(|enemy| {
            self.current_command(enemy).is_some_and(|command| {
                let command = command.borrow();
                let target = match &command.body {
                    crate::actions::Body::Attack { target } => Some(*target),
                    crate::actions::Body::Ability(usage) => Some(usage.target),
                    _ => None,
                };
                target.is_some_and(|target| party.contains(&target))
            })
        })
    }

    /// Whether some party member perceives a creature it is hostile to (IsPartyPerceivingHostiles, funcs_ai.rs).
    fn party_perceives_a_hostile(&mut self) -> bool {
        let members = self.party_members();
        members.into_iter().any(|member| {
            // A perceived creature that is gone, dead or down is no reason to stay in combat (the open combat-exit bug,
            // passes 705, 732: the party stayed in combat after the last hostile died, until a kill or a load ended it).
            // Pass 734, GUESSED fix: the perceived list can keep a creature that has since died; `is_hostile_to` skips one that is down.
            self.ai.perceived_by(member).into_iter().any(|other| {
                self.contains(other)
                    && !self.script.state.is_dead(other)
                    && self.is_hostile_to(member, other)
            })
        })
    }

    /// Switch the game mode (`SetGameMode`, 0x65e4e0 -> the view 0x6414a0 -> the state change 0x641d30). When the mode
    /// differs the engine sends the module GAME_MODE_CHANGE (event 60, built at 0x641f19): integer 0 the new mode,
    /// integer 1 the old one. `module_core` answers it with `0x6996`: every party member's combat state is set to
    /// 1 for the combat mode and to 0 for the explore mode (`SetCombatState`, where it differs). That is how the
    /// companions enter combat when the first sight of an enemy switches the mode, and leave it at the 2000 chain's
    /// `SetGameMode(0)`.
    pub(crate) fn change_game_mode(&mut self, mode: i32) {
        let old = self.script.state.game_mode;
        self.script.state.game_mode = mode;
        // Mode entry at 0x694b9f reads the state's block/enable flags at +0x68/+0x69.
        match mode {
            GAME_MODE_EXPLORE => self.script.state.player_save_blocked = false,
            GAME_MODE_COMBAT | 2 | 4 | 5 | 8 | 9 | 10 => {
                self.script.state.player_save_blocked = true
            }
            _ => {}
        }
        if old == mode {
            return;
        }
        if let Some(module) = self.module() {
            let mut event = Event::new(EventType::GAME_MODE_CHANGE, module, module);
            event.set_int(0, mode);
            event.set_int(1, old);
            self.signal_event(event, None);
        }
    }

    /// Manual and quick saves read SavingEnabled (0x6d1c60). The conversation and cutscene
    /// players enter their own blocking modes independently of script-driven mode changes.
    pub fn player_saving_enabled(&self) -> bool {
        !self.script.state.player_save_blocked
            && !self.script.state.talking
            && self.game().cutscene.is_none()
    }

    /// Whether the game mode is combat (`GetGameMode` 1). The area exits and other placeables refuse their use then
    /// ("Cannot do this while in combat", `placeable_core` USE).
    pub fn in_combat_mode(&self) -> bool {
        self.script.state.game_mode == GAME_MODE_COMBAT
    }

    pub(crate) fn tick_death(&mut self, dt: f32) {
        if self.death.dying.is_empty() {
            return;
        }
        // A member that left the area, or that a script gave health back above zero, is no longer dying.
        let gone: Vec<ObjectId> = self
            .death
            .dying
            .keys()
            .copied()
            .filter(|&id| !self.contains(id) || self.rules.current(id, HEALTH) > 0.0)
            .collect();
        for id in gone {
            self.death.dying.remove(&id);
        }
        if self.enemies_in_combat() {
            self.death.get_up_in = None;
            return;
        }
        let left = self.death.get_up_in.get_or_insert(GET_UP_DELAY);
        *left -= dt;
        if *left > 0.0 {
            return;
        }
        self.death.get_up_in = None;
        let mut got_up = false;
        for member in self.party() {
            let Some(killer) = self.death.dying.remove(&member) else {
                continue;
            };
            got_up = true;
            crate::rules::stats::set_hp_cause("recovery (party member gets up)");
            self.rules.set_current(member, HEALTH, RECOVERY_HEALTH);
            self.signal_event(after_death(member, killer, true), None);
        }
        // DEATH_RES_PARTY (61) to the module when the fight is won with members down (pass 751): `module_core` (case 61,
        // 0xACE) reports it to the tracking call and delays an event 9999. GUESSED moment: the exe's sender (0x76e400) has
        // no direct caller; the creator and the target are the hero and the module here.
        if got_up {
            if let Some(module) = self.module() {
                let hero = self.hero().unwrap_or(ObjectId::INVALID);
                self.signal_event(Event::new(EventType::DEATH_RES_PARTY, hero, module), None);
            }
        }
    }

    /// Whether a living creature that is not in the party is in combat.
    fn enemies_in_combat(&self) -> bool {
        !self.combat_enemies().is_empty()
    }

    /// The living creatures outside the party that are in combat and hostile to a party member (the ones that keep a
    /// dying member down). A creature whose group is friendly to every member does not count: a companion or a
    /// bystander left in a combat state cannot keep the party down. Groups not yet known count as hostile.
    pub fn combat_enemies(&self) -> Vec<ObjectId> {
        let party = self.party();
        let mut out: Vec<ObjectId> = self
            .rules
            .creatures
            .iter()
            .filter(|(&id, creature)| {
                creature.combat_state != 0
                    && !party.contains(&id)
                    && self.contains(id)
                    && !self.is_down(id)
                    && self.hostile_to_party(id, &party)
            })
            .map(|(&id, _)| id)
            .collect();
        out.sort_by_key(|id| id.0);
        out
    }

    /// Whether `id` is hostile to some party member: `IsObjectHostile` (0x64b900) on the two creatures, whose groups
    /// (`+0x3c0`, the blueprint's until SetGroupId) are always known. A pair no script made hostile
    /// (SetGroupHostility) is friendly, so a creature left in a combat state that way cannot keep the party down. The
    /// answer does not depend on which groups the port has cached.
    fn hostile_to_party(&self, id: ObjectId, party: &[ObjectId]) -> bool {
        let group = group_peek(self, id);
        party
            .iter()
            .any(|&member| self.pair_hostile(id, member, group, group_peek(self, member)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::test_world;

    /// The position of the first dispatch of `event` to `id` in the test log.
    fn position(world: &World, id: ObjectId, event: EventType) -> Option<usize> {
        world
            .dispatched
            .iter()
            .position(|&(to, ty)| to == id && ty == event)
    }

    /// A world with two party members, `hero` and `ally`, and a creature `foe` outside the party.
    fn party_and_foe() -> (World, ObjectId, ObjectId, ObjectId) {
        let mut world = test_world();
        // The tests issue the combat state themselves.
        world.set_perception(false);
        let hero = world.create_fake_pc();
        let ally = world.create_fake_pc();
        let foe = world.create_fake_pc();
        world.set_party(vec![hero, ally]);
        world.ensure_creature(foe);
        // A foe is hostile to the party only through a group pair a script set (`IsObjectHostile`, 0x64b900).
        world.script.state.cache_group(foe, 1);
        world.set_group_hostility(1, 0, 1);
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 1;
        (world, hero, ally, foe)
    }

    #[test]
    fn player_saving_follows_combat_dialogue_cutscenes_and_inherited_gui_modes() {
        let mut world = crate::world::test_world();
        assert!(world.player_saving_enabled());
        world.change_game_mode(GAME_MODE_COMBAT);
        world.change_game_mode(3);
        assert!(!world.player_saving_enabled());
        world.change_game_mode(GAME_MODE_EXPLORE);
        world.change_game_mode(3);
        assert!(world.player_saving_enabled());
        world.set_talk_running(true);
        assert!(!world.player_saving_enabled());
        world.start_cutscene(
            "test",
            ObjectId::INVALID,
            crate::cutscene::Cutscene::default(),
        );
        world.set_talk_running(false);
        assert!(!world.player_saving_enabled());
        world.end_cutscene();
        assert!(world.player_saving_enabled());
    }

    /// A creature in combat is an enemy only through a hostile group pair (`IsObjectHostile`, 0x64b900: a pair no
    /// script set is friendly), and the answer does not depend on whether anything cached its group: the idle
    /// animation's hostility query must not turn an enemy friendly (pass 565).
    #[test]
    fn a_combat_enemy_needs_a_hostile_pair_whether_or_not_its_group_is_cached() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        // Same group as the party and no pair: a bystander left in combat is no enemy, cached or not.
        let bystander = world.create_fake_pc();
        world.ensure_creature(bystander);
        world
            .rules
            .creatures
            .get_mut(&bystander)
            .unwrap()
            .combat_state = 1;
        assert_eq!(world.script.state.cached_group(bystander), None);
        assert_eq!(world.combat_enemies(), vec![foe]);
        // Reading the hostility caches the group (a memo of the blueprint's) and changes no answer.
        assert_eq!(world.hostility(bystander, hero), Some(crate::ai::FRIENDLY));
        assert_eq!(world.script.state.cached_group(bystander), Some(0));
        assert_eq!(world.hostility(foe, hero), Some(crate::ai::HOSTILE));
        assert_eq!(world.combat_enemies(), vec![foe]);
        // A group with no pair is friendly, and a pair makes it an enemy.
        world.script.state.cache_group(bystander, 2);
        assert_eq!(world.combat_enemies(), vec![foe]);
        world.set_group_hostility(2, 0, 1);
        assert_eq!(world.combat_enemies(), vec![foe, bystander]);
    }

    /// The game mode is combat (1) while a party member fights and back to exploration (0) once the last
    /// combatant is down: the placeables' "Cannot do this in combat" check reads it.
    #[test]
    fn the_game_mode_returns_to_exploration_when_the_last_combatant_dies() {
        let (mut world, hero, ally, foe) = party_and_foe();
        world.ensure_creature(hero);
        world.ensure_creature(ally);
        world.script.state.game_mode = 1;
        world.tick_game_mode();
        assert_eq!(
            world.script.state.game_mode, 1,
            "the hero is still in combat"
        );
        world.script.state.mark_dead(foe, true);
        world.rules.creatures.get_mut(&hero).unwrap().combat_state = 0;
        world.rules.creatures.get_mut(&ally).unwrap().combat_state = 0;
        world.advance_time(3.0);
        world.tick_game_mode();
        assert_eq!(world.script.state.game_mode, 0, "the fight is over");
    }

    /// A creature that dies forgets what it perceived: the death branch of the health handler (DAOrigins.exe
    /// 0x6bc4b0) calls 0x6b8d20, which empties the perceived set at +0xc18. IsPartyPerceivingHostiles reads that set.
    #[test]
    fn a_killed_creature_forgets_what_it_perceived() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        let bandit = world.create_fake_pc();
        world.ensure_creature(bandit);
        world.ai.remember_perceived(bandit, hero);
        world.ai.remember_perceived(bandit, foe);
        assert!(world.kill_creature(bandit, foe));
        assert!(
            world.ai.perceived_by(bandit).is_empty(),
            "the dead creature perceives nothing"
        );
    }

    /// The game mode leaves combat once no party member perceives a live hostile for 3 s: the 2000 chain's
    /// DelayEvent (3.0 s, module_core 0xB26) sends SetGameMode(0) then. A party member's own combat state does not
    /// keep the mode: the mode change to combat sets every member's state to 1 (0x6996), so a test over the
    /// creatures' combat states never let the mode drop.
    #[test]
    fn the_game_mode_leaves_combat_three_seconds_after_no_party_member_perceives_a_hostile() {
        let (mut world, hero, ally, foe) = party_and_foe();
        world.ensure_creature(hero);
        world.ensure_creature(ally);
        world.set_combat_state(hero, 1);
        world.set_combat_state(ally, 1);
        world.script.state.game_mode = 1;
        world.script.state.mark_dead(foe, true);
        // The first frame without a perceived hostile starts the 3 s (the frame loop ticks the mode every frame).
        world.tick_game_mode();
        world.advance_time(2.0);
        world.tick_game_mode();
        assert_eq!(
            world.script.state.game_mode, 1,
            "the chain's 3 s have not passed"
        );
        world.advance_time(1.5);
        world.tick_game_mode();
        assert_eq!(
            world.script.state.game_mode, 0,
            "no hostile is perceived: out of combat"
        );
    }

    /// A live hostile that a party member perceives keeps the game mode in combat, however long the fight waits.
    #[test]
    fn a_hostile_a_party_member_perceives_keeps_the_game_mode_in_combat() {
        let (mut world, hero, ally, foe) = party_and_foe();
        world.ensure_creature(hero);
        world.ensure_creature(ally);
        world.script.state.cache_group(hero, 1);
        world.script.state.cache_group(ally, 1);
        world.script.state.cache_group(foe, 2);
        world.set_group_hostility(1, 2, 1);
        world.set_combat_state(hero, 1);
        world.set_combat_state(ally, 1);
        world.script.state.game_mode = 1;
        world.ai.remember_perceived(ally, foe);
        world.advance_time(10.0);
        world.tick_game_mode();
        assert_eq!(
            world.script.state.game_mode, 1,
            "the foe is alive and perceived"
        );
    }

    #[test]
    fn hostile_attacks_resume_combat_after_dialogue_and_end_normally() {
        use crate::actions::{new_command, Body, CommandType};
        use crate::abilities::AbilityUse;
        let (mut world, hero, _ally, foe) = party_and_foe();
        let attack = new_command(CommandType::UseAbility, Body::Ability(AbilityUse {
            ability: 11131, target: hero, location: None,
        }));
        assert!(world.add_command(foe, &attack, false, false, None));
        world.set_talk_running(true);
        world.tick_game_mode();
        assert_eq!(world.script.state.game_mode, GAME_MODE_EXPLORE);
        world.set_talk_running(false);
        world.tick_game_mode();
        assert_eq!(world.script.state.game_mode, GAME_MODE_COMBAT);
        world.advance_time(5.0);
        world.tick_game_mode();
        assert_eq!(world.script.state.game_mode, GAME_MODE_COMBAT, "an ongoing attack keeps combat");
        world.clear_commands(foe, true);
        world.tick_game_mode();
        world.advance_time(3.1);
        world.tick_game_mode();
        assert_eq!(world.script.state.game_mode, GAME_MODE_EXPLORE);
    }

    /// A change of the game mode tells the module (GAME_MODE_CHANGE, 0x641f19); the same mode tells nobody.
    #[test]
    fn a_game_mode_change_signals_the_module_once() {
        let mut world = crate::world::test_world();
        world.ensure_module();
        let before = world.pending_events();
        world.change_game_mode(1);
        assert_eq!(world.script.state.game_mode, 1);
        assert_eq!(world.pending_events(), before + 1);
        world.change_game_mode(1);
        assert_eq!(world.pending_events(), before + 1, "no change, no event");
        world.change_game_mode(0);
        assert_eq!(world.pending_events(), before + 2);
    }

    #[test]
    fn a_creature_dies_with_dying_then_death_then_after_death() {
        let (mut world, _, _, foe) = party_and_foe();
        let bandit = world.create_fake_pc();
        assert!(world.kill_creature(bandit, foe));
        world.tick(0.1);
        assert!(world.is_dead(bandit), "the creature is dead, not dying");
        assert!(!world.is_dying(bandit));
        world.tick(DEATH_ANIMATION_SECONDS + 0.1);
        let dying = position(&world, bandit, EventType::DYING).expect("DYING fires");
        let death = position(&world, bandit, EventType::DEATH).expect("DEATH fires");
        let after = position(&world, bandit, EventType::AFTER_DEATH).expect("AFTER_DEATH fires");
        assert!(dying < death && death < after, "{:?}", world.dispatched);
    }

    #[test]
    fn the_blood_pool_sizes_are_the_three_death_rows() {
        assert_eq!(blood_pool_visual(0), None);
        assert_eq!(blood_pool_visual(1), Some(1127));
        assert_eq!(blood_pool_visual(2), Some(1126));
        assert_eq!(blood_pool_visual(3), Some(1125));
        assert_eq!(blood_pool_visual(4), None);
        assert_eq!(blood_pool_visual(-1), None);
    }

    /// A creature that dies queues the blood pool of its appearance row on its corpse; a row with no pool queues none.
    #[test]
    fn a_dead_creature_leaves_the_blood_pool_of_its_appearance() {
        let (mut world, _hero, _ally, foe) = party_and_foe();
        let ogre = world.create_fake_pc();
        let wraith = world.create_fake_pc();
        world.rules.tables.blood_pools.insert(47, 3);
        world.creation.appearance.insert(ogre, 47);
        world.creation.appearance.insert(wraith, 5);
        assert!(world.kill_creature(ogre, foe));
        assert!(world.kill_creature(wraith, foe));
        let visuals = world.take_visual_requests();
        assert!(
            visuals
                .iter()
                .any(|v| v.target == ogre && v.vfx == 1125 && v.duration == BLOOD_POOL_SECONDS),
            "{visuals:?}"
        );
        assert!(!visuals.iter().any(|v| v.target == wraith), "{visuals:?}");
    }

    /// `ShowGore` off (pass 796): the death leaves no blood pool.
    #[test]
    fn no_blood_pool_when_gore_is_off() {
        let (mut world, _hero, _ally, foe) = party_and_foe();
        let ogre = world.create_fake_pc();
        world.rules.tables.blood_pools.insert(47, 3);
        world.creation.appearance.insert(ogre, 47);
        world.set_show_gore(false);
        assert!(world.kill_creature(ogre, foe));
        assert!(world
            .take_visual_requests()
            .iter()
            .all(|v| v.target != ogre));
    }

    /// KillCreature refuses an immortal creature (the engine logs "object is PLOT or IMMORTANT - NOT applying death
    /// effect"): no DYING, no DEATH, not dead.
    #[test]
    fn kill_refuses_an_immortal_creature() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        world.object_mut(foe).unwrap().overrides.immortal = Some(true);
        assert!(!world.kill_creature(foe, hero), "the kill is refused");
        assert!(!world.script.state.is_dead(foe));
        world.tick(0.1);
        assert_eq!(position(&world, foe, EventType::DYING), None);
        assert_eq!(position(&world, foe, EventType::DEATH), None);
    }

    #[test]
    fn a_party_member_at_zero_health_is_dying_not_dead() {
        let (mut world, hero, ally, foe) = party_and_foe();
        assert!(world.kill_creature(hero, foe));
        world.tick(0.1);
        assert!(world.is_dying(hero));
        assert!(world.is_down(hero));
        assert!(
            !world.is_dead(hero),
            "a party member does not die at 0 health"
        );
        assert!(position(&world, hero, EventType::DYING).is_some());
        assert!(position(&world, hero, EventType::DEATH).is_none());
        assert!(!world.party_wiped(), "the ally still stands");
        assert!(
            !world.kill_creature(hero, foe),
            "a dying member is not killed again"
        );
        assert_eq!(
            world
                .dispatched
                .iter()
                .filter(|e| e.1 == EventType::DYING)
                .count(),
            1,
            "DYING fires once"
        );
        assert!(world.kill_creature(ally, foe));
        assert!(
            world.party_wiped(),
            "every member is down: the game is over"
        );
    }

    #[test]
    fn a_dying_member_gets_up_after_combat_with_after_death_for_the_injury() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        assert!(world.kill_creature(hero, foe));
        world.tick(0.1);
        world.tick(1.0);
        assert!(world.is_dying(hero), "the enemy is still in combat");
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 0;
        world.tick(GET_UP_DELAY + 0.1);
        assert!(!world.is_dying(hero), "combat is over: the member gets up");
        assert!(position(&world, hero, EventType::AFTER_DEATH).is_some());
    }

    /// Pass 751: the fight is won with a member down: the module hears DEATH_RES_PARTY (61) once as the member gets up.
    #[test]
    fn a_won_fight_with_a_fallen_member_sends_death_res_party_to_the_module() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        let module = world.ensure_module();
        assert!(world.kill_creature(hero, foe));
        world.tick(0.1);
        assert!(!world
            .dispatched
            .contains(&(module, EventType::DEATH_RES_PARTY)));
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 0;
        world.tick(GET_UP_DELAY + 0.1);
        world.tick(0.1);
        let sent = world
            .dispatched
            .iter()
            .filter(|&&e| e == (module, EventType::DEATH_RES_PARTY))
            .count();
        assert_eq!(sent, 1, "{:?}", world.dispatched);
    }

    /// The live Proving case: the hero alone in the party goes to zero health (dying), a script restores its health
    /// while a bystander is still in combat, so the member never gets up through `tick_death`. A member above zero
    /// health is not dying, and the party is not wiped: the death screen must not open for it.
    #[test]
    fn a_member_restored_above_zero_health_is_not_dying_and_the_party_is_not_wiped() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        world.set_party(vec![hero]);
        assert!(world.kill_creature(hero, foe));
        assert!(world.party_wiped(), "down at zero health");
        world.rules.set_base(hero, HEALTH, 100.0);
        world.rules.set_current(hero, HEALTH, 100.0);
        world.tick(0.1);
        assert!(!world.is_dying(hero), "health above zero: not dying");
        assert!(!world.party_wiped(), "the hero is up: no death screen");
    }

    /// The live Proving case, second part: the hero's blow leaves him dying as the last enemy falls. A dying member
    /// gets up once no enemy is in combat (`tick_death`), so the party is not wiped: no death screen for it.
    #[test]
    fn a_party_only_dying_with_no_enemy_in_combat_is_not_wiped() {
        let (mut world, hero, _ally, foe) = party_and_foe();
        world.set_party(vec![hero]);
        assert!(world.kill_creature(hero, foe));
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 0;
        assert!(
            !world.party_wiped(),
            "dying, and the last enemy is down: it gets up"
        );
        world.tick(GET_UP_DELAY + 0.1);
        assert!(!world.is_dying(hero), "the member got up");
        assert!(!world.party_wiped());
    }

    #[test]
    fn the_death_screen_resume_brings_the_dying_back_at_full_health() {
        let (mut world, hero, ally, foe) = party_and_foe();
        assert!(world.kill_creature(hero, foe));
        assert!(world.kill_creature(ally, foe));
        assert!(world.party_wiped());
        assert_eq!(world.resurrect_party(), 2);
        assert!(!world.party_wiped());
        assert!(!world.is_dying(hero) && !world.is_dying(ally));
        assert!(!world.is_down(hero) && !world.is_down(ally));
    }

    /// The regeneration rule of the exe (0x71b0e0): every 3000 ms out of combat or 2000 ms in combat (the accumulator
    /// must be above the interval) a living creature gains the VALUE of its Regeneration_Health (14) or
    /// Regeneration_Health_Combat (28) once, not per second; the same for mana and stamina with 29 and 30. It stops at
    /// the maximum, and a creature that is down gains nothing.
    #[test]
    fn regeneration_adds_its_value_once_per_interval_and_stops_at_the_maximum() {
        let mut world = crate::world::test_world();
        world.set_perception(false);
        // The properties table gives the pool and the regeneration rows their kinds and ranges.
        use crate::rules::tables::{PropertyDef, PropertyKind};
        let def = |id: i32, kind, min, max| PropertyDef {
            id,
            label: String::new(),
            kind,
            min,
            max,
            engine_link: 0,
        };
        world
            .rules
            .tables
            .properties
            .insert(HEALTH, def(HEALTH, PropertyKind::Depletable, 1.0, 9999.0));
        for (id, min, max) in [
            (REGENERATION_HEALTH, 0.0, 50.0),
            (REGENERATION_HEALTH_COMBAT, 0.0, 20.0),
        ] {
            world
                .rules
                .tables
                .properties
                .insert(id, def(id, PropertyKind::Attribute, min, max));
        }
        let pc = world.create_fake_pc();
        world.ensure_creature(pc);
        world.rules.set_base(pc, HEALTH, 100.0);
        world.rules.set_current(pc, HEALTH, 50.0);
        world.rules.set_base(pc, REGENERATION_HEALTH, 10.0);
        let hp = |world: &World| world.rules.current(pc, HEALTH);
        let witness = world.create_fake_pc();
        world.ensure_creature(witness);
        world.rules.set_base(witness, HEALTH, 100.0);
        world.rules.set_current(witness, HEALTH, 50.0);
        world.rules.set_base(witness, REGENERATION_HEALTH, 10.0);
        world.set_talk_participants([pc, pc]);
        world.tick_regeneration(6.1);
        assert_eq!(hp(&world), 50.0, "the participant's clock is held");
        assert_eq!(
            world.rules.current(witness, HEALTH),
            70.0,
            "the bystander regenerates"
        );
        world.set_talk_running(false);
        // Out of combat: nothing until the accumulator is above 3000 ms, then the value once (not 10 per second).
        for _ in 0..30 {
            world.tick_regeneration(0.1);
        }
        assert!(
            (hp(&world) - 50.0).abs() < 1e-4,
            "3000 ms is not above 3000"
        );
        world.tick_regeneration(0.1);
        assert!((hp(&world) - 60.0).abs() < 1e-4, "3100 ms: one tick of 10");
        // A long step runs the ticks it covers: 9.9 s from 0.1 s over the interval leaves 3 ticks
        world.tick_regeneration(9.9);
        assert!((hp(&world) - 90.0).abs() < 1e-4, "three more ticks");
        // In combat the interval is 2000 ms and the value is the combat property (28), 0 here
        world.rules.creatures.get_mut(&pc).unwrap().combat_state = 1;
        world.tick_regeneration(2.5);
        assert!((hp(&world) - 90.0).abs() < 1e-4, "no combat regeneration");
        world.rules.set_base(pc, REGENERATION_HEALTH_COMBAT, 4.0);
        world.tick_regeneration(4.0);
        assert!(
            (hp(&world) - 98.0).abs() < 1e-4,
            "1.5 s held + 4 s in combat: two ticks of 4"
        );
        world.rules.creatures.get_mut(&pc).unwrap().combat_state = 0;
        world.tick_regeneration(10.0);
        assert!((hp(&world) - 100.0).abs() < 1e-4, "stops at the maximum");
        // A creature that is down gains nothing
        world.rules.set_current(pc, HEALTH, 0.0);
        world.tick_regeneration(10.0);
        assert!(hp(&world).abs() < 1e-4, "no regeneration at 0 health");
        // Mana and stamina regenerate the same way, from their own rows, and a negative value drains
        world.rules.tables.properties.insert(
            MANA_STAMINA,
            def(MANA_STAMINA, PropertyKind::Depletable, 0.0, 9999.0),
        );
        world.rules.tables.properties.insert(
            REGENERATION_STAMINA,
            def(REGENERATION_STAMINA, PropertyKind::Attribute, -20.0, 50.0),
        );
        world.rules.set_current(pc, HEALTH, 50.0);
        world.rules.set_base(pc, MANA_STAMINA, 120.0);
        world.rules.set_current(pc, MANA_STAMINA, 40.0);
        world.rules.set_base(pc, REGENERATION_STAMINA, 3.0);
        world.tick_regeneration(6.0);
        assert!(
            (world.rules.current(pc, MANA_STAMINA) - 46.0).abs() < 1e-4,
            "3 per tick, two ticks in 6 s"
        );
        world.rules.set_base(pc, REGENERATION_STAMINA, -2.0);
        world.tick_regeneration(3.5);
        assert!(
            (world.rules.current(pc, MANA_STAMINA) - 44.0).abs() < 1e-4,
            "a negative value drains"
        );
    }

    #[test]
    fn a_dead_creature_is_not_a_party_member_and_does_not_recover() {
        let (mut world, _, _, foe) = party_and_foe();
        let bandit = world.create_fake_pc();
        assert!(world.kill_creature(bandit, foe));
        world.tick(DEATH_ANIMATION_SECONDS + 0.1);
        world.tick(1.0);
        assert!(world.is_dead(bandit));
        assert!(!world.is_dying(bandit));
    }

    /// A bandit's death and an ally's dying and recovery, through the install's scripts: the events fire in
    /// order and no VM error is raised. Needs DAO_PATH. Prints the event log (run with --nocapture, and
    /// DAO_TRACE=1 for every routine call).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_scripts_run_a_death_and_a_recovery_without_errors() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let spawn = |world: &mut World, resref: &str, x: f32| {
            world
                .spawn(
                    object_type::CREATURE,
                    resref,
                    "",
                    Placement {
                        area: None,
                        position: [x, 0.0, 0.0],
                        orientation: [0.0, 0.0, 0.0, 1.0],
                    },
                )
                .expect("spawn")
        };
        let ally = spawn(&mut world, "gen00fl_alistair", 0.0);
        let bandit = spawn(&mut world, "bandit_human_heavy", 2.0);
        world.set_party(vec![ally]);

        // The bandit's death: DYING, DEATH, then AFTER_DEATH after the death animation.
        assert!(world.kill_creature(bandit, ally));
        for _ in 0..30 {
            world.tick(0.1);
        }
        let bandit_events: Vec<EventType> = world
            .dispatched
            .iter()
            .filter(|e| e.0 == bandit)
            .map(|e| e.1)
            .collect();
        eprintln!("bandit: {bandit_events:?}");
        let order = |ty| position(&world, bandit, ty);
        assert!(order(EventType::DYING) < order(EventType::DEATH));
        assert!(order(EventType::DEATH) < order(EventType::AFTER_DEATH));
        assert!(world.is_dead(bandit));

        // The ally's dying: DYING only, then up with AFTER_DEATH once no enemy is in combat.
        let second = spawn(&mut world, "bandit_human_heavy", 3.0);
        world.ensure_creature(second);
        // The bandit keeps the ally down only as an enemy: its group and the ally's are a hostile pair
        // (SetGroupHostility, which the module scripts run), else `IsObjectHostile` (0x64b900) reads them friendly.
        let (bandit_group, ally_group) = (group_peek(&world, second), group_peek(&world, ally));
        world.set_group_hostility(bandit_group, ally_group, 1);
        world.rules.creatures.get_mut(&second).unwrap().combat_state = 1;
        assert!(world.kill_creature(ally, second));
        assert!(world.is_dying(ally));
        assert!(!world.is_dead(ally));
        for _ in 0..10 {
            world.tick(0.1);
        }
        assert!(
            world.is_dying(ally),
            "the second bandit's combat state keeps it down"
        );
        // The script that ends the second bandit's combat sets the state and signals COMBAT_END (creature_core 0x9A7F).
        world.rules.creatures.get_mut(&second).unwrap().combat_state = 0;
        world.signal_event(Event::new(EventType::COMBAT_END, second, second), None);
        world.tick(GET_UP_DELAY + 0.1);
        assert!(!world.is_dying(ally));
        // (regeneration runs in the same tick, so a little more than the recovery health)
        assert!(
            world.rules.current(ally, HEALTH) >= RECOVERY_HEALTH,
            "the member gets up with the recovery health"
        );
        assert!(position(&world, ally, EventType::AFTER_DEATH).is_some());

        // The hero (`default_player`, script `player_core`): DYING, up after combat with AFTER_DEATH, and the
        // scripts pick its injury (DAO_TRACE shows sys_injury.DetermineInjury and AddInjury).
        let hero = spawn(&mut world, "default_player", 4.0);
        world.set_party(vec![hero, ally]);
        let third = spawn(&mut world, "bandit_human_heavy", 5.0);
        world.ensure_creature(third);
        world.rules.creatures.get_mut(&third).unwrap().combat_state = 1;
        assert!(world.kill_creature(hero, third));
        world.tick(0.1);
        assert!(world.is_dying(hero) && !world.is_dead(hero));
        world.rules.creatures.get_mut(&third).unwrap().combat_state = 0;
        world.tick(GET_UP_DELAY + 0.1);
        assert!(!world.is_dying(hero));
        assert!(position(&world, hero, EventType::AFTER_DEATH).is_some());
        eprintln!(
            "hero events: {:?}",
            world
                .dispatched
                .iter()
                .filter(|e| e.0 == hero)
                .map(|e| e.1)
                .collect::<Vec<_>>()
        );

        let errors = world.stats().errors.clone();
        eprintln!(
            "vm errors {}: {:?}; unimplemented: {:?}",
            errors.len(),
            errors.iter().take(5).collect::<Vec<_>>(),
            world.stats().unimplemented
        );
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// The injury is the scripts' own draw, no engine rule of the port: `player_core`'s DetermineInjury (0x15EE8,
    /// compiled from `sys_injury`) takes `Random(GetM2DARows(160)) + 1` as the `injuries` row (15 rows, ids 0 to
    /// 14; ids 14 and 15 are not injuries and the script steps on), so the row follows the first value of the
    /// script generator (`StateStore::random_below`, seeded by `DAO_SCRIPT_SEED`). For several seeds the hero
    /// downed and got up carries exactly the injury 500000 + (first draw + 1). The exe's own `Random` handler (routine 25)
    /// is not read here: the port's generator is a deterministic stand-in with the same range. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_downed_hero_carries_the_injury_the_scripts_random_picks() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::script::funcs_state::StateStore;
        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut rows_seen = std::collections::BTreeSet::new();
        for seed in 1..=6_u64 {
            let mut draw = StateStore::default();
            draw.seed(seed);
            let expected = 500_000 + draw.random_below(15) + 1;
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.set_perception(false);
            crate::script::funcs_state::seed_script_random(&mut world, seed);
            let mut spawn = |resref: &str, x: f32| {
                world
                    .spawn(
                        object_type::CREATURE,
                        resref,
                        "",
                        Placement {
                            area: None,
                            position: [x, 0.0, 0.0],
                            orientation: [0.0, 0.0, 0.0, 1.0],
                        },
                    )
                    .expect("spawn")
            };
            let hero = spawn("default_player", 0.0);
            let foe = spawn("bandit_human_heavy", 2.0);
            world.set_party(vec![hero]);
            world.ensure_creature(foe);
            world.rules.creatures.get_mut(&foe).unwrap().combat_state = 1;
            assert!(world.kill_creature(hero, foe));
            world.tick(0.1);
            world.rules.creatures.get_mut(&foe).unwrap().combat_state = 0;
            world.tick(GET_UP_DELAY + 0.1);
            let injuries: Vec<i32> = world
                .effect_summary(hero)
                .into_iter()
                .map(|(_, ability)| ability)
                .filter(|a| (500_001..500_014).contains(a))
                .collect();
            eprintln!("seed {seed}: first draw gives {expected}, hero carries {injuries:?}");
            assert_eq!(injuries, vec![expected], "seed {seed}");
            rows_seen.insert(expected);
        }
        assert!(rows_seen.len() >= 3, "the seeds reach different rows");
    }

    /// A downed companion carries the same draw: the engine has no rule of its own for it. `join_party` gives the
    /// companion `player_core` as its event script (the hire script `addparty` sets, `party::HIRED_SCRIPT`), and that
    /// script runs `sys_injury.DetermineInjury` for the get-up's AFTER_DEATH; a companion that kept `creature_core`
    /// selects none. For several seeds the companion carries exactly 500000 + (first draw + 1). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_downed_companion_carries_the_injury_the_scripts_random_picks() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::script::funcs_state::StateStore;
        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        for seed in 1..=4_u64 {
            let mut draw = StateStore::default();
            draw.seed(seed);
            let expected = 500_000 + draw.random_below(15) + 1;
            let mut world = World::new(rm.clone());
            world.set_resource_names(&names);
            world.set_perception(false);
            crate::script::funcs_state::seed_script_random(&mut world, seed);
            let mut spawn = |resref: &str, x: f32| {
                world
                    .spawn(
                        object_type::CREATURE,
                        resref,
                        "",
                        Placement {
                            area: None,
                            position: [x, 0.0, 0.0],
                            orientation: [0.0, 0.0, 0.0, 1.0],
                        },
                    )
                    .expect("spawn")
            };
            let hero = spawn("default_player", 0.0);
            let ally = spawn("gen00fl_alistair", 1.0);
            let foe = spawn("bandit_human_heavy", 2.0);
            world.set_party(vec![hero]);
            world.join_party(ally);
            world.ensure_creature(foe);
            world.rules.creatures.get_mut(&foe).unwrap().combat_state = 1;
            assert!(world.kill_creature(ally, foe));
            world.tick(0.1);
            world.rules.creatures.get_mut(&foe).unwrap().combat_state = 0;
            world.tick(GET_UP_DELAY + 0.1);
            let injuries: Vec<i32> = world
                .effect_summary(ally)
                .into_iter()
                .map(|(_, ability)| ability)
                .filter(|a| (500_001..500_014).contains(a))
                .collect();
            assert_eq!(injuries, vec![expected], "seed {seed}");
        }
    }

    /// A hurlock killed by the hero pays kill XP through `creature_core`'s DYING branch: the event's object 0 is
    /// the killer, a follower, and `sys_reward_h` splits the award over the party (the hero and an ally). Needs
    /// DAO_PATH. Prints the XP of each member (the hero's share is the one that must grow).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_party_kill_pays_xp_to_the_hero() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::rules::tables::EXPERIENCE;
        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let spawn = |world: &mut World, resref: &str, x: f32| {
            world
                .spawn(
                    object_type::CREATURE,
                    resref,
                    "",
                    Placement {
                        area: None,
                        position: [x, 0.0, 0.0],
                        orientation: [0.0, 0.0, 0.0, 1.0],
                    },
                )
                .expect("spawn")
        };
        let hero = spawn(&mut world, "default_player", 0.0);
        let ally = spawn(&mut world, "gen00fl_alistair", 0.5);
        let foe = spawn(&mut world, "hurlock_lsword", 2.0);
        world.set_party(vec![hero, ally]);
        world.ensure_creature(foe);
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 1;
        let xp_before = world.rules.base(hero, EXPERIENCE);
        let ally_before = world.rules.base(ally, EXPERIENCE);

        assert!(world.kill_creature(foe, hero));
        world.tick(0.1);

        let hero_xp = world.rules.base(hero, EXPERIENCE);
        let ally_xp = world.rules.base(ally, EXPERIENCE);
        eprintln!("xp: hero {xp_before} -> {hero_xp}, ally {ally_before} -> {ally_xp}");
        assert!(hero_xp > xp_before, "the hero's share of the kill is paid");
        assert!(ally_xp > ally_before, "the ally's share is paid");

        // The amount, decoded from `creature_core` 0x00C5BE (`sys_reward_h.RewardGetXPValue`): the `FPointVal` of
        // the victim's rank row in M2DA 175 (`autoscale`) times the `FPointVal` of its level row in M2DA 164
        // (`exptable`) times 0.2875, truncated (FloatToInt). The killer gets it whole, a living member 0.95 of it
        // (`RewardXPParty`, 0x00C3C7), also truncated. The hurlock is level 1 here (a blueprint spawned without an
        // area), exptable row 1 = 285.9, rank row 2 = 1.0: 82, and 77 for Alistair.
        let rank = world.creature_rank(foe);
        let level = world.rules.current(foe, crate::rules::tables::LEVEL) as i32;
        let autoscale = world.twoda("autoscale").expect("autoscale");
        let exptable = world.twoda("exptable").expect("exptable");
        let point_val = |table: &aurora::gda::Table, id: i32| {
            table
                .find_row("ID", &id.to_string())
                .unwrap_or_else(|| panic!("row {id}"))
                .float("FPointVal")
        };
        let base = (point_val(&autoscale, rank) * point_val(&exptable, level) * 0.2875_f32) as i32;
        assert_eq!(
            (rank, level, base),
            (2, 1, 82),
            "rank, level and base amount of the hurlock"
        );
        assert_eq!(hero_xp - xp_before, base as f32, "the killer's whole share");
        assert_eq!(
            ally_xp - ally_before,
            (base as f32 * 0.95_f32).trunc(),
            "a living member's 0.95 share"
        );
        let errors = world.stats().errors.clone();
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// A companion that auto-levels (Alistair, `SetAutoLevelUp` 2) and whose kill XP makes its level due is levelled
    /// by event 56 of `sys_chargen`: its Level rises and its attribute points are spent, not left pending. Needs
    /// DAO_PATH. Prints the companion's level, XP and attribute pool.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_companion_due_for_a_level_is_autoleveled_at_a_kill() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::rules::tables::{EXPERIENCE, LEVEL};
        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let spawn = |world: &mut World, resref: &str, x: f32| {
            world
                .spawn(
                    object_type::CREATURE,
                    resref,
                    "",
                    Placement {
                        area: None,
                        position: [x, 0.0, 0.0],
                        orientation: [0.0, 0.0, 0.0, 1.0],
                    },
                )
                .expect("spawn")
        };
        let hero = spawn(&mut world, "default_player", 0.0);
        let ally = spawn(&mut world, "gen00fl_alistair", 0.5);
        let foe = spawn(&mut world, "hurlock_lsword", 2.0);
        world.set_party(vec![hero, ally]);
        world.ensure_creature(foe);
        world.rules.creatures.get_mut(&foe).unwrap().combat_state = 1;
        // Alistair at level 5 with 15000 XP: one kill share (about 40 XP) makes level 6 due (threshold 15001)
        world.rules.set_base(ally, LEVEL, 5.0);
        world.rules.set_base(ally, EXPERIENCE, 15000.0);
        world.game.set_int(ally, "AutoLevelUp", 2);
        // At the level cap (25, the last exptable row) a kill leaves the companion where it is
        let capped = spawn(&mut world, "gen00fl_leliana", 0.8);
        world.set_party(vec![hero, ally, capped]);
        world.rules.set_base(capped, LEVEL, 25.0);
        world.rules.set_base(capped, EXPERIENCE, 200000.0);
        world.game.set_int(capped, "AutoLevelUp", 2);

        assert!(world.kill_creature(foe, hero));
        world.tick(0.1);
        assert_eq!(
            world.rules.base(capped, LEVEL),
            25.0,
            "no level above the cap"
        );
        assert_eq!(world.game.int(capped, "CanLevelUp"), 0);

        let level = world.rules.base(ally, LEVEL);
        let pool = world.rules.base(ally, crate::chargen::POOL_ATTRIBUTES);
        eprintln!(
            "ally level {level}, xp {}, attribute pool {pool}, can level up {}",
            world.rules.base(ally, EXPERIENCE),
            world.game.int(ally, "CanLevelUp")
        );
        assert_eq!(level, 6.0, "the companion's level rises by event 56");
        assert_eq!(
            pool, 0.0,
            "event 56 spends the attribute points it was granted"
        );
        assert_eq!(world.game.int(ally, "CanLevelUp"), 0);
        let errors = world.stats().errors.clone();
        assert!(errors.is_empty(), "{errors:?}");
    }

    /// `sys_treasure` rolls its tables per kill (its `Random` calls go through the world's generator): over forty kills of
    /// the same bandit the bags hold the money in more than one amount and at least one item beyond the carried gear.
    /// Needs DAO_PATH. Prints the tally.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn forty_bandits_roll_different_loot() {
        use std::collections::BTreeMap;
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let at = |x: f32| Placement {
            area: None,
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let ally = world
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", at(0.0))
            .expect("spawn ally");
        world.set_party(vec![ally]);
        let mut tally: BTreeMap<String, usize> = BTreeMap::new();
        let mut copper = std::collections::BTreeSet::new();
        for n in 0..40 {
            let bandit = world
                .spawn(
                    object_type::CREATURE,
                    "bandit_human_heavy",
                    "",
                    at(2.0 + n as f32),
                )
                .expect("spawn bandit");
            assert!(world.kill_creature(bandit, ally));
            for _ in 0..30 {
                world.tick(0.1);
            }
            let Some(bag) = world.body_bag_of(bandit) else {
                continue;
            };
            let items: Vec<_> = world
                .inventory_of(bag)
                .map(|inv| inv.all().collect())
                .unwrap_or_default();
            for item in items {
                let resref = world
                    .object(item)
                    .map(|o| o.resref.clone())
                    .unwrap_or_default();
                if resref == "gen_im_copper" {
                    copper.insert(world.item_stack_of(item).unwrap_or(0));
                }
                *tally.entry(resref).or_default() += 1;
            }
        }
        eprintln!("forty bandits: {tally:?}; copper stacks {copper:?}");
        assert!(copper.len() > 1, "the money varies: {copper:?}");
    }

    /// Pass 782 (audit-round2 2.1): 200 kills of each of a few creature types, tallied against `autoscale`'s treasure columns
    /// (m2da 175, the Normal difficulty's sheet; the row is the creature's `Rank`): `TS_ItemNum` is the mean number of
    /// treasure items a kill adds beyond the carried gear, `TS_Money` the money tier. The script runs unchanged, so this checks
    /// the natives under it. Needs DAO_PATH. Prints the tally.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn two_hundred_kills_drop_what_the_treasure_table_says() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let at = |x: f32| Placement {
            area: None,
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let ally = world
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", at(0.0))
            .expect("spawn ally");
        world.set_party(vec![ally]);
        let table = world.twoda("autoscale").expect("autoscale");
        eprintln!("difficulty {}", world.difficulty());
        let mut means: Vec<(i32, f32, i64)> = Vec::new();
        for resref in [
            "bandit_human_heavy",
            "genlock_1",
            "hurlock_lsword",
            "hurlock_alpha_greataxe",
            "genlock_alpha_dual_axes",
        ] {
            let (mut kills, mut with_loot, mut items_total, mut money_total) = (0, 0, 0usize, 0i64);
            let mut rank = -2;
            let mut foe0 = ally;
            let mut by_item = std::collections::BTreeMap::new();
            for n in 0..200 {
                let foe = world
                    .spawn(object_type::CREATURE, resref, "", at(2.0 + n as f32))
                    .expect("spawn foe");
                rank = crate::script::funcs_query::blueprint_int(&world, foe, "Rank");
                foe0 = foe;
                let own: Vec<_> = world
                    .inventory_of(foe)
                    .map(|inv| inv.all().collect())
                    .unwrap_or_default();
                assert!(world.kill_creature(foe, ally));
                for _ in 0..30 {
                    world.tick(0.1);
                }
                kills += 1;
                let Some(bag) = world.body_bag_of(foe) else {
                    continue;
                };
                let all: Vec<_> = world
                    .inventory_of(bag)
                    .map(|inv| inv.all().collect())
                    .unwrap_or_default();
                let mut found = 0;
                for item in all {
                    if own.contains(&item) {
                        continue;
                    }
                    let name = world
                        .object(item)
                        .map(|o| o.resref.clone())
                        .unwrap_or_default();
                    if name == "gen_im_copper" {
                        money_total += i64::from(world.item_stack_of(item).unwrap_or(0));
                    } else {
                        // a drop of a stackable item merges into the stack already in the bag
                        found += world.item_stack_of(item).unwrap_or(1).max(1) as usize;
                        *by_item.entry(name).or_insert(0usize) += 1;
                    }
                }
                items_total += found;
                with_loot += usize::from(found > 0);
            }
            let row = table.row_for_numeric_id(rank).and_then(|i| table.row(i));
            let (item_num, high, money, equip) = row.map_or((0.0, 0.0, 0, 0.0), |r| {
                (
                    r.float("TS_ItemNum"),
                    r.float("TS_HighChance"),
                    r.int("TS_Money"),
                    r.float("TS_EquipmentChance"),
                )
            });
            let mean = items_total as f32 / kills as f32;
            // The sheets the script rolls from: TS_Category's prefix + "CRE" + the row's low / high tier. A draw is a
            // uniformly random row; a `gen_im_copper` row is money, not an item.
            let category =
                crate::script::funcs_query::blueprint_int(&world, foe0, "TreasureCategory");
            let prefix = world
                .twoda("ts_category")
                .and_then(|t| {
                    t.row_for_numeric_id(category)
                        .and_then(|i| t.row(i).map(|r| r.string("Prefix").to_string()))
                })
                .unwrap_or_default();
            let row = table.row_for_numeric_id(rank).and_then(|i| table.row(i));
            let (low, high_tier) = row.map_or_else(Default::default, |r| {
                (
                    r.string("TS_LowTable").to_string(),
                    r.string("TS_HighTable").to_string(),
                )
            });
            let mut item_share = |tier: &str| {
                let sheet = world.twoda(&format!("{prefix}cre{tier}"));
                sheet.map_or(0.0, |t| {
                    let n = t.row_count();
                    let items = (0..n)
                        .filter(|&i| {
                            t.row(i).is_some_and(|r| {
                                !r.string("Resource")
                                    .eq_ignore_ascii_case("gen_im_copper.uti")
                            })
                        })
                        .count();
                    items as f32 / n.max(1) as f32
                })
            };
            let share = (1.0 - high) * item_share(&low) + high * item_share(&high_tier);
            let expected = item_num * share;
            eprintln!(
                "{resref}: rank {rank}, category {category} {prefix}/{low}/{high_tier}, table ItemNum {item_num} HighChance {high} \
                 Money {money} Equip {equip}; {with_loot}/{kills} kills with loot items, mean items {mean:.2} \
                 (table says {expected:.2}), mean copper {:.1}",
                money_total as f32 / kills as f32
            );
            eprintln!("{resref} items: {by_item:?}");
            // The script's own count loop (0x32f7) takes the draw off the budget (`budget -= roll`, then `budget -= 1`)
            // and stops at zero, so a ItemNum of 1.5 averages about 1.1 draws and 0.5 gives 0.5: the mean sits below
            // the table's naive product, never above it, and never under a third of it (pass 782 read: 0.78, 0.64,
            // 0.52 of it at ranks 2, 2, 3 over 200 kills each).
            if expected > 0.05 {
                assert!(
                    (0.35..=1.1).contains(&(mean / expected)),
                    "{resref}: {mean} items per kill against the table's {expected}"
                );
            } else {
                assert!(mean < 0.1, "{resref}: loot from a row that drops none");
            }
            means.push((rank, mean, money_total));
            if resref == "hurlock_alpha_greataxe" {
                // every row of the tier's sheet turns up: `Random(rows)` + `GetM2DARowIdFromRowIndex` reach them all
                for want in [
                    "gen_im_gem_ame",
                    "gen_im_gem_sap",
                    "gen_im_gem_top",
                    "gen_im_qck_health_201",
                    "gen_im_cft_reg_demonicichor",
                    "gen_im_qck_poison_201",
                    "gen_im_qck_poison_203",
                    "gen_im_qck_poison_302",
                    "gen_im_qck_coating_301",
                ] {
                    assert!(
                        by_item.contains_key(want),
                        "{want} never dropped in 200 kills: {by_item:?}"
                    );
                }
            }
        }
        // Higher ranks drop more, and more money: critter < normal-tier < lieutenant-tier
        let (critter, normal, boss) = (means[1], means[0], means[3]);
        assert_eq!(critter.1, 0.0, "a rank-0 creature drops nothing");
        assert!(normal.1 < boss.1 && normal.2 < boss.2, "{means:?}");
    }

    /// Pass 732 (checklist item 22): a blueprint archer that lists no slot-2 item (56 of the 70 longbow wearers, 60 of the 63
    /// shortbow ones, 49 of the 57 crossbow ones) spawns with arrows or bolts, as the equip handler (0x797d10) makes them,
    /// and a staff gets its single generated projectile, omitted from saves. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_spawned_archer_has_arrows_and_a_staff_mage_has_a_generated_projectile() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let at = Placement {
            area: None,
            position: [0.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        for archer in [
            "bandit_human_archer",
            "arl100cr_militia_1",
            "bec100cr_city_guard",
        ] {
            let id = world
                .spawn(object_type::CREATURE, archer, "", at)
                .expect("spawn");
            let (_, stack) = world
                .ammunition_of(id)
                .unwrap_or_else(|| panic!("{archer}: no ammunition"));
            assert!(stack > 1, "{archer}: a stack of arrows or bolts");
        }
        let mage = world
            .spawn(object_type::CREATURE, "bhm100cr_mentor1", "", at)
            .expect("spawn");
        let (item, count) = world.ammunition_of(mage).expect("staff projectile");
        assert_eq!(count, 1);
        assert!(world.is_default_ammunition(item));
        assert_eq!(world.rules.items[&item].base_item, 101);
    }

    /// Pass 732 (checklist item 12): the Ostagar darkspawn's blood vial. `pre200cr_darkspawn` makes `pre200im_darkspawn_blood`
    /// on the dying darkspawn (a quest flag of `pre100pt_darkspn_blood` asks for it), and `creature_core` then spawns the body
    /// bag: the vial must be in the bag's loot. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_killed_darkspawn_leaves_the_blood_vial_in_its_body_bag() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let at = |x: f32| Placement {
            area: None,
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let ally = world
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", at(0.0))
            .expect("spawn ally");
        world.set_party(vec![ally]);
        world.set_hero_for_tests(ally);
        // Duncan's quest accepted: bit 0 of the plot (the derived flag 256 answers bit 0 set and bit 2 clear)
        let guid = "695AB800D2444561A073AB5D03E2CADE";
        world.plot_flags_mut().set(guid, 0, true);
        let bits = |w: &World| {
            (0..6)
                .filter(|b| w.plot_flags().get(guid, *b))
                .collect::<Vec<_>>()
        };
        // Three darkspawn die and the hero loots each vial. In an area `preev_item_acquired` then sets bit 3 for each (this
        // test has no module, so no area script runs) and the plot's script sets bit 1 (PC_HAS_DARKSPAWN_BLOOD) once the
        // hero holds three: the quest wants three vials, so the scenarios' one vial never set it.
        for n in 0..3 {
            let darkspawn = world
                .spawn(
                    object_type::CREATURE,
                    "pre200cr_genlock_1",
                    "",
                    at(2.0 + n as f32),
                )
                .expect("spawn the genlock");
            assert!(world.kill_creature(darkspawn, ally));
            for _ in 0..30 {
                world.tick(0.1);
            }
            let bag = world.body_bag_of(darkspawn).expect("a body bag");
            let vial = world
                .inventory_of(bag)
                .map(|inv| inv.all().collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .find(|&i| {
                    world
                        .object(i)
                        .is_some_and(|o| o.resref == "pre200im_darkspawn_blood")
                })
                .expect("the vial is in the body bag");
            world.take_into_backpack(vial, ally);
            eprintln!("vial {} taken: bits {:?}", n + 1, bits(&world));
        }
    }

    /// A bandit killed by the party leaves a body bag that holds its droppable items and the loot `sys_treasure` gave
    /// it on DYING; the gear its blueprint marks `Droppable` 0 stays on the body (0x6a91e0). Needs DAO_PATH. Prints
    /// what the bag holds.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_killed_bandit_leaves_its_loot_in_a_body_bag() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use aurora::dao::index_dao_with_names;

        use crate::spawn::Placement;
        use crate::world::object_type;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.set_perception(false);
        let at = |x: f32| Placement {
            area: None,
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let ally = world
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", at(0.0))
            .expect("spawn ally");
        let bandit = world
            .spawn(object_type::CREATURE, "bandit_human_heavy", "", at(2.0))
            .expect("spawn bandit");
        world.set_party(vec![ally]);
        let carried = world
            .inventory_of(bandit)
            .map_or(0, |inv| inv.all().count());
        let kept: Vec<_> = world
            .inventory_of(bandit)
            .map(|inv| inv.all().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter(|&item| world.game.int_or(item, "ItemDroppable", 1) == 0)
            .collect();
        assert!(world.kill_creature(bandit, ally));
        for _ in 0..30 {
            world.tick(0.1);
        }
        let bag = world
            .body_bag_of(bandit)
            .expect("the bandit leaves a body bag");
        let in_bag: Vec<_> = world
            .inventory_of(bag)
            .map(|inv| inv.all().collect::<Vec<_>>())
            .unwrap_or_default();
        let items: Vec<String> = in_bag
            .iter()
            .filter_map(|&item| world.object(item).map(|o| o.resref.clone()))
            .collect();
        eprintln!("bandit carried {carried} items at spawn; the bag holds {items:?}");
        eprintln!(
            "runs {:?}; unimplemented {:?}; errors {:?}",
            world.stats().scripts,
            world.stats().unimplemented,
            world.stats().errors
        );
        assert!(!items.is_empty(), "the loot is in the bag");
        assert!(
            in_bag
                .iter()
                .all(|&item| world.game.int_or(item, "ItemDroppable", 1) != 0),
            "only droppable items go into the bag"
        );
        let body = world.inventory_of(bandit).expect("the body's inventory");
        assert!(
            kept.iter().all(|&item| body.contains(item)),
            "the undroppable gear stays on the body"
        );
        // Killed by a creature that is not in the party: `creature_core` runs no treasure (its killer is no follower).
        let other = world
            .spawn(object_type::CREATURE, "bandit_human_heavy", "", at(4.0))
            .expect("spawn the second bandit");
        assert!(world.kill_creature(other, bandit));
        for _ in 0..30 {
            world.tick(0.1);
        }
        assert!(
            world
                .object(other)
                .and_then(|o| o.vars.get("TS_TREASURE_GENERATED"))
                .is_none_or(|v| *v == nwscript::Variable::Int(0)),
            "no treasure for a creature the party did not kill"
        );
        let errors = world.stats().errors.clone();
        assert!(errors.is_empty(), "{errors:?}");
    }
}
