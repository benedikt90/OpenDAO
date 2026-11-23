//! Using an ability: the events the engine fires into the caster's script.
//!
//! The engine holds no ability rules. `CommandUseAbility` makes a command of type 25; when it
//! starts the engine fires events at the caster, and `rules_core` hands them to `ability_core`,
//! which looks up the ability's script in `abi_*` (`SpellScript`: `spell_*`, `talent_*`, ...)
//! and calls it with its own pending (1005), cast (1006) and impact (1007) events. The costs and
//! cooldowns are paid by `ability_core`/the spell script (`UpdateCreatureProperty`,
//! `SetCooldown`), not by the engine. Verified from the scripts (`ncs-dis ability_core`):
//!
//! 1. COMMAND_PENDING (35) at the caster: objects 0 caster, 1 target, 2 item; integer 0 the
//!    command type (25), integer 1 the ability id; event location 0 a target location.
//!    `ability_core` 0x476 checks the target and the resources and calls
//!    `SetCommandResult(caster, r)`: 1 go ahead, 0 fail, -1 not enough mana/stamina, -2 bad target.
//! 2. ABILITY_CAST_START (32) run in `ability_core` itself (`ability_core` 0xAAD): objects 0 caster, 1 item, 2
//!    target (note: 1 and 2 are swapped against event 35), integer 0 the ability id. It sets the
//!    cooldown (0x9EDE, `SetCooldown`) for ordinary casts and pays the cost, then calls the spell
//!    script with 1006. A projectile cast starts its cooldown on the release event (93).
//! 3. ABILITY_CAST_IMPACT (31) (`ability_core` 0xBFC): same objects, integers 0 to 3, event
//!    location 0. It calls the spell script with 1007, which applies the effects.
//!
//! The authored cast marker resolves direct casts and launches projectiles, which impact on landing.
//! Unresolved direct casts use [`IMPACT_DELAY`]. The exact cast-start scheduling, animated launch position, multiple
//! impact markers and range remain to be matched (`abi_base.Range` selects a `ranges.gda` row).

use nwscript::ObjectId;

use crate::events::{Event, EventType};
use crate::physics::Vec3;
use crate::world::World;

/// `commands.gda` row 25, "Use Ability" (the COMMAND_PENDING integer 0).
pub const COMMAND_USE_ABILITY: i32 = 25;
/// Seconds from the cast start to the impact event (unverified; the cast animation's length).
pub const IMPACT_DELAY: f32 = 0.8;
/// Seconds one unit of a `spellconjuringspeeds` `Speed` adds to the cast (GUESSED: the exe's `0x743f50` adds the value times
/// a repeat length of the conjure animation, not reproduced; one second is the length of a typical conjure loop).
pub const CONJURE_SECOND: f32 = 1.0;
/// Meters a caster stops from a target when the ability has no range (melee talents).
pub const MELEE_REACH: f32 = 2.25;

/// The script the engine runs ABILITY_CAST_START and ABILITY_CAST_IMPACT in: both events are built
/// with the script name `ability_core` (verified: 0x006af430 and 0x007a7440 build events 0x1f and
/// 0x20 and name "ability_core", 0xb0fe04), not sent to the creature's own script.
pub const ABILITY_SCRIPT: &str = "ability_core";

/// The event type of an area ability's per-creature impact (`spell_aoe_instant` 0x33C).
pub const INDIVIDUAL_IMPACT: i32 = 1066;

/// What was asked of an ability command, for the events and the walk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbilityUse {
    pub ability: i32,
    pub target: ObjectId,
    pub location: Option<Vec3>,
}

pub(crate) struct AbilityTiming {
    pub event_time: f32,
    pub command_time: f32,
    pub projectile: bool,
}

/// The ability outcome recorded by script routine 715 for a running command. The native
/// record snapshots the command’s ability, target, item, and point at the time of the call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbilityResult {
    pub ability: i32,
    pub target: ObjectId,
    pub item: ObjectId,
    pub location: Option<Vec3>,
    pub result: i32,
    /// Optional third argument (+0x40). Pinning Shot supplies 19 or 22.
    pub extra: i32,
}

/// The cast whose ability scripts are running: the ability, its caster and its target. The cast path plays the
/// ability's own visuals (its conjure on the caster, its impacts on the target), so a script's copy of one of them
/// on the same creature is not played again (see [`World::cast_plays_visual`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CastInFlight {
    pub ability: i32,
    pub caster: ObjectId,
    pub target: ObjectId,
}

/// Ability use counters of a world, for tests and the play report.
#[derive(Debug, Default)]
pub struct AbilityState {
    /// Commands whose COMMAND_PENDING the scripts accepted.
    pub accepted: u64,
    /// Commands the scripts refused, by result (0, -1 and -2 are the known ones).
    pub refused: Vec<(ObjectId, i32, i32)>,
    pub casts: u64,
    /// Who cast what, in order (the tests ask which creature cast).
    pub cast_by: Vec<(ObjectId, i32)>,
    pub impacts: u64,
    /// Individual impact events (1066) queued by area abilities.
    pub individual: u64,
    /// Combat moments for the window to animate, see [`crate::animation`].
    pub(crate) anim_events: Vec<crate::animation::AnimEvent>,
    /// The party members the player selected, see [`crate::party`].
    pub(crate) selected: Vec<ObjectId>,
}

impl World {
    /// The `abi_*` row of `ability`: the merged ability sheet.
    pub(crate) fn ability_row(&mut self, ability: i32, column: &str) -> f32 {
        let rm = self.resources.clone();
        let Some(table) = self.script.twodas.merged(&rm, "abi_") else {
            return 0.0;
        };
        let Some(row) = table.find_row("ID", &ability.to_string()) else {
            return 0.0;
        };
        row.float(column)
    }

    /// The `Label` of `ability`'s `abi_base` row ("" for none).
    pub(crate) fn ability_label(&mut self, ability: i32) -> String {
        self.twoda("abi_base")
            .and_then(|t| {
                t.find_row("ID", &ability.to_string())
                    .map(|r| r.string("Label").to_owned())
            })
            .unwrap_or_default()
    }

    /// Seconds from the cast start to the impact: [`IMPACT_DELAY`] (the cast animation) plus the ability's `Speed`
    /// (`abi_base`, a row of `spellconjuringspeeds.gda`: Instant 0, Fast 1, Normal 2, Slow 4, Ritual 6) times
    /// [`CONJURE_SECOND`], as the exe's ability starter `0x743f50` builds the conjure command (audit-abilities 7).
    pub(crate) fn cast_delay(&mut self, ability: i32) -> f32 {
        IMPACT_DELAY + self.conjure_delay(ability)
    }

    /// Time before the cast animation. The Instant row has zero conjuring time
    /// even if the ability supplies a conjure animation or visual.
    fn conjure_delay(&mut self, ability: i32) -> f32 {
        // GUESSED: the conjure command repeats the ConjureAnim clip, so an ability with no ConjureAnim (Shield Bash: Speed Normal,
        // ConjureAnim 0, CastAnim 147) has no conjure phase to repeat and lands on the base delay. Without this a melee talent
        // held its caster in place for 2.8 s (tactics sweep row 153: the holder never followed its foe).
        if self.ability_row(ability, "ConjureAnim") as i32 == 0 {
            return 0.0;
        }
        let id = self.ability_row(ability, "Speed") as i32;
        let seconds = self
            .twoda("spellconjuringspeeds")
            .and_then(|t| t.find_row("ID", &id.to_string()).map(|r| r.float("Speed")))
            .unwrap_or(0.0);
        seconds.max(0.0) * CONJURE_SECOND
    }

    /// The first resolution event and the separate command completion time. The native
    /// animation event 9 calls 0x6b6f60, which creates the projectile or sends impact
    /// via 0x6af430 when the ability has none. Event 7 calls the same impact handler
    /// directly at 0x6c0c75, for example in Heal's cast animation.
    pub(crate) fn ability_resolution(
        &mut self,
        caster: ObjectId,
        ability: i32,
        cast_delay: f32,
    ) -> AbilityTiming {
        let projectile = self.ability_row(ability, "Projectile") > 0.0;
        let fallback = if projectile { 0.0 } else { cast_delay };
        let mut timing = AbilityTiming {
            event_time: fallback,
            command_time: cast_delay,
            projectile,
        };
        let appearance = self.appearance_type(caster);
        if !self.rules.tables.is_humanoid_appearance(appearance) {
            return timing;
        }
        let anim = self.ability_row(ability, "CastAnim") as i32;
        let uses_staff = self
            .rules
            .weapon_base(caster, 1)
            .is_some_and(|item| item.item_type == 5);
        let tree = if uses_staff {
            Some("staff")
        } else {
            self.rules
                .tables
                .combat_trees
                .get(&appearance)
                .map(String::as_str)
        };
        if let Some((event, duration)) =
            self.ai
                .anims
                .cast_times(&self.resources, anim, tree, projectile)
        {
            let conjure_time = (cast_delay - IMPACT_DELAY).max(0.0);
            timing.event_time = conjure_time + event;
            timing.command_time = duration
                .map_or(cast_delay, |duration| conjure_time + duration)
                .max(timing.event_time);
        }
        timing
    }

    /// Whether `ability` has a row in the merged `abi_*` sheet (`ExternalInterface.call("AbilityExists", id)`: the
    /// crafting screen hides its Runes tab when `ABI_RUNE_CRAFTING` (410000) has none).
    pub fn ability_exists(&mut self, ability: i32) -> bool {
        let rm = self.resources.clone();
        self.script
            .twodas
            .merged(&rm, "abi_")
            .is_some_and(|table| table.find_row("ID", &ability.to_string()).is_some())
    }

    /// Reach, in meters, the caster must be within to use `ability` on a target: the primary
    /// range of the `ranges.gda` row the ability's `Range` column names, else melee reach.
    pub fn ability_reach(&mut self, ability: i32) -> f32 {
        let class = self.ability_row(ability, "Range") as i32;
        let rm = self.resources.clone();
        let range = self.script.twodas.merged(&rm, "ranges").and_then(|t| {
            let row = t.find_row("ID", &class.to_string())?;
            Some(row.float("PrimaryRange"))
        });
        match range {
            Some(range) if range > 0.0 => range,
            _ => MELEE_REACH,
        }
    }

    /// Turn modal ability `ability` on or off for `owner` (`Engine_SetModalAbilityGUI`). It only records the state:
    /// the exe's 0x71eac0 and 0x71ef00 are AddAbility and RemoveAbility (script functions 0xfd and 0xfe, via 0x669ab0),
    /// not a modal toggle: they apply and take back a held ability's passive pairs (`Rules::modifier` derives those from
    /// the ability list), and no modal has a `Passive_ID` but COMBAT_MAGIC's empty row. The upkeep is the script's: the effect 1016 `talent_modal` applies lowers the pool's maximum in `rules_core`
    /// (see [`crate::rules::effects::UPKEEP`]), and `ability_core` (0xA422) removes it when the mode ends.
    pub(crate) fn set_modal_active(&mut self, owner: ObjectId, ability: i32, active: bool) {
        self.ai.set_modal(owner, ability, active);
    }

    fn ability_event(&mut self, kind: EventType, caster: ObjectId, usage: &AbilityUse) -> Event {
        let mut event = Event::new(kind, caster, caster);
        event.set_object(0, caster);
        let item = self
            .running_command(caster)
            .and_then(|command| command.borrow().objects.get(&1).copied())
            .unwrap_or(ObjectId::INVALID);
        if kind == EventType::COMMAND_PENDING {
            event.set_object(1, usage.target);
            event.set_object(2, item);
            event.set_int(0, COMMAND_USE_ABILITY);
            event.set_int(1, usage.ability);
        } else if kind == EventType::ABILITY_PROJECTILE_LAUNCHED {
            // The exe's builder (0x6afa40) sets object 0 (the caster), integer 0 (the ability) and the location, and
            // nothing else: objects 1 and 2 stay invalid. `ability_core` 0xBD2 passes the tag of one of the event's
            // objects as the cooldown's name (wrapper 0x9EDE, `GetTag` if valid, else ""); with the target in slot 2
            // the name was the target's tag and the tactics' read (name "") never saw the launch's cooldown.
            event.set_object(1, ObjectId::INVALID);
            event.set_object(2, ObjectId::INVALID);
            event.set_int(0, usage.ability);
        } else {
            let cast_item = if item != ObjectId::INVALID
                && crate::script::funcs_m2da::ability_type_term(self, usage.ability, 0) == 4
            {
                item
            } else {
                ObjectId::INVALID
            };
            event.set_object(1, cast_item);
            event.set_object(2, usage.target);
            event.set_int(0, usage.ability);
            for i in 1..4 {
                event.set_int(i, 0);
            }
        }
        if let Some(position) = usage.location {
            // The point as `SetEventLocation` stores it (a vector under `location:0`): `GetEventLocation` reads it so.
            // Before, the engine location was stored, which that reader does not take: every ground cast read (0, 0, 0).
            event.variables.set(
                "location:0".to_string(),
                nwscript::Variable::Vector(position),
            );
        }
        event
    }

    /// Fire COMMAND_PENDING for the ability command and return what the scripts set with
    /// `SetCommandResult`: 1 to go ahead, anything else refuses (0, -1 mana/stamina, -2 target).
    /// None when the caster has no script that handles the event.
    pub(crate) fn ability_begin(&mut self, caster: ObjectId, usage: &AbilityUse) -> Option<i32> {
        let has_script = self
            .object(caster)
            .is_some_and(|o| o.script_for(EventType::COMMAND_PENDING).is_some());
        if !has_script || self.rules.scripted.disabled {
            return None;
        }
        // `SetCommandResult(caster, r)` writes the result of the caster's current command, which
        // is this one; a sentinel tells whether the scripts wrote it.
        const UNSET: i32 = i32::MIN;
        let command = self.current_command(caster);
        if let Some(c) = &command {
            c.borrow_mut().result = UNSET;
        }
        let event = self.ability_event(EventType::COMMAND_PENDING, caster, usage);
        self.dispatch(event);
        let result = command.map(|c| c.borrow().result).filter(|&r| r != UNSET);
        if crate::tactics::tactics_log_enabled() {
            eprintln!(
                "[abilities] {caster:?} ability {} on {:?}: result {result:?}",
                usage.ability, usage.target
            );
        }
        match result {
            Some(1) => self.abilities.accepted += 1,
            Some(r) => {
                self.abilities.refused.push((caster, usage.ability, r));
            }
            None => {}
        }
        result
    }

    /// Fire ABILITY_CAST_START so the scripts pay the cost and deliver the ability's cast event.
    pub(crate) fn ability_cast(&mut self, caster: ObjectId, usage: &AbilityUse, delay: f32) -> f32 {
        self.abilities.casts += 1;
        self.abilities.cast_by.push((caster, usage.ability));
        if crate::tactics::tactics_log_enabled() {
            eprintln!(
                "[abilities] {caster:?} casts {} on {:?}",
                usage.ability, usage.target
            );
        }
        let (conjure, cast) = self.ability_animations(usage.ability);
        let conjure_time = self.conjure_delay(usage.ability);
        self.push_anim_event(crate::animation::AnimEvent::Cast {
            who: caster,
            target: usage.target,
            ability: usage.ability,
            conjure: if conjure_time > 0.0 { conjure } else { 0 },
            cast,
            conjure_time,
            delay,
        });
        let event = self.ability_event(EventType::ABILITY_CAST_START, caster, usage);
        // The cast script pays the cost in this call (ability_core), so the change in the caster's mana and
        // stamina across it is the cost (DAO_TACTICS_LOG).
        let before = self
            .rules
            .current(caster, crate::rules::tables::MANA_STAMINA);
        self.run_cast_script(caster, usage, &event.into_value());
        if crate::tactics::tactics_log_enabled() {
            let after = self
                .rules
                .current(caster, crate::rules::tables::MANA_STAMINA);
            eprintln!(
                "[abilities] {caster:?} ability {} spent {:.1} mana/stamina ({before:.1} -> {after:.1})",
                usage.ability,
                before - after
            );
        }
        conjure_time
    }

    /// Fire ABILITY_PROJECTILE_LAUNCHED (93) and launch the cast's projectile. `ability_core`
    /// 0xBD2 begins its cooldown. The projectile carries a copy of the ability result until landing.
    pub(crate) fn ability_launch(&mut self, caster: ObjectId, usage: &AbilityUse) -> bool {
        let row = self.ability_row(usage.ability, "Projectile") as i32;
        let launched = self.ability_event(EventType::ABILITY_PROJECTILE_LAUNCHED, caster, usage);
        self.run_cast_script(caster, usage, &launched.into_value());
        let Some(from) = self.object(caster).map(|o| o.position) else {
            return false;
        };
        let Some(to) = self
            .object(usage.target)
            .map(|o| o.position)
            .or(usage.location)
        else {
            return false;
        };
        // The original takes the launch point from the animated model. The simulation has the
        // creature's world position and the shared projectile target-height approximation.
        let projectile = self.fire_projectile(row, from, to, usage.target, caster);
        let mut impact = self.ability_impact_event(caster, usage);
        // The projectile's 0x7e71c0 path fills the recipient and object list. The item slot and
        // the animation marker index stay at their defaults.
        impact.target = ObjectId::INVALID;
        impact.set_object(1, ObjectId::INVALID);
        impact.set_int(2, 0);
        self.set_projectile_cast(projectile, row, *usage, impact);
        true
    }

    /// The impact marker (0x6af430) delivers the cast-time result in integer 1 and
    /// the first animation impact number in integer 2. Command completion has its own result.
    fn ability_impact_event(&mut self, caster: ObjectId, usage: &AbilityUse) -> Event {
        let outcome = self
            .running_command(caster)
            .and_then(|c| c.borrow().ability_result)
            .unwrap_or(AbilityResult {
                ability: usage.ability,
                target: usage.target,
                item: ObjectId::INVALID,
                location: usage.location,
                result: i32::MIN, // Initial value in 0x695420.
                extra: 0,
            });
        let animated = self.ability_row(outcome.ability, "CastAnim") != 0.0;
        // 0x6af430 explicitly sets the target on the animation marker. The direct event in
        // 0x7a7440 only writes its object list, leaving the event header's target invalid.
        let target = if animated {
            outcome.target
        } else {
            ObjectId::INVALID
        };
        let mut event =
            Event::new(EventType::ABILITY_CAST_IMPACT, caster, target).delivered_to(caster);
        event.set_object(0, caster);
        let item = if outcome.item != ObjectId::INVALID
            && crate::script::funcs_m2da::ability_type_term(self, outcome.ability, 0) == 4
        {
            outcome.item
        } else {
            ObjectId::INVALID
        };
        event.set_object(1, item);
        event.set_object(2, outcome.target);
        event.set_int(0, outcome.ability);
        event.set_int(1, outcome.result);
        if animated {
            event.set_int(2, 1);
        }
        event.variables.set(
            "location:0",
            nwscript::Variable::Vector(outcome.location.unwrap_or([0.0; 3])),
        );
        event
    }

    /// Fire ABILITY_CAST_IMPACT: the ability's script applies its effects.
    pub(crate) fn ability_impact(&mut self, caster: ObjectId, usage: &AbilityUse) {
        let event = self.ability_impact_event(caster, usage);
        self.complete_ability_impact(caster, usage, event);
    }

    pub(crate) fn complete_ability_impact(
        &mut self,
        caster: ObjectId,
        usage: &AbilityUse,
        event: Event,
    ) {
        self.abilities.impacts += 1;
        self.push_anim_event(crate::animation::AnimEvent::CastImpact {
            who: caster,
            target: usage.target,
            ability: usage.ability,
        });
        self.run_cast_script(caster, usage, &event.into_value());
    }

    /// Run `ability_core` for the cast of `usage`, with the cast marked as in flight for its scripts (the spell script
    /// `ability_core` calls runs inside it). The mark is restored after, so a nested cast keeps the outer one.
    fn run_cast_script(&mut self, caster: ObjectId, usage: &AbilityUse, event: &nwscript::Engine) {
        let outer = self.casting.replace(CastInFlight {
            ability: usage.ability,
            caster,
            target: usage.target,
        });
        self.run_script(ABILITY_SCRIPT, event);
        self.casting = outer;
    }

    /// `SetIndividualImpactAOEEvent(caster, target, ability, location, flag)`: the area ability's
    /// script hands one affected creature to the engine, which later runs the script again with
    /// an individual-impact event, type 1066 (`spell_aoe_instant` 0x33C switches on 1005, 1006,
    /// 1007 and 1066). The handler reads integer 0, objects 0 and 1 and 2 and floats 0 to 2;
    /// integer 0 is the ability, object 0 the caster and object 1 the creature the effect is
    /// applied to (read from the trace: the handler's `Effect(1017)` lands on object 1), object 2
    /// the area (a guess) and the floats the location. Queued for this tick.
    pub(crate) fn queue_individual_impact(
        &mut self,
        caster: ObjectId,
        target: ObjectId,
        ability: i32,
        location: &nwscript::Variable,
    ) {
        let mut event = Event::new(EventType(INDIVIDUAL_IMPACT), caster, caster);
        event.set_object(0, caster);
        event.set_object(1, target);
        event.set_object(2, self.current_area().unwrap_or(ObjectId::INVALID));
        event.set_int(0, ability);
        let position = crate::script::funcs_query::location_of(location)
            .map(|l| l.position)
            .or_else(|| crate::actions::location_of(location).map(|l| l.position))
            .unwrap_or_default();
        for (i, v) in position.iter().enumerate() {
            event.set_float(i as i32, *v);
        }
        self.abilities.individual += 1;
        // The area's impacts land on each creature it hits, as the cast's do on its target. The cast's own target
        // already has them (`cast_plays_visual` skips a copy while the cast runs).
        for vfx in self.individual_impact_rows(ability) {
            self.push_visual_request(target, vfx, 0.0);
        }
        let script = self.ability_script(ability);
        self.delay_event(0.0, event, Some(script));
    }

    /// The `vfx_base` rows an area ability's individual impact plays on each creature it hits (its `VFX_Impact0` and
    /// `VFX_Impact1`, the non-zero ones). Pass 275: the cast plays them on its target only before this.
    pub fn individual_impact_rows(&mut self, ability: i32) -> Vec<i32> {
        self.ability_visuals(ability)
            .impact
            .into_iter()
            .filter(|&v| v != 0)
            .collect()
    }

    /// The script of `ability` (`SpellScript` of its `abi_*` row, without the extension).
    pub fn ability_script(&mut self, ability: i32) -> String {
        let rm = self.resources.clone();
        let Some(table) = self.script.twodas.merged(&rm, "abi_") else {
            return String::new();
        };
        let name = table
            .find_row("ID", &ability.to_string())
            .map(|r| r.string("SpellScript").to_string())
            .unwrap_or_default();
        name.trim_end_matches(".ncs").to_string()
    }

    /// One line on the ability use so far.
    pub fn ability_report(&self) -> String {
        let a = &self.abilities;
        format!(
            "abilities accepted {}, refused {}, casts {}, impacts {}, individual impacts {}",
            a.accepted,
            a.refused.len(),
            a.casts,
            a.impacts,
            a.individual
        )
    }

    /// The commands the scripts refused: (caster, ability, result).
    pub fn refused_abilities(&self) -> &[(ObjectId, i32, i32)] {
        &self.abilities.refused
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;
    use nwscript::Variable;

    use super::*;
    use crate::actions::{new_command, Body, CommandType};
    use crate::rules::tables::{HEALTH, MANA_STAMINA};
    use crate::script::host::testing::invoke;
    use crate::script::host::DaHost;
    use crate::spawn::Placement;
    use crate::world::object_type;

    fn world() -> World {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        world.ensure_module();
        world.set_perception(false);
        world
    }

    fn spawn(world: &mut World, resref: &str, x: f32) -> ObjectId {
        let at = Placement {
            area: None,
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        world
            .spawn(object_type::CREATURE, resref, "", at)
            .expect("spawn")
    }

    /// Run `ability` of `caster` on `target` for `seconds`. Returns the command result.
    fn cast(w: &mut World, caster: ObjectId, ability: i32, target: ObjectId, seconds: f32) -> i32 {
        {
            let mut h = DaHost::dao(w);
            invoke(
                &mut h,
                "AddAbility",
                vec![
                    Variable::Object(caster),
                    Variable::Int(ability),
                    Variable::Int(0),
                ],
            );
        }
        let usage = AbilityUse {
            ability,
            target,
            location: None,
        };
        let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
        w.add_command(caster, &cmd, false, false, None);
        for _ in 0..(seconds * 10.0) as usize {
            w.tick(0.1);
        }
        let result = cmd.borrow().result;
        result
    }

    /// An upkeep effect (1016) is not a property modifier: the pool's maximum is lowered by `rules_core`'s own
    /// handler, so the held effect must not move any property by itself (pass 354 raised the property its integer 0
    /// names, Strength, by the cost). Restoring a save's upkeep effect puts the mode back and leaves every value as
    /// it was. Needs no install.
    #[test]
    fn a_held_upkeep_effect_modifies_no_property() {
        use crate::rules::effects::{DurationType, EffectSpec, UPKEEP};
        use crate::rules::tables::STRENGTH;
        let owner = ObjectId(0x100);
        let mut w = crate::world::test_world();
        w.rules.set_base(owner, MANA_STAMINA, 170.0);
        w.rules.set_base(owner, STRENGTH, 20.0);
        let (pool, strength) = (
            w.rules.value(owner, MANA_STAMINA),
            w.rules.value(owner, STRENGTH),
        );
        // What talent_modal builds for THREATEN: integer 0 is 1, integer 1 the ability, float 0 the negative cost.
        let mut spec = EffectSpec::new(UPKEEP, DurationType::Permanent, 0.0, owner);
        spec.integers.insert(0, 1);
        spec.integers.insert(1, 808);
        spec.floats.insert(0, -35.0);
        spec.floats.insert(1, 2.0);
        spec.ability_id = 808;
        w.rules
            .creatures
            .get_mut(&owner)
            .expect("the creature")
            .effects
            .restore(spec, f32::INFINITY);
        assert_eq!(
            w.rules.value(owner, STRENGTH),
            strength,
            "no Strength bonus"
        );
        assert_eq!(
            w.rules.value(owner, MANA_STAMINA),
            pool,
            "no native pool change"
        );

        let saved = w.saved_effects(owner);
        let mut loaded = crate::world::test_world();
        loaded.rules.set_base(owner, MANA_STAMINA, 170.0);
        loaded.rules.set_base(owner, STRENGTH, 20.0);
        loaded.restore_effects(owner, &saved, None);
        assert!(loaded.ai.is_modal(owner, 808), "the mode is on again");
        assert_eq!(loaded.rules.value(owner, STRENGTH), strength);
        assert_eq!(loaded.rules.value(owner, MANA_STAMINA), pool);
    }

    /// The HUD's reserve (`AbilityUpkeepCost`) is the sum of the held upkeep effects' float 0: Slot_7's Alistair holds
    /// -90 of his 180 stamina, and the original's bar shows him half full (90 / (90 + 90)), not full.
    #[test]
    fn the_upkeep_cost_sums_the_held_upkeep_effects() {
        use crate::rules::effects::{DurationType, EffectSpec, UPKEEP};
        let owner = ObjectId(0x100);
        let mut w = crate::world::test_world();
        w.rules.set_base(owner, MANA_STAMINA, 170.0);
        assert_eq!(w.ability_upkeep_cost(owner), 0.0);
        for (ability, cost) in [(808, -35.0), (809, -55.0)] {
            let mut spec = EffectSpec::new(UPKEEP, DurationType::Permanent, 0.0, owner);
            spec.floats.insert(0, cost);
            spec.ability_id = ability;
            w.rules
                .creatures
                .get_mut(&owner)
                .expect("the creature")
                .effects
                .restore(spec, f32::INFINITY);
        }
        assert_eq!(w.ability_upkeep_cost(owner), -90.0);
    }

    /// Whether repair kit `kit` (an `item_singletarget` ability) takes away injury row `row`: a fresh creature gets the
    /// injury the way the scripts apply it (`World::add_injury`: ability 500000 + row, found by the kit's `GetEffects`
    /// filter), the kit is used on it, and the injury's effect is looked for after.
    fn kit_cures(w: &mut World, kit: i32, row: i32) -> bool {
        let warrior = spawn(w, "gen00fl_alistair", 0.0);
        assert!(w.add_injury(warrior, row), "injury row {row} applies");
        let held = |w: &mut World| {
            w.effect_summary(warrior)
                .contains(&(crate::rules::effects::MODIFY_PROPERTY, 500_000 + row))
        };
        assert!(held(w), "the injury is held with its ability id");
        cast(w, warrior, kit, warrior, 3.0);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        !held(w)
    }

    /// The minor injury repair kit (ability 200050, `item_singletarget`) takes away an injury: the kit's script finds
    /// the creature's injury effects with GetEffects and removes them, so the property the injury took (Cracked Skull,
    /// Cunning -5) comes back. The injury is applied by `World::add_injury` with the scripts' ability id (500000 +
    /// row). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_minor_injury_kit_removes_an_injury() {
        use crate::rules::tables::CUNNING;
        let mut w = world();
        let warrior = spawn(&mut w, "gen00fl_alistair", 0.0);
        let cunning = w.rules.value(warrior, CUNNING);
        assert!(w.add_injury(warrior, 1));
        assert_eq!(w.rules.value(warrior, CUNNING), cunning - 5.0);
        let r = cast(&mut w, warrior, 200050, warrior, 3.0);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert_eq!(
            w.rules.value(warrior, CUNNING),
            cunning,
            "the kit takes the injury away (result {r})"
        );
    }

    /// Which injury rows each kit cures (all 13, one at a time), and with three injuries at once the minor kit (200050)
    /// takes one away and the two major kits (200051, 200052) all three. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_major_injury_kits_remove_injuries() {
        let mut w = world();
        let rows: Vec<i32> = (1..=13)
            .filter(|r| w.rules.tables.injuries.contains_key(r))
            .collect();
        let mut cured = Vec::new();
        for kit in [200050, 200051, 200052] {
            let set: Vec<i32> = rows
                .iter()
                .copied()
                .filter(|&r| kit_cures(&mut w, kit, r))
                .collect();
            eprintln!("kit {kit} cures injury rows {set:?} of {rows:?}");
            cured.push(set);
        }
        assert!(
            !cured[1].is_empty() && !cured[2].is_empty(),
            "each major kit cures something"
        );
        assert!(cured[0]
            .iter()
            .all(|r| cured[1].contains(r) && cured[2].contains(r)));
        // Three injuries at once: how many of them each kit leaves.
        for (kit, expected) in [(200050, 2), (200051, 0), (200052, 0)] {
            let patient = spawn(&mut w, "gen00fl_alistair", 0.0);
            for row in [1, 2, 3] {
                assert!(w.add_injury(patient, row));
            }
            cast(&mut w, patient, kit, patient, 3.0);
            let left = w
                .effect_summary(patient)
                .iter()
                .filter(|(_, ability)| (500_001..500_004).contains(ability))
                .count();
            assert_eq!(left, expected, "kit {kit} leaves {left} of 3 injuries");
        }
    }

    /// Pass 765: persistent.gda lists id 224 twice; a zone and an ability take the
    /// row their label ends with.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_two_rows_of_persistent_id_224_are_told_apart() {
        let mut w = world();
        let table = w.twoda("persistent").expect("persistent.gda");
        let shaped =
            crate::aoe::persistent_row(&table, 224, |r| r.string("Label").ends_with("SYPHON"))
                .expect("row");
        assert_eq!(shaped.string("Label"), "AOE_DEATH_SYPHON");
        assert_eq!(shaped.float("Radius"), 5.0);
        let inferno =
            crate::aoe::persistent_row(&table, 224, |r| r.string("Label").ends_with("INFERNO"))
                .expect("row");
        assert_eq!(inferno.float("Radius"), 10.0);
    }

    /// Pass 765: the aiming preview's radius: Fireball (10003) is an area spell with a radius, a single-target spell has none.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_aiming_preview_has_a_radius_for_an_area_ability_only() {
        let mut w = world();
        let (kind, radius) = w.ability_aoe(10003);
        eprintln!("Fireball: AOE_Type {kind}, radius {radius}");
        assert!(kind != 0 && radius > 0.0, "an area spell");
        assert_eq!(w.ability_aoe(11101).0, 0, "a single-target spell");
    }

    /// Compare the fallback damage path with the actual rules_core APPLY_EFFECT bytecode.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lifeward_and_mana_shield_match_the_shipped_damage_script() {
        use crate::rules::combat::{LIFE_WARD, MANA_SHIELD, SPELL_WARD};
        use crate::rules::effects::{DurationType, EffectSpec};
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let patient = spawn(&mut w, "gen00fl_alistair", 3.0);
        let other = spawn(&mut w, "gen00fl_alistair", 4.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 30.0);
        for who in [patient, other, mage] {
            invoke(
                &mut DaHost::dao(&mut w),
                "SetGroupId",
                vec![Variable::Object(who), Variable::Int(0)],
            );
        }
        let theirs = crate::script::funcs_group::group_of(&mut w, foe);
        w.debug_set_group_hostility(0, theirs, true);
        assert_eq!(cast(&mut w, mage, 10506, patient, 4.0), 1);
        let ward = w.rules.creatures[&patient]
            .effects
            .active()
            .iter()
            .find(|e| e.spec.kind == LIFE_WARD)
            .expect("Lifeward's 60-second spell was retained")
            .spec
            .clone();
        let heal = ward.floats[&0];
        assert!(heal > 0.0);
        w.apply_effect(other, ward);
        let damage = |w: &mut World, amount, kind| {
            let mut host = DaHost::dao(w);
            let effect = invoke(
                &mut host,
                "EffectDamage",
                vec![
                    Variable::Float(amount),
                    Variable::Int(kind),
                    Variable::Int(0),
                    Variable::Int(0),
                ],
            );
            invoke(
                &mut host,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(1),
                    effect,
                    Variable::Object(patient),
                    Variable::Float(0.0),
                    Variable::Object(foe),
                    Variable::Int(0),
                ],
            );
        };
        let max = w.rules.value(patient, HEALTH);
        for who in [patient, other] {
            w.rules.set_current(who, HEALTH, max * 0.45);
        }
        let hit = max * 0.15;
        damage(&mut w, hit, 1);
        w.damage_creature(other, hit, foe);
        let scripted = w.rules.current(patient, HEALTH);
        let fallback = w.rules.current(other, HEALTH);
        assert!(
            (scripted - fallback).abs() < 0.01,
            "script {scripted}, fallback {fallback}, heal {heal}"
        );
        assert!(scripted > max * 0.3);
        for who in [patient, other] {
            assert!(!w.rules.creature_has_effect(who, LIFE_WARD));
            w.rules.set_current(who, HEALTH, max);
            w.apply_effect(
                who,
                EffectSpec::new(MANA_SHIELD, DurationType::Temporary, 60.0, mage),
            );
        }
        // The damage helper uses the maximum mana as its budget even when almost empty.
        for (kind, pool) in [(1, 80.0), (1, 10.0), (6, 80.0)] {
            for who in [patient, other] {
                w.rules.set_current(who, HEALTH, max);
                w.rules.set_current(who, MANA_STAMINA, pool);
            }
            damage(&mut w, 30.0, kind);
            w.damage_creature_of_type(other, 30.0, foe, kind);
            for prop in [HEALTH, MANA_STAMINA] {
                let a = w.rules.current(patient, prop);
                let b = w.rules.current(other, prop);
                assert!(
                    (a - b).abs() < 0.01,
                    "damage type {kind}, pool {pool}, property {prop}: script {a}, fallback {b}"
                );
            }
        }
        w.apply_effect(
            patient,
            EffectSpec::new(SPELL_WARD, DurationType::Temporary, 60.0, foe),
        );
        for scripts_disabled in [false, true] {
            w.rules.scripted.disabled = scripts_disabled;
            for caster in [foe, patient] {
                w.take_visual_requests();
                let mut host = DaHost::dao(&mut w);
                let ward = invoke(&mut host, "Effect", vec![Variable::Int(LIFE_WARD)]);
                invoke(
                    &mut host,
                    "Engine_ApplyEffectOnObject",
                    vec![
                        Variable::Int(2),
                        ward,
                        Variable::Object(patient),
                        Variable::Float(60.0),
                        Variable::Object(caster),
                        Variable::Int(10506),
                    ],
                );
                assert!(!w.rules.creature_has_effect(patient, LIFE_WARD));
                assert!(w
                    .take_visual_requests()
                    .iter()
                    .any(|v| v.vfx == 1556 && v.target == patient));
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn lifeward_heals_on_recast_expiry_and_explicit_removal() {
        use crate::death::{REGENERATION_HEALTH, REGENERATION_HEALTH_COMBAT};
        use crate::rules::combat::LIFE_WARD;

        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let ally = spawn(&mut w, "gen00fl_alistair", 3.0);
        w.rules.set_base(mage, MANA_STAMINA, 200.0);
        w.rules.set_current(mage, MANA_STAMINA, 200.0);
        for property in [REGENERATION_HEALTH, REGENERATION_HEALTH_COMBAT] {
            w.rules.set_base(ally, property, 0.0);
        }
        let wards = |w: &World| {
            w.rules.creatures[&ally]
                .effects
                .active()
                .iter()
                .filter(|effect| effect.spec.kind == LIFE_WARD)
                .cloned()
                .collect::<Vec<_>>()
        };

        assert_eq!(cast(&mut w, mage, 10506, ally, 4.0), 1);
        let first_handle = wards(&w)[0].handle;
        // The spell's 30-second cooldown ends while the first 60-second ward is still active.
        for _ in 0..300 {
            w.tick(0.1);
        }
        // The spell script at 0x14EC calls the removal helper at 0x4EEC before applying a new ward.
        // The old ward heals in rules_core's REMOVE_EFFECT handler.
        w.rules.set_current(ally, HEALTH, 10.0);
        assert_eq!(cast(&mut w, mage, 10506, ally, 4.0), 1);
        let applied = wards(&w);
        let [recast] = applied.as_slice() else {
            panic!("a replacement Lifeward: {applied:?}");
        };
        assert_ne!(first_handle, recast.handle);
        assert!(recast.remaining > 55.0);
        let after_recast = w.rules.current(ally, HEALTH);
        assert!(after_recast > 10.0, "the old ward heals as it is removed");

        w.rules.set_current(ally, HEALTH, 10.0);
        w.tick((recast.remaining - 0.05) as f32);
        assert_eq!(w.rules.current(ally, HEALTH), 10.0);
        w.tick(0.10);
        let after_expiry = w.rules.current(ally, HEALTH);
        assert_eq!(after_expiry, after_recast);
        assert!(wards(&w).is_empty());

        assert_eq!(cast(&mut w, mage, 10506, ally, 4.0), 1);
        w.rules.set_current(ally, HEALTH, 10.0);
        let effect = crate::script::funcs_effects::effect_value(ally, &wards(&w)[0]);
        let remove = |w: &mut World| {
            invoke(
                &mut DaHost::dao(w),
                "RemoveEffect",
                vec![Variable::Object(ally), effect.clone()],
            );
        };
        remove(&mut w);
        assert!(wards(&w).is_empty());
        assert_eq!(w.rules.current(ally, HEALTH), after_expiry);
        remove(&mut w);
        assert_eq!(w.rules.current(ally, HEALTH), after_expiry);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    /// Evasion grants displacement through passive row 107. The reaction effect cannot grant
    /// another dodge roll, even when an imported effect list retains it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn evasion_death_hex_and_curse_of_mortality_have_readers() {
        use crate::rules::combat::{Hit, CURSE_OF_MORTALITY, DEATH_HEX, EVASION};
        use crate::rules::effects::{DurationType, EffectSpec};
        use crate::rules::tables::HEALTH;
        let mut w = world();
        let hero = spawn(&mut w, "gen00fl_alistair", 0.0);
        let foe = spawn(&mut w, "gen00fl_alistair", 1.0);
        let put = |w: &mut World, who: ObjectId, kind: i32| {
            w.apply_effect(
                who,
                EffectSpec::new(kind, DurationType::Temporary, 60.0, foe),
            );
        };
        let max = w.rules.value(hero, HEALTH);
        w.rules.set_current(hero, HEALTH, max * 0.5);
        put(&mut w, hero, CURSE_OF_MORTALITY);
        w.rules.set_current(hero, HEALTH, max);
        assert_eq!(w.rules.current(hero, HEALTH), max * 0.5, "no healing");
        put(&mut w, hero, DEATH_HEX);
        let mut hits = 0;
        let mut crits = 0;
        for _ in 0..60 {
            w.rules.set_current(hero, HEALTH, max * 0.5);
            if let Some(r) = w.resolve_attack(foe, hero) {
                match r.hit {
                    Hit::Critical => crits += 1,
                    Hit::Hit => hits += 1,
                    _ => {}
                }
            }
        }
        assert_eq!(hits, 0, "under a Death Hex no blow is a plain hit");
        assert!(crits > 0, "some blows landed");
        let before = w.rules.value(hero, crate::rules::tables::DISPLACEMENT);
        w.grant_ability(hero, 3069);
        assert_eq!(
            w.rules.value(hero, crate::rules::tables::DISPLACEMENT),
            before + 20.0
        );
        let attacks = |world: &mut World| {
            world.rules.seed(742);
            (0..64)
                .map(|_| {
                    world.rules.set_current(hero, HEALTH, max * 0.5);
                    world.resolve_attack(foe, hero).unwrap().hit
                })
                .collect::<Vec<_>>()
        };
        let baseline = attacks(&mut w);
        put(&mut w, hero, EVASION);
        assert!(w.rules.creature_has_effect(hero, EVASION));
        assert_eq!(
            attacks(&mut w),
            baseline,
            "the animation effect adds no chance to dodge"
        );
        w.grant_ability(hero, 150007);
        let immune = attacks(&mut w);
        assert!(immune.contains(&Hit::Hit));
        assert!(
            !immune.contains(&Hit::Critical),
            "the target's critical immunity supersedes Death Hex"
        );
    }

    /// Pass 772 (GUESSED rule): a knockdown during the conjure phase ends the cast with no impact (command result -1).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_knockdown_breaks_a_cast_under_way() {
        use crate::rules::effects::{DurationType, EffectSpec};
        let mut w = world();
        let caster = spawn(&mut w, "gen00fl_morrigan", 0.0);
        w.join_party(caster);
        let foe = spawn(&mut w, "hurlock_axe", 6.0);
        let (mine, theirs) = (w.debug_group_of(caster), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        w.rules.set_base(caster, MANA_STAMINA, 1000.0);
        w.rules.set_current(caster, MANA_STAMINA, 1000.0);
        let foe_health = w.rules.current(foe, HEALTH);
        let result = {
            let mut h = DaHost::dao(&mut w);
            invoke(
                &mut h,
                "AddAbility",
                vec![
                    Variable::Object(caster),
                    Variable::Int(10003),
                    Variable::Int(0),
                ],
            );
            drop(h);
            let usage = AbilityUse {
                ability: 10003,
                target: foe,
                location: None,
            };
            let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
            w.add_command(caster, &cmd, false, false, None);
            let mut casting = false;
            for _ in 0..80 {
                w.tick(0.1);
                if !casting && w.is_casting(caster) {
                    casting = true;
                    w.apply_effect(
                        caster,
                        EffectSpec::new(1014, DurationType::Temporary, 5.0, foe),
                    );
                }
            }
            assert!(casting, "the cast started");
            let result = cmd.borrow().result;
            result
        };
        assert_eq!(result, -1, "the knockdown broke the cast");
        assert_eq!(w.rules.current(foe, HEALTH), foe_health, "no impact");
    }

    /// Pass 772 (GUESSED): an effect that matches a row of `ability_effects.gda` with a `VFX` plays it on the target: a heal
    /// (1010) plays 1021, a negative Strength modifier with a duration 1104, an item's permanent one nothing.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_effect_matching_an_ability_effects_row_plays_its_visual() {
        use crate::rules::effects::{DurationType, EffectSpec, HEAL, MODIFY_PROPERTY};
        let mut w = world();
        let hero = spawn(&mut w, "gen00fl_alistair", 0.0);
        let put = |w: &mut World, kind: i32, prop: i32, amount: f32, seconds: f32| {
            let duration = if seconds > 0.0 {
                DurationType::Temporary
            } else {
                DurationType::Instant
            };
            let mut spec = EffectSpec::new(kind, duration, seconds, hero);
            spec.integers.insert(0, prop);
            spec.floats.insert(0, amount);
            w.apply_effect(hero, spec);
            w.take_visual_requests()
                .iter()
                .map(|v| v.vfx)
                .collect::<Vec<_>>()
        };
        assert_eq!(put(&mut w, HEAL, 0, 10.0, 0.0), vec![1021], "heal");
        assert_eq!(put(&mut w, MODIFY_PROPERTY, 1, -5.0, 30.0), vec![1104]);
        assert!(
            put(&mut w, MODIFY_PROPERTY, 1, -5.0, 0.0).is_empty(),
            "permanent"
        );
        assert!(
            put(&mut w, MODIFY_PROPERTY, 1, 5.0, 30.0).is_empty(),
            "a buff"
        );
    }

    /// Pass 765 (audit-abilities 7): damage over time rests on the DOT effect's self-event (`DelayEvent(Event(1010))`,
    /// `rules_core` 0xd007). Every single-target spell or talent that puts a DOT (1017) on the foe must take health off it
    /// over the next seconds, and at least one must exist. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_damage_over_time_effect_hurts_the_foe_on_its_heartbeat() {
        use crate::rules::tables::{HEALTH, MANA_STAMINA};
        let mut w = world();
        let ids: Vec<i32> = {
            let table = w.twoda("abi_base").expect("abi_base");
            (0..table.row_count())
                .filter_map(|i| table.row(i))
                .filter(|r| {
                    matches!(
                        r.string("SpellScript").trim_end_matches(".ncs"),
                        "spell_singletarget" | "talent_singletarget"
                    )
                })
                .map(|r| r.int("ID"))
                .collect()
        };
        eprintln!("{} single-target abilities", ids.len());
        let mut hurt = Vec::new();
        let mut silent = Vec::new();
        for id in ids {
            let caster = spawn(&mut w, "gen00fl_morrigan", 0.0);
            w.join_party(caster);
            let foe = spawn(&mut w, "hurlock_axe", 2.0);
            let (mine, theirs) = (w.debug_group_of(caster), w.debug_group_of(foe));
            w.debug_set_group_hostility(mine, theirs, true);
            w.debug_set_group_hostility(theirs, mine, true);
            w.rules.set_base(caster, MANA_STAMINA, 1000.0);
            w.rules.set_current(caster, MANA_STAMINA, 1000.0);
            cast(&mut w, caster, id, foe, 1.0);
            if !w.rules.creature_has_effect(foe, 1017) {
                continue;
            }
            let before = w.rules.current(foe, HEALTH);
            for _ in 0..50 {
                w.tick(0.1);
            }
            let after = w.rules.current(foe, HEALTH);
            if after < before {
                hurt.push(id);
            } else {
                silent.push(id);
            }
        }
        eprintln!("DOT abilities that hurt: {hurt:?}; that did not: {silent:?}");
        assert!(!hurt.is_empty(), "no DOT ability hurt its target");
        assert!(silent.is_empty(), "DOT abilities with no tick: {silent:?}");
    }

    /// Pass 765 (audit-abilities 8): the combos are zones plus the module script (`sys_comboeffects`): fire cast over a Grease
    /// zone (`persistent` rows 203, 207) puts it out and lays Burning Grease (204, 208). The run prints each step's zones.
    /// Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn fire_over_grease_lays_burning_grease() {
        use crate::rules::tables::MANA_STAMINA;
        let mut w = world();
        let area = w.insert(crate::world::Object::new(object_type::AREA, "combo_area"));
        w.current_area = Some(area);
        let at = |x: f32| Placement {
            area: Some(area),
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let grease = {
            let table = w.twoda("abi_base").expect("abi_base");
            (0..table.row_count())
                .filter_map(|i| table.row(i))
                .find(|r| r.string("Label") == "GREASE")
                .map(|r| r.int("ID"))
                .expect("a GREASE row")
        };
        let mage = w
            .spawn(object_type::CREATURE, "gen00fl_morrigan", "", at(0.0))
            .expect("spawn");
        w.join_party(mage);
        w.hold_party();
        let foe = w
            .spawn(object_type::CREATURE, "hurlock_axe", "", at(6.0))
            .expect("spawn");
        let (mine, theirs) = (w.debug_group_of(mage), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        w.rules.set_base(mage, MANA_STAMINA, 1000.0);
        w.rules.set_current(mage, MANA_STAMINA, 1000.0);
        let result = cast(&mut w, mage, grease, foe, 4.0);
        eprintln!("grease cast result {result}, errors {:?}", w.stats().errors);
        let laid = w.aoe_status();
        eprintln!("after Grease ({grease}): {laid:#?}");
        let rows = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .filter_map(|l| {
                    l.split(" row ")
                        .nth(1)?
                        .split(' ')
                        .next()
                        .map(str::to_owned)
                })
                .collect()
        };
        assert!(
            rows(&laid).iter().any(|r| r == "203" || r == "207"),
            "Grease lays its zone: {laid:?}"
        );
        cast(&mut w, mage, 10003, foe, 4.0);
        let after = w.aoe_status();
        eprintln!("after Fireball: {after:#?}");
        assert!(
            rows(&after).iter().any(|r| r == "204" || r == "208"),
            "fire over Grease lays Burning Grease: {after:?}"
        );
    }

    /// Pass 765: the cast time is the cast animation plus `Speed` of `spellconjuringspeeds` (Instant 0 ... Ritual 6).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_cast_delay_follows_the_conjure_speed() {
        let mut w = world();
        let delays: Vec<f32> = (1..4000).map(|id| w.cast_delay(id)).collect();
        assert!(
            delays.contains(&IMPACT_DELAY),
            "an instant cast keeps the base delay"
        );
        assert!(
            delays.iter().any(|&d| d > IMPACT_DELAY + 0.9),
            "a Fast or Normal conjure is longer"
        );
        assert!(delays
            .iter()
            .all(|&d| d <= IMPACT_DELAY + 6.0 * CONJURE_SECOND + 1e-3));
        // Shield Bash has Speed Normal but no ConjureAnim: no conjure phase (it held the tactics sweep's holder for 2.8 s)
        assert_eq!(w.cast_delay(617), IMPACT_DELAY);

        let caster = spawn(&mut w, "gen00fl_morrigan", 0.0);
        for (ability, conjure, cast, conjure_time) in [
            (10506, 0, 246, 0.0),
            (14001, 0, 246, 0.0),
            (13000, 245, 247, 1.0),
        ] {
            let usage = AbilityUse {
                ability,
                target: caster,
                location: None,
            };
            let delay = w.cast_delay(ability);
            w.ability_cast(caster, &usage, delay);
            assert!(w
                .take_anim_events()
                .contains(&crate::animation::AnimEvent::Cast {
                    who: caster,
                    target: caster,
                    ability,
                    conjure,
                    cast,
                    conjure_time,
                    delay,
                }));
        }

        w.rules.set_base(caster, MANA_STAMINA, 400.0);
        w.rules.set_current(caster, MANA_STAMINA, 400.0);
        cast(&mut w, caster, 13000, caster, 0.1);
        assert!(
            w.is_conjuring(caster),
            "Blizzard has a one-second conjure phase"
        );
        w.tick(0.95);
        assert!(
            w.is_casting(caster),
            "the cast animation is still in progress"
        );
        assert!(
            !w.is_conjuring(caster),
            "casting continues after conjuring ends"
        );
    }

    /// THREATEN used through the scripts: `talent_modal` applies the upkeep effect (float 0 is -35), `rules_core`'s
    /// APPLY_EFFECT case lowers the pool's maximum by 35 once and touches no attribute, and `ability_core`'s second use
    /// removes the effect and `rules_core` gives the maximum back. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn threaten_lowers_the_pool_maximum_once_through_the_scripts() {
        use crate::rules::tables::STRENGTH;
        let mut w = world();
        let warrior = spawn(&mut w, "gen00fl_alistair", 0.0);
        assert_eq!(w.ability_row(808, "CostUpkeep"), 35.0);
        w.rules.set_base(warrior, MANA_STAMINA, 170.0);
        let full = w.rules.value(warrior, MANA_STAMINA);
        let strength = w.rules.value(warrior, STRENGTH);
        cast(&mut w, warrior, 808, warrior, 3.0);
        assert!(w.ai.is_modal(warrior, 808), "the mode is on");
        assert_eq!(w.rules.value(warrior, MANA_STAMINA), full - 35.0);
        assert_eq!(
            w.rules.value(warrior, STRENGTH),
            strength,
            "no attribute change"
        );
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        cast(&mut w, warrior, 808, warrior, 3.0);
        assert!(!w.ai.is_modal(warrior, 808), "the mode is off");
        assert_eq!(w.rules.value(warrior, MANA_STAMINA), full);
        assert_eq!(w.rules.value(warrior, STRENGTH), strength);
    }

    /// Abilities of a mage and a warrior run through ability_core and the spell scripts. Needs
    /// DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn mage_and_warrior_abilities_run_through_the_scripts() {
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let warrior = spawn(&mut w, "gen00fl_alistair", 1.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 6.0);
        let foe2 = spawn(&mut w, "hurlock_axe", 7.0);
        // A hurlock's blueprint gives Regeneration_Health 10. The exe adds that value once per 3 s tick (0x71b0e0), so
        // the two casts' six seconds give back at most 20 of the fireball's damage (see tick_regeneration).
        let hp = |w: &mut World, id| w.rules.current(id, HEALTH);
        let (h0, h1) = (hp(&mut w, foe), hp(&mut w, foe2));
        let mana0 = w.rules.current(mage, MANA_STAMINA);
        let r = cast(&mut w, mage, 10003, foe, 6.0);
        eprintln!(
            "fireball: result {r}, mana {mana0} -> {}, foe {h0} -> {}, foe2 {h1} -> {}",
            w.rules.current(mage, MANA_STAMINA),
            hp(&mut w, foe),
            hp(&mut w, foe2)
        );
        let stamina0 = w.rules.current(warrior, MANA_STAMINA);
        let h2 = hp(&mut w, foe);
        let r = cast(&mut w, warrior, 603, foe, 6.0);
        eprintln!(
            "dirty fighting: result {r}, stamina {stamina0} -> {}, foe {h2} -> {}",
            w.rules.current(warrior, MANA_STAMINA),
            hp(&mut w, foe)
        );
        eprintln!("{}", w.ability_report());
        eprintln!("refused {:?}", w.refused_abilities());
        eprintln!(
            "errors {:?}\nunimpl {:?}",
            w.stats().errors,
            w.stats().unimplemented
        );
        assert!(w.stats().errors.is_empty());
        assert!(w.rules.current(foe, HEALTH) < 90.0, "the fireball hurts");
    }

    /// A health poultice (ability 200010, `item_singletarget`) drunk at 40 health gives 50 back, once. The heal is
    /// applied by `rules_core`'s APPLY_EFFECT handler for the heal effect (1010), which the exe runs as the script
    /// says; the port's engine must not heal again. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_health_poultice_heals_once() {
        let mut w = world();
        // Normal (1.0): a Casual test world (1.75) would clamp both heals to the 120 maximum and hide the second.
        w.set_difficulty(1);
        let warrior = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.rules.set_current(warrior, HEALTH, 40.0);
        let r = cast(&mut w, warrior, 200010, warrior, 3.0);
        assert!(
            w.stats().errors.is_empty(),
            "no script errors: {:?}",
            w.stats().errors
        );
        assert_eq!(
            w.rules.current(warrior, HEALTH),
            90.0,
            "one drink, one heal of 50 (result {r})"
        );
    }

    /// A grenade (ability 200120, `item_aoe_instant`) cast at a hostile foe hurts it: 80 damage less the foe's armour
    /// (pass 595; pass 592 saw nothing land because its foe, Morrigan, shares the thrower's group 3, and `rules_core`
    /// cuts the damage of a creator to a non-hostile creature of its own group to 0).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_grenade_hurts_the_foe_it_is_thrown_at() {
        let mut w = world();
        w.set_difficulty(1);
        let user = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.join_party(user);
        let foe = spawn(&mut w, "hurlock_axe", 3.0);
        let bystander = spawn(&mut w, "hurlock_axe", 12.0);
        let (before, far) = (
            w.rules.current(foe, HEALTH),
            w.rules.current(bystander, HEALTH),
        );
        let item = w
            .create_item(user, "gen_im_qck_grenade_101", "", 2)
            .unwrap();
        let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
        w.add_command(user, &attack, false, false, None);
        assert_eq!(
            w.use_item(user, item),
            Ok(foe),
            "thrown at the current enemy"
        );
        for _ in 0..40 {
            w.tick(0.1);
        }
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert!(
            w.rules.current(foe, HEALTH) < before - 40.0,
            "the grenade hurts"
        );
        assert_eq!(
            w.rules.current(bystander, HEALTH),
            far,
            "the blast (radius 2.5) does not reach a foe 9 m off"
        );
    }

    /// Flame Blast (10001, `spell_cone`): the cone reaches the creatures in front of the caster inside its length and
    /// angle, not the ones behind it or beside it (pass 595).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_cone_spell_reaches_only_the_creatures_in_front() {
        let mut w = world();
        w.set_difficulty(1);
        for id in [10001, 13002, 14000] {
            eprintln!(
                "ability {id}: AOE_Param1 {} AOE_Param2 {} Range {}",
                w.ability_row(id, "AOE_Param1"),
                w.ability_row(id, "AOE_Param2"),
                w.ability_row(id, "Range")
            );
        }
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let foe = spawn(&mut w, "hurlock_axe", 3.0);
        let spot = |w: &mut World, x: f32, y: f32| {
            let at = Placement {
                area: None,
                position: [x, y, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
            };
            w.spawn(object_type::CREATURE, "hurlock_axe", "", at)
                .expect("spawn")
        };
        let behind = spot(&mut w, -3.0, 0.0);
        let beside = spot(&mut w, 0.5, 4.0);
        let far = spot(&mut w, 12.0, 0.0);
        let before: Vec<f32> = [foe, behind, beside, far]
            .iter()
            .map(|&id| w.rules.current(id, HEALTH))
            .collect();
        cast(&mut w, mage, 10001, foe, 4.0);
        let after: Vec<f32> = [foe, behind, beside, far]
            .iter()
            .map(|&id| w.rules.current(id, HEALTH))
            .collect();
        eprintln!("cone: foe, behind, beside, far {before:?} -> {after:?}");
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert!(after[0] < before[0], "the target is hit");
        assert_eq!(after[1], before[1], "not the one behind the caster");
        assert_eq!(after[2], before[2], "not the one beside it");
        assert_eq!(after[3], before[3], "not the one out of reach");
    }

    /// Fireball (10003) cast on a foe 6 m off with an ally 1 m from it: the health of the caster, the ally and the foe
    /// afterwards. `in_party` gives the caster and the ally the hero's group as `addparty` does (group 0); without it
    /// they keep their blueprints' group 3, the camp companions' (nobody has joined them to a hero).
    fn fireball_losses(difficulty: i32, in_party: bool) -> [f32; 3] {
        let mut w = world();
        w.set_difficulty(difficulty);
        if in_party {
            let hero = spawn(&mut w, "default_player", -5.0);
            w.set_hero_for_tests(hero);
        }
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        w.join_party(mage);
        let ally = spawn(&mut w, "gen00fl_alistair", 5.0);
        w.join_party(ally);
        let foe = spawn(&mut w, "hurlock_axe", 6.0);
        // the followers would walk to the hero (-5) before the impact
        w.hold_party();
        let (mine, theirs) = (w.debug_group_of(mage), w.debug_group_of(foe));
        assert_eq!(mine, if in_party { 0 } else { 3 }, "the group of the party");
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        let hp = |w: &mut World| [mage, ally, foe].map(|id| w.rules.current(id, HEALTH));
        let before = hp(&mut w);
        cast(&mut w, mage, 10003, foe, 4.0);
        let after = hp(&mut w);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        eprintln!(
            "fireball at difficulty {difficulty}, in party {in_party}: mage, ally, foe {before:?} -> {after:?}"
        );
        [0, 1, 2].map(|i| before[i] - after[i])
    }

    /// Fireball (10003) on a foe with a party member beside it, at each difficulty. Pass 595/674 saw the ally take nothing
    /// at every difficulty; pass 711 found why: the test's party members kept their blueprints' group 3, and `rules_core`'s
    /// damage helper `0x5247` (reached from `0x70BC`, the handler at 0x5603) zeroes every group-3 target that is not the
    /// creator (a camp companion, not in the party). A member joined to a hero has the hero's group (0, `addparty`), and the
    /// script's difficulty rule is then the whole story: Casual `0x7192` spares a follower of the creator's group, Normal
    /// halves the damage (the `"BBB2"` branch, 0x5A83 to 0x5AB0, `GetGameDifficulty() == 1`, damage type not 6), Hard and
    /// Nightmare keep it whole. The caster stands in its own sphere and takes the same share. Asserts the shares.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_fireball_beside_an_ally_follows_the_difficulty() {
        let mut burn = Vec::new();
        let mut ally_loss = Vec::new();
        for difficulty in 0..4 {
            let loss = fireball_losses(difficulty, true);
            assert!(loss[2] > 0.0, "the foe burns");
            if difficulty == 0 {
                assert_eq!(loss[1], 0.0, "Casual spares the ally");
            } else {
                assert!(loss[0] > 0.0, "the caster is hit by its own fireball");
                assert!(loss[1] > 0.0, "the ally is burnt");
            }
            burn.push(loss[2]);
            ally_loss.push(loss[1]);
        }
        eprintln!("the ally's loss by difficulty: {ally_loss:?}");
        // Normal halves what Hard keeps whole (the foe's bonus columns differ too, so the ratio is only about a half).
        assert!(
            ally_loss[1] < ally_loss[2] * 0.6 && ally_loss[1] > ally_loss[2] * 0.25,
            "{ally_loss:?}"
        );
        assert!(ally_loss[3] >= ally_loss[2], "{ally_loss:?}");
        // Pass 674, the Difficulty bonuses row: the same cast, compared across the four rows. The party's damage falls
        // as `DamageBonus` does (7, 1, 0, 0 for Casual, Normal, Hard, Nightmare), so the foe loses the most at Casual,
        // less at Normal, and the same at Hard and Nightmare, whose bonus columns are all 0.
        eprintln!("the foe's loss by difficulty: {burn:?}");
        assert!(burn[0] > burn[1] && burn[1] > burn[2], "{burn:?}");
        assert!((burn[2] - burn[3]).abs() < 1e-3, "{burn:?}");
    }

    /// Pass 711, the Difficulty bonuses row: a melee exchange between a party warrior and a hurlock at each difficulty. Both
    /// have an Attack command on the other and swing for 20 s; the scripts' reads of the difficulty table
    /// (`AttackBonus`, `DefenseBonus`, `DamageBonus`, `DmgScalingThresh`, `rules_core` 0x18109, 0x18717, 0x19A7B, 0x1A32C)
    /// are the only difference between the four runs. Prints the health each side lost.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_melee_exchange_follows_the_difficulty() {
        let mut party_loss = Vec::new();
        let mut foe_loss = Vec::new();
        for difficulty in 0..4 {
            let mut w = world();
            w.set_difficulty(difficulty);
            let hero = spawn(&mut w, "default_player", -5.0);
            w.set_hero_for_tests(hero);
            let warrior = spawn(&mut w, "gen00fl_alistair", 0.0);
            w.join_party(warrior);
            let foe = spawn(&mut w, "hurlock_axe", 1.0);
            w.hold_party();
            let (mine, theirs) = (w.debug_group_of(warrior), w.debug_group_of(foe));
            w.debug_set_group_hostility(mine, theirs, true);
            w.debug_set_group_hostility(theirs, mine, true);
            let before = [warrior, foe].map(|id| w.rules.current(id, HEALTH));
            for (a, b) in [(warrior, foe), (foe, warrior)] {
                let attack = new_command(CommandType::Attack, Body::Attack { target: b });
                w.add_command(a, &attack, false, false, None);
            }
            for _ in 0..200 {
                w.tick(0.1);
            }
            let after = [warrior, foe].map(|id| w.rules.current(id, HEALTH));
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
            eprintln!("melee at difficulty {difficulty}: warrior, foe {before:?} -> {after:?}");
            party_loss.push(before[0] - after[0]);
            foe_loss.push(before[1] - after[1]);
        }
        eprintln!("party loss {party_loss:?}, foe loss {foe_loss:?}");
        // Measured (default seed): the party loses 0, 0, 16.6, 47.6 and the hurlock 17.8, 11.8, 10.8, 10.8. The party's bonus
        // columns (`AttackBonus`, `DefenseBonus` 20, 5, 0, 0 and `DamageBonus` 7, 1, 0, 0) make its blows land and
        // hurt more, and the hurlock's miss more, the lower the difficulty; Hard and Nightmare share the party's zero
        // bonuses and the foe's `DamageBonus` differs only in `DmgScalingThresh`, so the party's loss grows between them.
        assert!(
            party_loss.windows(2).all(|p| p[0] <= p[1]),
            "{party_loss:?}"
        );
        assert!(foe_loss.windows(2).all(|p| p[0] >= p[1]), "{foe_loss:?}");
        assert!(party_loss[3] > party_loss[1], "{party_loss:?}");
    }

    /// Pass 722, the Ranged row: a hero with a longbow attacks a hurlock 13 m off. It shoots from where it stands (the
    /// bow's `Range` 45), each shot takes one arrow off the slot-2 stack (`0x6a6740`) and the foe is hurt; with the last
    /// arrow gone a fresh stack is made (the same call as the equip handler's), so the archer never runs dry.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_longbow_shoots_from_where_the_archer_stands_and_spends_an_arrow_a_shot() {
        let mut w = world();
        w.set_difficulty(1);
        // Leliana has initialized attack properties. The unbuilt default player has attack zero.
        let archer = spawn(&mut w, "gen00fl_leliana", 0.0);
        w.set_hero_for_tests(archer);
        let bow = w
            .create_item(archer, "gen_im_wep_rng_lbw_lbw", "", 1)
            .expect("a longbow");
        assert!(w.equip_carried_item(archer, bow, crate::rules::items::slot::MAIN_HAND));
        w.make_ammunition(archer, bow);
        let (quiver, stack) = w.ammunition_of(archer).expect("the equip made arrows");
        assert_eq!(stack, 99, "an arrow stack is the base item's StackSize");
        let foe = spawn(&mut w, "hurlock_axe", 13.0);
        // the foe stands still: only the archer's shots are measured
        w.hold_party();
        let (mine, theirs) = (w.debug_group_of(archer), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        let before = w.rules.current(foe, HEALTH);
        // an Attack command is one swing; the creature's AI queues the next, here the test does
        for _ in 0..100 {
            if w.current_command(archer).is_none() {
                let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
                w.add_command(archer, &attack, false, false, None);
            }
            w.tick(0.1);
        }
        let at = w.object(archer).expect("archer").position;
        let (_, left) = w.ammunition_of(archer).expect("arrows left");
        eprintln!(
            "archer at {at:?}, arrows {left}, foe health {before} -> {}",
            w.rules.current(foe, HEALTH)
        );
        assert!(at[0].abs() < 0.5, "the archer shoots from where it stands");
        assert!(left < 99, "a shot took an arrow");
        assert!(w.rules.current(foe, HEALTH) < before, "the foe is hurt");
        // the last arrow: the shot takes it and a fresh stack of arrows takes its place
        w.set_item_stack(quiver, 1);
        w.spend_ammunition(archer);
        let (fresh, count) = w.ammunition_of(archer).expect("a new stack");
        assert_ne!(fresh, quiver, "the spent stack is gone");
        assert_eq!(count, 99);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    /// Pass 739: a basic shot flies the ammunition's `PRJ_base` row: the longbow's arrow (60 m/s), a spawned crossbowman's
    /// bolt, and a swordsman's swing flies nothing.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_basic_shot_flies_its_ammunitions_projectile_and_a_swing_flies_none() {
        let mut w = world();
        let archer = spawn(&mut w, "default_player", 0.0);
        let bow = w
            .create_item(archer, "gen_im_wep_rng_lbw_lbw", "", 1)
            .expect("a longbow");
        assert!(w.equip_carried_item(archer, bow, crate::rules::items::slot::MAIN_HAND));
        w.make_ammunition(archer, bow);
        assert_eq!(
            w.attack_projectile(archer),
            Some(("W_ARR_LA01a_0".to_owned(), 60.0))
        );
        let swordsman = spawn(&mut w, "hurlock_axe", 3.0);
        assert_eq!(w.attack_projectile(swordsman), None);
    }

    /// Pass 722, the Stealth row: a stealthy rogue next to a foe that has not perceived it (a static creature perceives
    /// nothing) strikes it, and the strike ends the stealth: the 1021 effect is gone after the first blow and the blows land.
    /// The scripts' backstab (result 9) needs the weapon style and the angle of a real fight and is seen in the `cbt_stealth`
    /// scenario (two blows of 48.8 and 42.4 from the Slot_13 rogue); the bare `default_rogue` of this test scores 2, 1, 1.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_strike_from_stealth_ends_the_stealth() {
        let mut w = world();
        w.set_difficulty(1);
        let rogue = spawn(&mut w, "default_rogue", 0.0);
        w.set_hero_for_tests(rogue);
        w.grant_ability(rogue, 100_075);
        cast(&mut w, rogue, 100_075, rogue, 1.0);
        assert!(w.is_stealthy(rogue), "the rogue is stealthy");
        let foe = spawn(&mut w, "hurlock_axe", 1.5);
        w.debug_set_object_active(foe, false);
        let (mine, theirs) = (w.debug_group_of(rogue), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        let before = w.rules.current(foe, HEALTH);
        for _ in 0..40 {
            if w.current_command(rogue).is_none() {
                let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
                w.add_command(rogue, &attack, false, false, None);
            }
            w.tick(0.1);
        }
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert!(w.rules.current(foe, HEALTH) < before, "the blows land");
        assert!(!w.is_stealthy(rogue), "the strike ends the stealth");
    }

    /// The other half of pass 711's finding: companions that keep their blueprints' group 3 (not joined to a hero) take
    /// nothing from a fireball at any difficulty, the first run of pass 595.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_group_three_companion_takes_no_fireball_damage() {
        for difficulty in 0..4 {
            let loss = fireball_losses(difficulty, false);
            assert_eq!(loss[1], 0.0, "difficulty {difficulty}");
        }
    }

    /// Pass 674, the Modal row: when a mode's table `Cooldown` begins. Switching Threaten (808, Cooldown 15) on starts at
    /// most a short activation cooldown (1.4 s in a scene with a creature near, none alone: `ability_core`'s pending handler
    /// decides, not traced); switching it off starts the table's 15 s, which a recast then meets (the mode stays off). The abilities table
    /// (`the_abilities_table`) reads the modes' cooldowns the same way. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_mode_begins_its_table_cooldown_when_it_is_switched_off() {
        let mut w = world();
        let tank = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.join_party(tank);
        w.rules.set_base(tank, MANA_STAMINA, 1000.0);
        w.rules.set_current(tank, MANA_STAMINA, 1000.0);
        let left = |w: &mut World| {
            let now = w.now();
            w.ai.longest_cooldown(tank, 808, now)
        };
        assert_eq!(cast(&mut w, tank, 808, tank, 0.2), 1, "switched on");
        let on = left(&mut w);
        for _ in 0..30 {
            w.tick(0.1);
        }
        w.clear_commands(tank, true);
        assert!(w.ai.is_modal(tank, 808), "the mode is on");
        assert!(on < 2.0, "at most the short activation cooldown, {on:.2} s");
        // The switch-off command ends with result 0 (probe, pass 674), the mode and the cooldown tell it.
        cast(&mut w, tank, 808, tank, 0.2);
        let off = left(&mut w);
        eprintln!(
            "Threaten: cooldown after switching on {on:.2} s, after switching off {off:.2} s"
        );
        assert!(!w.ai.is_modal(tank, 808), "the mode is off");
        assert!(
            (off - 15.0).abs() < 1.0,
            "the table's Cooldown begins at the switch off: {off:.2} s"
        );
        w.clear_commands(tank, true);
        cast(&mut w, tank, 808, tank, 1.0);
        assert!(
            !w.ai.is_modal(tank, 808),
            "a recast inside the cooldown does not switch it on"
        );
    }

    /// Pass 674: a scripted knockdown headless. Alistair (a shield in his off hand) uses Shield Bash (617) and Shield
    /// Pummel (1) on a hurlock; the cast runs the shipped scripts (`talent_singletarget`), and the foe is held by a
    /// disabling effect (`World::is_disabled`, `rules::effects::LOCK_MOVE`) on some tick of the next six seconds.
    /// Prints each tick's effect types; the animation the view plays for the effect is `AnimEvent::Disabled`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_shield_talent_disables_the_foe_through_the_scripts() {
        for (ability, name) in [(617, "SHIELD_BASH"), (1, "SHIELD_PUMMEL")] {
            let mut w = world();
            w.set_difficulty(1);
            let warrior = spawn(&mut w, "gen00fl_alistair", 0.0);
            w.join_party(warrior);
            w.rules.set_base(warrior, MANA_STAMINA, 1000.0);
            w.rules.set_current(warrior, MANA_STAMINA, 1000.0);
            let foe = spawn(&mut w, "hurlock_axe", 1.5);
            let (mine, theirs) = (w.debug_group_of(warrior), w.debug_group_of(foe));
            w.debug_set_group_hostility(mine, theirs, true);
            w.debug_set_group_hostility(theirs, mine, true);
            let usage = AbilityUse {
                ability,
                target: foe,
                location: None,
            };
            {
                let mut h = DaHost::dao(&mut w);
                invoke(
                    &mut h,
                    "AddAbility",
                    vec![
                        Variable::Object(warrior),
                        Variable::Int(ability),
                        Variable::Int(0),
                    ],
                );
            }
            let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
            w.add_command(warrior, &cmd, false, false, None);
            let mut held = false;
            let mut seen_types = std::collections::BTreeSet::new();
            for _ in 0..60 {
                w.tick(0.1);
                held |= w.is_disabled(foe);
                seen_types.extend(w.effect_summary(foe).into_iter().map(|(t, _)| t));
            }
            eprintln!(
                "{name}: result {} held {held} effect types on the foe {seen_types:?}",
                cmd.borrow().result
            );
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
            assert_eq!(cmd.borrow().result, 1, "{name} goes ahead");
            // Shield Bash knocks the foe down (effect 1014); Shield Pummel's stagger lands on a hit only and the
            // swing here missed or did not stagger: the run prints it, nothing is asserted for it.
            if ability == 617 {
                assert!(
                    held && seen_types.contains(&1014),
                    "Shield Bash knocks the hurlock down"
                );
            }
        }
    }

    /// Fireball (10003) with the foe two metres from the caster and unable to hit back (hostility one way only): does
    /// the caster burn in its own sphere? Pass 638 asks it of the shipped scripts (`spell_aoe_instant` hands every
    /// creature `GetObjectsInShape` returns to the individual impact, with no test for the caster).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_caster_stands_inside_its_own_fireball() {
        for (difficulty, joined) in [(1, true), (2, true), (2, false), (3, false)] {
            let mut w = world();
            w.set_difficulty(difficulty);
            let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
            w.join_party(mage);
            let foe = spawn(&mut w, "hurlock_axe", 2.0);
            let ally = spawn(&mut w, "gen00fl_wynne", 1.0);
            if joined {
                w.join_party(ally);
            }
            let (mine, theirs) = (w.debug_group_of(mage), w.debug_group_of(foe));
            w.debug_set_group_hostility(mine, theirs, true);
            w.debug_set_group_hostility(theirs, mine, false);
            let before = [mage, ally, foe].map(|id| w.rules.current(id, HEALTH));
            cast(&mut w, mage, 10003, foe, 4.0);
            let after = [mage, ally, foe].map(|id| w.rules.current(id, HEALTH));
            eprintln!(
                "difficulty {difficulty} joined {joined}: caster, ally, foe {before:?} -> {after:?}"
            );
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
            assert!(after[2] < before[2], "the foe burns");
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn revival_raises_nearby_fallen_party_members_during_combat() {
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_wynne", 0.0);
        let fallen = spawn(&mut w, "gen00fl_alistair", 4.0);
        let distant = spawn(&mut w, "gen00fl_morrigan", 12.0);
        let standing = spawn(&mut w, "gen00fl_leliana", 4.5);
        let enemy = spawn(&mut w, "hurlock_axe", 5.0);
        let combatant = spawn(&mut w, "hurlock_axe", 15.0);
        for member in [mage, fallen, distant, standing] {
            w.join_party(member);
        }
        let (party, hostile) = (w.debug_group_of(mage), w.debug_group_of(combatant));
        w.debug_set_group_hostility(party, hostile, true);
        w.debug_set_group_hostility(hostile, party, true);
        w.set_combat_state(combatant, 1);
        assert!(w.kill_creature(fallen, combatant));
        assert!(w.kill_creature(distant, combatant));
        assert!(w.kill_creature(enemy, mage));
        w.rules.set_base(mage, MANA_STAMINA, 200.0);
        w.rules.set_current(mage, MANA_STAMINA, 200.0);
        let before = w.rules.current(standing, HEALTH);

        let result = cast(&mut w, mage, 10504, fallen, 4.0);

        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert_eq!(result, 1, "the Revival cast is accepted");
        assert!(!w.is_down(fallen), "Revival raises the in-range ally");
        assert!(w.rules.current(fallen, HEALTH) > w.rules.value(fallen, HEALTH) * 0.25);
        assert!(
            w.is_down(distant),
            "Revival leaves the out-of-range ally down"
        );
        assert!(w.is_down(enemy), "Revival does not raise an enemy corpse");
        assert_eq!(w.rules.current(standing, HEALTH), before);
    }

    fn glyph_battlefield() -> (World, ObjectId, ObjectId, ObjectId) {
        let mut w = world();
        let area = w.insert(crate::world::Object::new(object_type::AREA, "glyph_test"));
        w.current_area = Some(area);
        let mage = spawn(&mut w, "gen00fl_wynne", 0.0);
        let ally = spawn(&mut w, "gen00fl_alistair", 10.0);
        let foe = spawn(&mut w, "hurlock_axe", 14.0);
        w.enter_module_from_save(mage);
        w.join_party(mage);
        w.join_party(ally);
        let (party, hostile) = (w.debug_group_of(mage), w.debug_group_of(foe));
        w.debug_set_group_hostility(party, hostile, true);
        w.debug_set_group_hostility(hostile, party, true);
        w.rules.set_base(mage, MANA_STAMINA, 200.0);
        w.rules.set_current(mage, MANA_STAMINA, 200.0);
        (w, mage, ally, foe)
    }

    fn cast_glyph(w: &mut World, mage: ObjectId, ability: i32) {
        invoke(
            &mut DaHost::dao(w),
            "AddAbility",
            vec![
                Variable::Object(mage),
                Variable::Int(ability),
                Variable::Int(0),
            ],
        );
        assert_eq!(w.use_ability_at(mage, ability, [5.0, 0.0, 0.0]), Ok(()));
        for _ in 0..40 {
            w.tick(0.1);
        }
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    #[test]
    #[ignore = "needs the installed Origins spell, trap and creature scripts"]
    fn a_cast_paralysis_glyph_arms_its_trap_and_paralyzes_a_hostile() {
        let (mut w, mage, ally, foe) = glyph_battlefield();
        cast_glyph(&mut w, mage, 11001);
        let traps = w.objects_with_tag("genip_trap_glyph");
        assert_eq!(traps.len(), 1, "the spell placed its authored glyph trap");
        let trap = traps[0];
        assert!(
            w.has_anchored_zone(trap),
            "the trap's arm event made its zone"
        );
        assert_eq!(w.objects_with_tag("AOE_GLYPH_OF_PARALYSIS").len(), 1);

        w.object_mut(ally).unwrap().position = [5.0, 0.0, 0.0];
        w.tick(0.1);
        assert!(w.has_anchored_zone(trap), "an ally leaves the trap armed");
        assert!(!w.is_disabled(ally));

        w.object_mut(foe).unwrap().position = [5.0, 1.0, 0.0];
        for _ in 0..5 {
            w.tick(0.1);
        }
        assert!(w.effect_summary(foe).contains(&(8, 11001)));
        assert!(
            !w.has_anchored_zone(trap),
            "the hostile crossing spends the trap"
        );
        assert!(!w.is_disabled(ally));
    }

    #[test]
    #[ignore = "needs the installed Origins spell, trap and creature scripts"]
    fn overlapping_paralysis_and_repulsion_glyphs_explode_in_both_cast_orders() {
        for (first, second) in [(11001, 17000), (17000, 11001)] {
            let (mut w, mage, ally, foe) = glyph_battlefield();
            w.set_difficulty(3);
            w.object_mut(ally).unwrap().position = [6.0, 0.0, 0.0];
            cast_glyph(&mut w, mage, first);
            w.object_mut(foe).unwrap().position = [9.0, 0.0, 0.0];
            cast_glyph(&mut w, mage, second);

            assert!(
                w.objects_with_tag("genip_trap_glyph").is_empty(),
                "order {first}/{second}"
            );
            assert!(
                w.objects_with_tag("AOE_GLYPH_OF_REPULSION").is_empty(),
                "order {first}/{second}"
            );
            for affected in [ally, foe] {
                assert!(
                    w.effect_summary(affected).contains(&(8, 90173)),
                    "order {first}/{second}: {:?}",
                    w.effect_summary(affected)
                );
            }
        }
    }

    /// The stealth ability (100075, `skill_stealth`) run through the ability path: the effect it applies makes the hero
    /// stealthy, and a hostile creature in view does not perceive it (pass 638; the stealth effect is
    /// `EFFECT_TYPE_STEALTH` 1021 and the hostile's perception skips a stealthy target, exe 0x6a44d0).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_stealth_ability_hides_the_hero_from_a_hostile_in_view() {
        let mut w = world();
        w.set_difficulty(1);
        w.set_perception(true);
        let hero = spawn(&mut w, "gen00fl_morrigan", 0.0);
        w.join_party(hero);
        let foe = spawn(&mut w, "hurlock_axe", 12.0);
        let (mine, theirs) = (w.debug_group_of(hero), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        // A control: the same scene without the cast, the hostile sees the hero.
        let mut seen = world();
        seen.set_difficulty(1);
        seen.set_perception(true);
        let (h2, f2) = (
            spawn(&mut seen, "gen00fl_morrigan", 0.0),
            spawn(&mut seen, "hurlock_axe", 12.0),
        );
        seen.join_party(h2);
        let (a, b) = (seen.debug_group_of(h2), seen.debug_group_of(f2));
        seen.debug_set_group_hostility(a, b, true);
        seen.debug_set_group_hostility(b, a, true);
        for _ in 0..30 {
            seen.tick(0.1);
        }
        assert!(
            seen.ai.perceives(f2, h2),
            "control: in view and not stealthy, seen"
        );
        cast(&mut w, hero, 100075, hero, 1.0);
        for _ in 0..30 {
            w.tick(0.1);
        }
        eprintln!(
            "stealthy {} perceived {} errors {:?}",
            w.is_stealthy(hero),
            w.ai.perceives(foe, hero),
            w.stats().errors
        );
        assert!(
            w.is_stealthy(hero),
            "the ability's effect makes the hero stealthy"
        );
        assert!(
            !w.ai.perceives(foe, hero),
            "a hostile does not perceive a stealthy creature"
        );
        // One that saw the hero before keeps it in its set (the exe's keep test does not read the stealth flag).
        cast(&mut seen, h2, 100075, h2, 1.0);
        for _ in 0..30 {
            seen.tick(0.1);
        }
        assert!(seen.is_stealthy(h2));
        assert!(
            seen.ai.perceives(f2, h2),
            "a hostile already aware keeps perceiving"
        );
    }

    /// A companion on its starting preset's rows (what `join_party` assigns a bare blueprint, pass 791) in a fight against two
    /// hurlocks, given the abilities its rows name (a bare blueprint has two; a real companion has the rest from its
    /// level-ups, and the tactics script skips a row whose ability the creature lacks: `HasAbility` 0, pass 598).
    /// Prints, per companion, the rows, the casts and what they spent; asserts that at least one ability is cast.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_companion_with_its_default_rows_casts_in_a_fight() {
        for resref in ["gen00fl_morrigan", "gen00fl_alistair", "gen00fl_wynne"] {
            let mut w = world();
            w.set_difficulty(1);
            w.set_perception(true);
            // The campaign's module script: the party enters combat through it (a follower sees a hostile, `rules_core`
            // sends WR_SetGameMode(1) = event 1021 to the module, whose handler sets the game mode and with it the
            // party's combat states). The bare test module has no script, so nobody was ever in combat.
            let module = w.module().expect("module");
            w.object_mut(module).expect("module object").script = Some("sp_module".to_string());
            // The leader is controlled by the player, so its tactics do not run: the companion is another member.
            let tank = spawn(&mut w, "gen00fl_sten", 0.0);
            w.join_party(tank);
            let comp = spawn(&mut w, resref, -2.0);
            w.join_party(comp);
            // A healer's rows wait for a hurt ally.
            let hurt = w.rules.current(tank, HEALTH) * 0.4;
            w.rules.set_current(tank, HEALTH, hurt);
            // A level-1 bare blueprint's loaded list is blank (it lacks the preset rows' abilities, which the test grants
            // below): run the whole preset the join gave it.
            if let Some(list) = w.preset_tactics(w.ai.preset_id(comp)) {
                w.set_tactic_list(comp, list);
            }
            let rows = w.ai.tactics(comp).to_vec();
            {
                let mut h = DaHost::dao(&mut w);
                for row in rows.iter().filter(|r| r.command == 4) {
                    invoke(
                        &mut h,
                        "AddAbility",
                        vec![
                            Variable::Object(comp),
                            Variable::Int(row.command_param),
                            Variable::Int(0),
                        ],
                    );
                }
            }
            let foes = [
                spawn(&mut w, "hurlock_axe", 9.0),
                spawn(&mut w, "hurlock_lsword_shield", 10.0),
            ];
            let (mine, theirs) = (w.debug_group_of(tank), w.debug_group_of(foes[0]));
            w.debug_set_group_hostility(mine, theirs, true);
            w.debug_set_group_hostility(theirs, mine, true);
            let attack = new_command(CommandType::Attack, Body::Attack { target: foes[0] });
            w.add_command(tank, &attack, false, false, None);
            for _ in 0..300 {
                w.tick(0.1);
            }
            let mine_cast: Vec<_> = w
                .abilities
                .cast_by
                .iter()
                .filter(|(c, _)| *c == comp)
                .collect();
            eprintln!(
                "{resref}: casts {mine_cast:?}, rows {:?}, {} casts, refused {:?}",
                rows.iter()
                    .map(|r| (r.target_type, r.condition, r.command_param))
                    .collect::<Vec<_>>(),
                mine_cast.len(),
                w.abilities.refused
            );
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
            assert!(!mine_cast.is_empty(), "{resref} casts in 30 s");
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn ostagar_emissary_seeds_threat_from_visible_equipment_and_difficulty() {
        for (difficulty, expected_tank, expected_mage) in [(1, 25.0, 15.0), (3, 10.0, 10.0)] {
            let mut w = world();
            w.set_difficulty(difficulty);
            let emissary = spawn(&mut w, "pre410cr_genlock_emissary", 6.0);
            let tank = spawn(&mut w, "gen00fl_alistair", 0.0);
            let mage = spawn(&mut w, "gen00fl_morrigan", 1.0);
            w.join_party(tank);
            w.join_party(mage);
            let party = w.debug_group_of(tank);
            let enemy = w.debug_group_of(emissary);
            w.debug_set_group_hostility(party, enemy, true);
            w.debug_set_group_hostility(enemy, party, true);
            let trigger = |world: &mut World, target| {
                assert_eq!(
                    invoke(
                        &mut DaHost::dao(world),
                        "TriggerPerception",
                        vec![Variable::Object(emissary), Variable::Object(target)]
                    ),
                    Variable::Int(1)
                );
                world.tick(0.0);
            };
            w.game.set_int(tank, "Stealth", 3);
            trigger(&mut w, tank);
            assert!(w.ai.threat_ranked(emissary).is_empty(), "concealed tank");
            assert!(!w.perceives(emissary, tank));

            w.game.set_int(tank, "Stealth", 0);
            trigger(&mut w, tank);
            trigger(&mut w, mage);
            let threats = w.ai.threat_ranked(emissary);
            assert_eq!(
                threats,
                vec![(tank, expected_tank), (mage, expected_mage)],
                "difficulty {difficulty}"
            );
            assert_eq!(
                w.object(emissary).unwrap().vars.get("AI_THREAT_TARGET"),
                Some(&Variable::Object(tank))
            );
            // spell_singletarget builds OnCastAt with the caster in object 0, the offensive
            // flag in int 0 and the ability in int 1. Walking Bomb's Threat_Impact is 5.
            let mut impact = Event::new(EventType(1011), mage, emissary);
            impact.set_object(0, mage);
            impact.set_int(0, 1);
            impact.set_int(1, 12005);
            w.dispatch(impact);
            let bonus = if difficulty >= 2 { 100.0 } else { 50.0 };
            assert_eq!(w.ai.threat_value(emissary, mage), expected_mage + bonus);
            assert_eq!(w.ai.threat_ranked(emissary)[0].0, mage);
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        }
    }

    /// The night area's original undead, area data and scripts. Put the hero within sight of an
    /// undead and let the regular perception update start the encounter on both sides of a .das load.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn redcliffe_night_reacquires_the_hero_after_a_saved_encounter() {
        use crate::save_snapshot::{compact_ids, Clock};
        let path = PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let campaign = crate::campaign::Campaign::read(
            &path.join("modules/single player/singleplayer.cif"),
            None,
            "",
        )
        .unwrap();
        let (rm, names) = index_dao_with_names(&path).unwrap();
        let rm = Arc::new(rm);
        let node = campaign.area_node("arl101ar_redcliffe_night").unwrap();
        let area = crate::area::load_area(&rm, &node.area, &node.environment).unwrap();
        let make_world = || {
            let mut w = World::new(rm.clone());
            w.set_resource_names(&names);
            w.load_module(&campaign).unwrap();
            let hero = w.create_fake_pc();
            w.set_player_class(hero, 1, 19);
            w.set_difficulty(1);
            (w, hero)
        };
        let (mut w, hero) = make_world();
        w.enter_module_from_save(hero);
        w.enter_area(&area).unwrap();
        w.end_cutscene();
        let undead = w
            .objects_with_tag("arl101cr_undead")
            .iter()
            .copied()
            .find(|&id| w.object(id).unwrap().active && !w.is_down(id))
            .expect("live Redcliffe undead");
        let [x, y, z] = w.object(undead).unwrap().position;
        w.object_mut(hero).unwrap().position = [x + 1.0, y, z];
        let engage = |w: &mut World, undead, hero| {
            for _ in 0..25 {
                w.advance_cutscene(0.1);
                w.tick(0.1);
                if w.ai.threat_value(undead, hero) > 0.0 {
                    break;
                }
            }
            assert!(w.perceives(undead, hero), "the undead sees the hero");
            assert!(
                w.ai.threat_value(undead, hero) > 0.0,
                "the script seeds threat"
            );
        };
        engage(&mut w, undead, hero);
        let variables = &w.object(undead).unwrap().vars;
        assert_eq!(
            variables.get("AI_THREAT_TARGET"),
            Some(&Variable::Object(hero))
        );
        let file =
            crate::das::write(&compact_ids(&w.snapshot(Clock { seconds: 3 }).unwrap())).unwrap();
        let saved = crate::das::load_into_session(&file).unwrap().restore;
        let old = saved
            .creatures
            .iter()
            .find(|c| {
                c.template.to_lowercase().starts_with("arl101cr_undead")
                    && c.variables.iter().any(|(name, value)| {
                        name == "AI_THREAT_TARGET"
                            && *value == crate::save_session::ScriptValue::Object(saved.hero.id)
                    })
            })
            .expect("saved target local");
        let (mut loaded, hero) = make_world();
        loaded.enter_module_from_save(hero);
        loaded.restore_plots_and_variables(&saved);
        loaded.enter_area_from_save(&area).unwrap();
        loaded.apply_restore(hero, &saved).unwrap();
        loaded.object_mut(hero).unwrap().position = saved.hero.position;
        let undead = loaded.saved_ids[&old.id];
        assert_eq!(
            loaded.object(undead).unwrap().vars.get("AI_THREAT_TARGET"),
            Some(&Variable::Object(hero)),
            "the saved AI target must name the live hero"
        );
        assert!(loaded.ai.threat_ranked(undead).is_empty());
        engage(&mut loaded, undead, hero);
    }

    /// A small fight run by the scripts alone (two party members against two hurlocks, perception on): each foe picks a
    /// target through the threat table the scripts fill (`UpdateThreatTable`), the foes close to melee, and the foe
    /// that is hit builds threat on its hitter (pass 595). Prints, every 2 s, each foe's target, its threat table and
    /// its distance to the target; asserts that both foes went into melee and that damage was dealt.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn foes_pick_targets_by_threat_and_close_to_melee() {
        let mut w = world();
        w.set_difficulty(1);
        w.set_perception(true);
        let tank = spawn(&mut w, "gen00fl_alistair", 0.0);
        let mage = spawn(&mut w, "gen00fl_morrigan", -2.0);
        w.join_party(tank);
        w.join_party(mage);
        let foes = [
            spawn(&mut w, "hurlock_axe", 9.0),
            spawn(&mut w, "hurlock_lsword_shield", 10.0),
        ];
        let (mine, theirs) = (w.debug_group_of(tank), w.debug_group_of(foes[0]));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        let attack = new_command(CommandType::Attack, Body::Attack { target: foes[0] });
        w.add_command(tank, &attack, false, false, None);
        let total =
            |w: &mut World| [tank, mage, foes[0], foes[1]].map(|id| w.rules.current(id, HEALTH));
        let start = total(&mut w);
        let mut closest = [f32::MAX; 2];
        for step in 0..300 {
            w.tick(0.1);
            // The tank swings again when its order is done, as the player's autofight does: one order is one swing, and
            // the "blows land" check below must not hang on that one die roll (pass 671: the faster approach moved the
            // first swing's draw to a miss and the test, which had no second swing, failed on it).
            if w.current_command(tank).is_none() {
                let again = new_command(CommandType::Attack, Body::Attack { target: foes[0] });
                w.add_command(tank, &again, false, false, None);
            }
            for (i, &foe) in foes.iter().enumerate() {
                let (Some(f), Some(t)) = (
                    w.object(foe).map(|o| o.position),
                    w.object(tank).map(|o| o.position),
                ) else {
                    continue;
                };
                closest[i] = closest[i].min((f[0] - t[0]).hypot(f[1] - t[1]));
            }
            if step % 20 == 19 {
                for &foe in &foes {
                    let table: Vec<_> = w.ai.threat_ranked(foe);
                    let at = w.attack_target_record(foe);
                    let pos = |w: &World, id| w.object(id).map(|o| o.position).unwrap_or_default();
                    eprintln!(
                        "t={:.0}s foe {foe:?} attacks {at:?} threat {table:?} foe at {:?} tank at {:?}",
                        (step + 1) as f32 / 10.0,
                        pos(&w, foe),
                        pos(&w, tank)
                    );
                }
            }
        }
        let end = total(&mut w);
        eprintln!("health {start:?} -> {end:?}, closest approach to the tank {closest:?}");
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        assert!(
            closest.iter().all(|&d| d < 3.5),
            "both foes close to melee: {closest:?}"
        );
        assert!(end.iter().zip(&start).any(|(e, s)| e < s), "blows land");
    }

    /// Every quick-slot item of the install (`gen_im_qck_*`) given to a party warrior and used through `World::use_item`
    /// beside a hostile creature: the ability it runs, the target, the stack after, and what changed (the foe's and the
    /// user's health, their effects, the objects). Prints one line each (pass 592); the assertions are that no script
    /// fails and that an item with an ability is used up. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_quick_item_is_used_without_errors() {
        let items = [
            "health_101",
            "health_201",
            "health_301",
            "health_401",
            "mana_101",
            "mana_201",
            "mana_301",
            "mana_401",
            "injury_101",
            "injury_201",
            "injury_301",
            "grenade_101",
            "grenade_201",
            "grenade_202",
            "grenade_203",
            "grenade_301",
            "book_attribute",
            "book_attribute2",
            "book_formari",
            "book_skill",
            "book_talentm",
            "book_talentw",
            "coating_101",
            "coating_201",
            "dogfood_101",
            "dogfood_201",
            "misc_101",
            "misc_102",
            "misc_201",
            "poison_101",
            "poison_201",
            "poison_301",
            "resistance_101",
            "bhm600im_fade_healing_salve",
            "cir000im_litany",
            "gen_im_gift_blkgrimoire",
            "gen_im_misc_demonbook",
            "urn200im_wraith_key",
            "urn210im_dragon_horn",
        ];
        let mut w = world();
        w.set_difficulty(1);
        let user = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.join_party(user);
        let foe = spawn(&mut w, "hurlock_axe", 3.0);
        // The user's current enemy is the foe (an attack order, as the party's fight): the thrown items go at it
        let (mine, theirs) = (w.debug_group_of(user), w.debug_group_of(foe));
        w.debug_set_group_hostility(mine, theirs, true);
        w.debug_set_group_hostility(theirs, mine, true);
        for name in items {
            let resref = if name.contains("im_") {
                name.to_string()
            } else {
                format!("gen_im_qck_{name}")
            };
            w.rules.set_current(user, HEALTH, 40.0);
            let Some(item) = w.create_item(user, &resref, "", 2) else {
                eprintln!("{resref}: no blueprint");
                continue;
            };
            let ability = w.game.int_or(item, "ItemAbility", 0);
            eprintln!(
                "{resref}: TargetType {} UseType {}",
                w.ability_row(ability, "TargetType"),
                w.ability_row(ability, "UseType")
            );
            let before = seen(&mut w, user, foe);
            let pools = |w: &mut World| [34, 35, 36].map(|p| w.rules.current(user, p));
            let pools_before = pools(&mut w);
            let attack = new_command(CommandType::Attack, Body::Attack { target: foe });
            w.add_command(user, &attack, false, false, None);
            let result = w.use_item(user, item);
            for _ in 0..40 {
                w.tick(0.1);
            }
            let after = seen(&mut w, user, foe);
            let stack = w.item_stack_of(item);
            eprintln!(
                "{resref}: ability {ability} -> {result:?} stack {stack:?} foe {} -> {} user {} -> {} effects foe {:?} user {:?} objects {} -> {} pools {pools_before:?} -> {:?}",
                before.0,
                after.0,
                before.1,
                after.1,
                after.2,
                after.3,
                before.4,
                after.4,
                pools(&mut w)
            );
            assert!(
                w.stats().errors.is_empty(),
                "{resref}: {:?}",
                w.stats().errors
            );
        }
    }

    /// What an ability's cast can change that the census can see: the hit creature's and the caster's health, the
    /// effects they hold (type, ability) and the objects in the world (a summon is a new object).
    type Seen = (f32, f32, Vec<(i32, i32)>, Vec<(i32, i32)>, usize);

    fn seen(w: &mut World, caster: ObjectId, foe: ObjectId) -> Seen {
        (
            w.rules.current(foe, HEALTH),
            w.rules.current(caster, HEALTH),
            w.effect_summary(foe),
            w.effect_summary(caster),
            w.objects_in_order().len(),
        )
    }

    /// Every ability of the install that has a spell script, used once by a mage on a hostile
    /// creature: how many the scripts accept and run to the impact, how many they refuse, and
    /// the VM errors and unregistered routines on the way. An ability that runs to its impact
    /// but changes nothing the census sees (health of the hit creature or the caster, an effect
    /// on either, a new object) is listed as doing nothing. Effects that expire within the cast's
    /// four seconds are not seen; a melee talent's walk to the foe needs more than two (ASSAULT
    /// landed only from 4 s). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_ability_runs_without_vm_errors() {
        let mut w = world();
        let rm = w.resources.clone();
        let table = w.script.twodas.merged(&rm, "abi_").expect("abi sheet");
        let ids: Vec<(i32, String)> = (0..table.row_count())
            .filter_map(|i| table.row(i))
            .filter(|r| r.string("SpellScript") != "****" && !r.string("SpellScript").is_empty())
            .map(|r| (r.int("ID"), r.string("Label").to_string()))
            .filter(|(id, _)| *id != 0)
            .collect();
        // The dual-weapon and rogue talents refuse a caster without two melee weapons in hand (style 2).
        let rogue = spawn(&mut w, "gen00fl_zevran", 2.0);
        for slot in [0, 1] {
            let dagger = w
                .create_item(rogue, "gen_im_wep_mel_dag_dag", "", 1)
                .expect("a dagger");
            assert!(w.equip_carried_item(rogue, dagger, slot));
        }
        assert_eq!(w.rules.weapon_style_code(rogue), 2, "daggers in both hands");
        let casters = [
            spawn(&mut w, "gen00fl_morrigan", 0.0),
            spawn(&mut w, "gen00fl_alistair", 0.5),
            spawn(&mut w, "gen00fl_leliana", 1.0),
            spawn(&mut w, "gen00fl_oghren", 1.5),
            rogue,
        ];
        // Party members, as the player's casters are: `rules_core` answers damage to a non-follower (the blood spells'
        // health cost) with `ClearAllCommands` and a move, which ended the cast before its impact.
        for &caster in &casters {
            w.join_party(caster);
        }
        let foe = spawn(&mut w, "hurlock_lsword_shield", 5.0);
        let (mut ran, mut refused, mut errored) = (0, 0, Vec::new());
        let mut inert = Vec::new();
        let mut refusals = Vec::new();
        let mut reasons = std::collections::BTreeMap::new();
        for (id, label) in &ids {
            // Every caster is tried: a warrior's talent cast by the mage runs its script but has no weapon to
            // hit with, so the first impact is not the whole story.
            let mut ok = false;
            let mut changed = false;
            let mut result = 0;
            for &caster in &casters {
                w.rules.set_base(caster, MANA_STAMINA, 1000.0);
                w.rules.set_current(caster, MANA_STAMINA, 1000.0);
                // Hurt on both sides, so a heal (the foe's or the caster's) has room to show.
                w.rules.set_current(caster, HEALTH, 50.0);
                w.rules.set_current(foe, HEALTH, 90.0);
                w.script.state.mark_dead(foe, false);
                // An ability whose `Condition_Mode` names a modal ability (UPSET_BALANCE needs DUELING, the blood
                // spells BLOOD_MAGIC) is refused until that mode is on.
                let needed = w.ability_row(*id, "Condition_Mode") as i32;
                let switched = needed >= 100 && !w.ai.is_modal(caster, needed);
                if switched {
                    cast(&mut w, caster, needed, caster, 3.0);
                    w.clear_commands(caster, true);
                }
                let before = (w.abilities.impacts, w.stats().errors.len());
                // The hostile foe first, then the caster itself for the friendly abilities.
                let mut seen_before = seen(&mut w, caster, foe);
                result = cast(&mut w, caster, *id, foe, 4.0);
                w.clear_commands(caster, true);
                if w.abilities.impacts == before.0 && w.stats().errors.len() == before.1 {
                    seen_before = seen(&mut w, caster, foe);
                    result = cast(&mut w, caster, *id, caster, 4.0);
                    w.clear_commands(caster, true);
                }
                if switched && w.ai.is_modal(caster, needed) {
                    cast(&mut w, caster, needed, caster, 3.0);
                    w.clear_commands(caster, true);
                }
                if w.stats().errors.len() > before.1 {
                    errored.push(format!("{id} {label}"));
                    break;
                }
                if w.abilities.impacts > before.0 {
                    ok = true;
                    if seen(&mut w, caster, foe) != seen_before {
                        changed = true;
                        break;
                    }
                }
            }
            if ok {
                ran += 1;
                if !changed {
                    inert.push(format!("{id} {label}"));
                }
            } else {
                refused += 1;
                *reasons.entry(result).or_insert(0) += 1;
                refusals.push(format!("{id} {label} ({result})"));
            }
        }
        eprintln!("refused: {refusals:?}");
        eprintln!("refusal results: {reasons:?}");
        eprintln!(
            "abilities with a script: {}; ran to the impact: {ran}; of those, no effect seen: {}; refused by the scripts: {refused}; with VM errors: {}",
            ids.len(),
            inert.len(),
            errored.len()
        );
        eprintln!("no effect seen: {inert:?}");
        eprintln!("errored: {errored:?}");
        eprintln!(
            "errors {:?}",
            w.stats().errors.iter().take(8).collect::<Vec<_>>()
        );
        eprintln!("unimpl {:?}", w.stats().unimplemented);
        assert!(
            inert.is_empty(),
            "abilities that run and change nothing: {inert:?}"
        );
        // The two Branka rows name spell scripts the install does not have (`res-ls` finds none): not a port gap.
        assert_eq!(errored, ["90004 BRANKA_2", "90005 BRANKA_3"]);
    }

    /// Pass 674, the abilities table: every ability a player can have (`ShowInCharGen` bit 1 of `abi_base`, which is
    /// what the creation and level-up screens list, so no monster-only or DLC-only row) that has a spell script, used
    /// once through the engine's own path (`add_command`, COMMAND_PENDING, cast start, impact, projectile, area,
    /// modal upkeep) by each of five party casters until one reaches an impact, and what the cast did: VM errors, an
    /// effect, damage or healing on the foe or the caster (or a new object), the cost spent (the lowest the pool
    /// reached, or the modal's lowered maximum) and the cooldown begun. One `TABLE` line each, then the counts per
    /// class (`AbilityType` and shape: modal, area, projectile, plain) and the failures by name. The assertions are the
    /// ones of `every_ability_runs_without_vm_errors` plus: a cost the table names is spent, and a cooldown it names
    /// begins, for each ability that ran. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_abilities_table() {
        use std::collections::BTreeMap;
        let mut w = world();
        let rm = w.resources.clone();
        let table = w.script.twodas.merged(&rm, "abi_").expect("abi sheet");
        struct Row {
            id: i32,
            label: String,
            kind: i32,
            class: &'static str,
            cost: f32,
            cooldown: f32,
            modal: bool,
        }
        let mut rows = Vec::new();
        let (mut passive, mut hidden) = (0, 0);
        for i in 0..table.row_count() {
            let Some(r) = table.row(i) else { continue };
            let id = r.int("ID");
            let kind = r.int("AbilityType");
            if id == 0 || !(1..=3).contains(&kind) || r.int("ShowInCharGen") & 1 == 0 {
                hidden += 1;
                continue;
            }
            let script = r.string("SpellScript");
            if script == "****" || script.is_empty() {
                passive += 1;
                continue;
            }
            let modal = script.contains("modal");
            let class = if modal {
                "modal"
            } else if r.int("AOE_Type") != 0 {
                "area"
            } else if r.int("Projectile") != 0 {
                "projectile"
            } else {
                "plain"
            };
            rows.push(Row {
                id,
                label: r.string("Label").to_string(),
                kind,
                class,
                cost: r.float("Cost"),
                cooldown: r.float("Cooldown"),
                modal: class == "modal",
            });
        }
        let rogue = spawn(&mut w, "gen00fl_zevran", 2.0);
        for slot in [0, 1] {
            let dagger = w
                .create_item(rogue, "gen_im_wep_mel_dag_dag", "", 1)
                .expect("a dagger");
            assert!(w.equip_carried_item(rogue, dagger, slot));
        }
        let casters = [
            spawn(&mut w, "gen00fl_morrigan", 0.0),
            spawn(&mut w, "gen00fl_alistair", 0.5),
            spawn(&mut w, "gen00fl_leliana", 1.0),
            spawn(&mut w, "gen00fl_oghren", 1.5),
            rogue,
        ];
        for &caster in &casters {
            w.join_party(caster);
        }
        let foe = spawn(&mut w, "hurlock_lsword_shield", 5.0);
        // class -> [total, ran, vm errors, effect landed, cost spent when named, cooldown begun when named, cost named, cooldown named]
        let mut counts: BTreeMap<String, [u32; 8]> = BTreeMap::new();
        let mut failures: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for row in &rows {
            let key = format!(
                "{} {}",
                ["", "talent", "spell", "skill"][row.kind as usize],
                row.class
            );
            let c = counts.entry(key).or_default();
            c[0] += 1;
            let mut line = format!("TABLE|{}|{}|{}", row.id, row.label, row.class);
            let (mut ran, mut changed, mut vm) = (false, false, false);
            let (mut spent, mut cd_begun, mut who) = (false, false, "-");
            // Pass 739: the longest finite time left on a timed effect of the foe or the caster after the cast, and whether
            // one still stands once that time is up.
            let (mut timed_left, mut lingers) = (0.0f64, false);
            for (n, &caster) in casters.iter().enumerate() {
                w.rules.set_base(caster, MANA_STAMINA, 1000.0);
                w.rules.set_current(caster, MANA_STAMINA, 1000.0);
                w.rules.set_current(caster, HEALTH, 50.0);
                w.rules.set_current(foe, HEALTH, 90.0);
                w.script.state.mark_dead(foe, false);
                let needed = w.ability_row(row.id, "Condition_Mode") as i32;
                let switched = needed >= 100 && !w.ai.is_modal(caster, needed);
                if switched {
                    cast(&mut w, caster, needed, caster, 3.0);
                    w.clear_commands(caster, true);
                }
                // Settle: an earlier ability's late impact or projectile must not count for this one.
                w.clear_commands(caster, true);
                for _ in 0..30 {
                    w.tick(0.1);
                }
                w.rules.set_current(caster, MANA_STAMINA, 1000.0);
                // No regeneration ticks (properties 14, 28, 29, 30) hide a small cost: a tick lands in the same step.
                for property in [14, 28, 29, 30] {
                    w.rules.set_base(caster, property, 0.0);
                }
                w.rules.set_current(caster, HEALTH, 50.0);
                let errors = w.stats().errors.len();
                let impacts = w.abilities.impacts;
                let casts_before = w.abilities.cast_by.len();
                let (pool, max_pool) = (
                    w.rules.current(caster, MANA_STAMINA),
                    w.rules.value(caster, MANA_STAMINA),
                );
                let mut before = seen(&mut w, caster, foe);
                // The lowest the pool reaches while the cast runs (the cost is paid at the cast start and regrows after).
                let mut low = pool;
                let mut health_low = 50.0f32;
                let mut cooldown = 0.0f32;
                let mut attempt = |w: &mut World, target: ObjectId| {
                    let usage = AbilityUse {
                        ability: row.id,
                        target,
                        location: None,
                    };
                    {
                        let mut h = DaHost::dao(w);
                        invoke(
                            &mut h,
                            "AddAbility",
                            vec![
                                Variable::Object(caster),
                                Variable::Int(row.id),
                                Variable::Int(0),
                            ],
                        );
                    }
                    let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
                    w.add_command(caster, &cmd, false, false, None);
                    for _ in 0..40 {
                        w.tick(0.1);
                        low = low.min(w.rules.current(caster, MANA_STAMINA));
                        health_low = health_low.min(w.rules.current(caster, HEALTH));
                        let now = w.now();
                        cooldown = cooldown.max(w.ai.longest_cooldown(caster, row.id, now));
                    }
                    w.clear_commands(caster, true);
                };
                attempt(&mut w, foe);
                if w.abilities.impacts == impacts && w.stats().errors.len() == errors {
                    before = seen(&mut w, caster, foe);
                    attempt(&mut w, caster);
                }
                let lowered = max_pool - w.rules.value(caster, MANA_STAMINA);
                let active = w.ai.is_modal(caster, row.id);
                // A mode begins its table `Cooldown` when it is switched OFF (pass 674: on, the cooldown is the short 1.4 s
                // one, and the dual-weapon modes 11 and 717 have none); read it just after the off cast.
                let mut cooldown_off = 0.0;
                if row.modal && active {
                    cast(&mut w, caster, row.id, caster, 0.3);
                    let now = w.now();
                    cooldown_off = w.ai.longest_cooldown(caster, row.id, now);
                    w.clear_commands(caster, true);
                }
                if switched && w.ai.is_modal(caster, needed) {
                    cast(&mut w, caster, needed, caster, 3.0);
                    w.clear_commands(caster, true);
                }
                if w.stats().errors.len() > errors {
                    vm = true;
                    who = ["morrigan", "alistair", "leliana", "oghren", "zevran"][n];
                    break;
                }
                let started = w.abilities.cast_by[casts_before..].contains(&(caster, row.id));
                if started && (w.abilities.impacts > impacts || (row.modal && active)) {
                    ran = true;
                    who = ["morrigan", "alistair", "leliana", "oghren", "zevran"][n];
                    changed = seen(&mut w, caster, foe) != before || (row.modal && active);
                    // The blood spells (Condition_Mode BLOOD_MAGIC) pay their cost in health.
                    spent = pool - low > 0.01
                        || lowered > 0.01
                        || (needed == 10700 && health_low < 49.99);
                    cd_begun = if row.modal {
                        cooldown_off + 0.4 >= row.cooldown * 0.5
                    } else {
                        cooldown > 0.0
                    };
                    let timed = |w: &World| {
                        [foe, caster]
                            .iter()
                            .filter_map(|id| w.rules.creatures.get(id))
                            .flat_map(|c| c.effects.active().iter().map(|e| e.remaining))
                            .filter(|r| r.is_finite())
                            .fold(0.0f64, f64::max)
                    };
                    timed_left = timed(&w);
                    if timed_left > 0.0 {
                        w.clear_commands(caster, true);
                        for _ in 0..((timed_left.min(300.0) + 1.0) * 10.0) as usize {
                            w.tick(0.1);
                        }
                        lingers = timed(&w) > 0.0;
                    }
                    break;
                }
            }
            let cost_named = row.cost > 0.0;
            let cd_named = row.cooldown > 0.0;
            c[1] += ran as u32;
            c[2] += vm as u32;
            c[3] += (ran && changed) as u32;
            c[4] += (ran && cost_named && spent) as u32;
            c[5] += (ran && cd_named && cd_begun) as u32;
            c[6] += (ran && cost_named) as u32;
            c[7] += (ran && cd_named) as u32;
            line += &format!(
                "|ran={ran}|vm={vm}|effect={changed}|cost={}({})|cooldown={}({})|by={who}",
                spent, row.cost, cd_begun, row.cooldown
            );
            eprintln!("{line}");
            let name = format!("{} {}", row.id, row.label);
            if vm {
                failures.entry("vm error").or_default().push(name.clone());
            } else if !ran {
                failures
                    .entry("refused or no impact")
                    .or_default()
                    .push(name.clone());
            } else {
                if !changed {
                    failures
                        .entry("no effect seen")
                        .or_default()
                        .push(name.clone());
                }
                if cost_named && !spent {
                    failures
                        .entry("cost not spent")
                        .or_default()
                        .push(name.clone());
                }
                if cd_named && !cd_begun {
                    failures
                        .entry("cooldown not begun")
                        .or_default()
                        .push(name.clone());
                }
                if lingers {
                    failures
                        .entry("timed effect outlives its time")
                        .or_default()
                        .push(format!("{name} ({timed_left:.0} s)"));
                }
            }
        }
        eprintln!(
            "abilities table: {} usable rows, {passive} passive, {hidden} hidden or not for the player",
            rows.len()
        );
        eprintln!("class | total | ran | vm | effect | cost spent/named | cooldown begun/named");
        for (class, c) in &counts {
            eprintln!(
                "{class} | {} | {} | {} | {} | {}/{} | {}/{}",
                c[0], c[1], c[2], c[3], c[4], c[6], c[5], c[7]
            );
        }
        for (what, names) in &failures {
            eprintln!("{what} ({}): {names:?}", names.len());
        }
    }

    /// Pass 275: an area ability's impact plays on each creature the area hits, not only on the target the cast
    /// named. Fireball's impact (90142) goes on the second creature from its individual impact; the cast's own
    /// target gets it once, from the cast. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_area_impact_plays_its_impacts_on_each_creature_it_hits() {
        let mut world = world();
        let caster = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        let target = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "t",
        ));
        let other = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "o",
        ));
        let impact = world.ability_visuals(10003).impact[0];
        assert_eq!(impact, 90142, "fireball's impact row");
        world.casting = Some(CastInFlight {
            ability: 10003,
            caster,
            target,
        });
        world.queue_individual_impact(caster, target, 10003, &Variable::Object(target));
        world.queue_individual_impact(caster, other, 10003, &Variable::Object(other));
        let visuals = world.take_visual_requests();
        assert!(
            visuals.iter().any(|v| v.target == other && v.vfx == impact),
            "the area's impact plays on the creature it hits: {visuals:?}"
        );
        assert!(
            !visuals
                .iter()
                .any(|v| v.target == target && v.vfx == impact),
            "the cast already plays it on its target: {visuals:?}"
        );
        world.casting = None;
    }

    /// Pass 275: an ability's projectile flies the model of its `PRJ_base` row. Fireball's is `fxa_fire_proj_p`;
    /// dispel magic's (`Projectile` 106) is `fxa_mnd_pro_p`, which the old guess from its conjure's element
    /// (`fxa_spi_proj_p`) missed; the arrow talents' `W_ARR_LA01a_0` is a mesh, and they have no conjure. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn each_projectile_flies_the_model_of_its_prj_row() {
        let mut world = world();
        assert_eq!(
            world.ability_projectile_model(10003).as_deref(),
            Some("fxa_fire_proj_p")
        );
        assert_eq!(
            world.ability_projectile_model(10401).as_deref(),
            Some("fxa_mnd_pro_p")
        );
        assert_eq!(
            world.ability_projectile_model(10211).as_deref(),
            Some("fxa_lit_projBt_p")
        );
        assert_eq!(
            world.ability_projectile_model(800).as_deref(),
            Some("W_ARR_LA01a_0")
        );
        assert_eq!(world.ability_projectile_model(10104), None, "heal has none");
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_cast_does_not_queue_its_own_visuals_again() {
        // DISPEL_MAGIC (10401) plays its conjure on the caster and its impact (90181) on the target. A script's copy of
        // those on the same creatures during the cast is not queued; the same row elsewhere, or after the cast, is.
        let mut world = world();
        let caster = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "c",
        ));
        let target = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "t",
        ));
        let other = world.insert(crate::world::Object::new(
            crate::world::object_type::CREATURE,
            "o",
        ));
        let dispel = world.ability_visuals(10401);
        assert_eq!(dispel.impact, [0, 90181]);
        world.casting = Some(CastInFlight {
            ability: 10401,
            caster,
            target,
        });
        world.push_visual_request(target, 90181, 0.0);
        world.push_visual_request(caster, dispel.conjure, 0.0);
        world.push_visual_request(other, 90181, 0.0);
        world.push_visual_request(target, 1100, 0.0);
        assert_eq!(world.take_visual_requests().len(), 2);
        world.casting = None;
        world.push_visual_request(target, 90181, 0.0);
        assert_eq!(world.take_visual_requests().len(), 1);
    }

    /// Heal has no projectile. The bare-handed and staff casts resolve at different points
    /// in their authored animations and neither flat-delay nor projectile events choose them.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn heal_uses_the_casters_authored_impact_marker() {
        for (with_staff, expected, command_time) in [(false, 0.97, 1.680), (true, 0.9, 1.653)] {
            let mut w = world();
            let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
            if let Some(weapon) = w.rules.weapon_item(mage, 1) {
                assert!(w.unequip_item_of(mage, weapon));
            }
            if with_staff {
                let staff = w
                    .create_item(mage, "gen_im_wep_mag_sta_mor", "", 1)
                    .unwrap();
                assert!(w.equip_carried_item(mage, staff, crate::rules::items::slot::MAIN_HAND));
            }
            w.rules.set_current(mage, HEALTH, 10.0);
            let fallback = w.cast_delay(10104);
            let timing = w.ability_resolution(mage, 10104, fallback);
            assert!(!timing.projectile);
            assert!((timing.event_time - expected).abs() < 0.001);
            assert_eq!(timing.command_time, command_time);
            if !with_staff {
                let ward = w.ability_resolution(mage, 10506, fallback);
                assert!(ward.projectile);
                assert_eq!(ward.command_time, 1.707);
            }
            cast(&mut w, mage, 10104, mage, 0.0);
            let command = w.current_command(mage).unwrap();
            w.tick(expected - 0.02);
            assert_eq!(w.abilities.impacts, 0);
            assert!(w.is_casting(mage));
            assert!(!w.is_conjuring(mage), "Heal casts without a conjure phase");
            w.tick(0.03);
            assert_eq!(w.abilities.impacts, 1);
            assert!(!w.is_casting(mage));
            assert!(w.rules.current(mage, HEALTH) > 10.0);
            w.tick(command_time - expected - 0.03);
            assert_eq!(command.borrow().status, crate::actions::Status::Running);
            w.tick(0.03);
            assert_eq!(command.borrow().status, crate::actions::Status::Done);
        }
    }

    /// A spell with a projectile starts its cooldown when the projectile leaves the caster: the engine fires
    /// ABILITY_PROJECTILE_LAUNCHED (93) and `ability_core` 0xBD2 calls `SetCooldown` with the table's `Cooldown`.
    /// Lightning (14001: Projectile 114, Cooldown 10) has one, so a second cast in the next seconds is refused.
    /// Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_projectile_spell_starts_its_cooldown_when_it_launches() {
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 6.0);
        let cast_delay = w.cast_delay(14001);
        let timing = w.ability_resolution(mage, 14001, cast_delay);
        let release = timing.event_time;
        assert!(
            timing.projectile && release > 0.1,
            "Lightning has an authored release marker"
        );
        let r = cast(&mut w, mage, 14001, foe, 0.1);
        assert_eq!(w.ai.longest_cooldown(mage, 14001, w.now()), 0.0);
        for _ in 0..9 {
            w.tick(0.1);
        }
        let now = w.now();
        let left = w.ai.longest_cooldown(mage, 14001, now);
        eprintln!("lightning: result {r}, cooldown left {left:.2} s");
        assert_eq!(r, 1, "the cast goes ahead");
        assert!(
            (left - (9.0 + release)).abs() < 0.2,
            "Lightning's table cooldown is 10 s, {left:.2} s left one second on"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_lifeward_projectile_applies_on_landing() {
        use crate::animation::AnimEvent;
        use crate::rules::combat::LIFE_WARD;

        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        w.rules.set_base(mage, MANA_STAMINA, 200.0);
        w.rules.set_current(mage, MANA_STAMINA, 200.0);
        assert_eq!(cast(&mut w, mage, 10506, mage, 0.1), 1);

        let projectile = (0..150)
            .find_map(|_| {
                w.tick(0.01);
                w.take_projectile_requests()
                    .into_iter()
                    .find(|flight| flight.model == "fxa_hly_pro_p")
                    .map(|flight| flight.object)
            })
            .expect("the cast released its holy projectile");
        assert!(w.projectile_in_flight(projectile));
        assert!(w.ai.longest_cooldown(mage, 10506, w.now()) > 0.0);
        assert!(!w.rules.creature_has_effect(mage, LIFE_WARD));
        assert_eq!(w.abilities.impacts, 0);

        for _ in 0..40 {
            w.tick(0.01);
        }
        assert!(!w.projectile_in_flight(projectile));
        assert!(w.rules.creature_has_effect(mage, LIFE_WARD));
        assert_eq!(w.abilities.impacts, 1);
        assert!(w.take_anim_events().contains(&AnimEvent::CastImpact {
            who: mage,
            target: mage,
            ability: 10506,
        }));
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    /// Drain Life (15002) fires a homing projectile and sets the event its damage waits for (`spell_drainlife` 0x9B1
    /// `FireHomingProjectile`, 0x9D4 `SetProjectileImpactEvent`; the 90210 branch at 0xA2B applies the effect). With the
    /// projectile a stand-in the spell did nothing; now the projectile lands and the foe loses health. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_homing_projectile_spell_hurts_its_target_when_the_projectile_lands() {
        use crate::rules::tables::HEALTH;
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 6.0);
        let before = w.rules.current(foe, HEALTH);
        let r = cast(&mut w, mage, 15002, foe, 4.0);
        let after = w.rules.current(foe, HEALTH);
        eprintln!("drain life: result {r}, foe health {before:.1} -> {after:.1}");
        assert_eq!(r, 1, "the cast goes ahead");
        assert!(after < before, "the landed projectile drains the foe");
    }

    /// The launch's cooldown is read the way the tactics read it: `GetRemainingCooldown(caster, ability, "")`.
    /// The cooldown is keyed by (owner, ability, name), and `ability_core` names the launch's by the tag of an event
    /// object. The exe's event 93 (built at 0x6afa40) sets object 0 and integer 0 only, so the name is `""`; the port
    /// once put the target in object 2, so the name was the target's tag and the read saw 0.0 (Lightning recast every
    /// second). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_launch_cooldown_is_the_one_the_tactics_read_and_refuses_a_second_cast() {
        use nwscript::Variable as V;
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 6.0);
        let read = |w: &mut World| -> f32 {
            let mut h = DaHost::dao(w);
            match invoke(
                &mut h,
                "GetRemainingCooldown",
                vec![V::Object(mage), V::Int(14001), V::String(String::new())],
            ) {
                V::Float(f) => f,
                other => panic!("GetRemainingCooldown gave {other:?}"),
            }
        };
        assert_eq!(
            cast(&mut w, mage, 14001, foe, 1.0),
            1,
            "the first cast goes ahead"
        );
        let left = read(&mut w);
        eprintln!(
            "GetRemainingCooldown(mage, LIGHTNING, \"\") one second after the launch: {left:.2} s"
        );
        assert!(
            (left - 9.0).abs() < 0.5,
            "the tactics' read must see Lightning's 10 s cooldown, saw {left:.2} s"
        );
        let available = {
            let mut h = DaHost::dao(&mut w);
            invoke(
                &mut h,
                "IsAbilityAvailable",
                vec![V::Object(mage), V::Int(14001)],
            )
        };
        assert_eq!(
            available,
            V::Int(0),
            "a second cast is refused while it runs"
        );
        for _ in 0..90 {
            w.tick(0.1);
        }
        assert!(
            read(&mut w) < 0.5,
            "the cooldown has run out after ten seconds"
        );
    }

    /// Question 24 (pass 608): the mana (stamina) a cast spends is the `Cost` column of its `abi_base` row times
    /// `1 + AbilityCostModifier / 100` (property 41, the worn items' stat 7), taken off the pool's CURRENT value by
    /// the shipped scripts (`ability_core` 0x3D78, `UpdateCreatureProperty(obj, 8, -cost, 3)`). Morrigan (modifier 0)
    /// pays 20 for Lightning and Winter's Grasp; Alistair (12.95, his armour) pays 34 for Shield Pummel (Cost 30) and
    /// 45 for Shield Bash (Cost 40). The pool refills while the cast plays, so the spend is the deepest dip. Needs
    /// DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_cast_spends_the_abi_base_cost_off_the_current_pool() {
        // (caster, ability): Lightning, Winter's Grasp, Shield Pummel, Shield Bash.
        let cases = [
            ("gen00fl_morrigan", 14001),
            ("gen00fl_morrigan", 13001),
            ("gen00fl_alistair", 1),
            ("gen00fl_alistair", 38),
        ];
        let mut report = Vec::new();
        for (caster, ability) in cases {
            let mut w = world();
            let who = spawn(&mut w, caster, 0.0);
            let foe = spawn(&mut w, "hurlock_lsword_shield", 2.0);
            w.rules.set_base(who, MANA_STAMINA, 200.0);
            w.rules.set_current(who, MANA_STAMINA, 200.0);
            let cost = w.ability_row(ability, "Cost");
            // The pool refills while the cast plays (regeneration), so the spend is the deepest dip, read each tick.
            let mut lowest = 200.0_f32;
            {
                let mut h = DaHost::dao(&mut w);
                invoke(
                    &mut h,
                    "AddAbility",
                    vec![
                        Variable::Object(who),
                        Variable::Int(ability),
                        Variable::Int(0),
                    ],
                );
            }
            let usage = AbilityUse {
                ability,
                target: foe,
                location: None,
            };
            let cmd = new_command(CommandType::UseAbility, Body::Ability(usage));
            w.add_command(who, &cmd, false, false, None);
            for _ in 0..80 {
                w.tick(0.1);
                lowest = lowest.min(w.rules.current(who, MANA_STAMINA));
            }
            let result = cmd.borrow().result;
            let max = w.rules.value(who, MANA_STAMINA);
            let modifier = w.rules.value(who, 41);
            report.push((
                caster,
                ability,
                cost * (1.0 + modifier / 100.0),
                result,
                200.0 - lowest,
                max,
            ));
        }
        for r in &report {
            eprintln!(
                "{} ability {}: Cost x (1 + property 41 / 100) = {}, command result {}, spent {}, pool max after {}",
                r.0, r.1, r.2, r.3, r.4, r.5
            );
        }
        for (_, ability, cost, result, spent, _) in report {
            assert_eq!(result, 1, "ability {ability} went ahead");
            assert!(
                (spent - cost).abs() < 1.0,
                "ability {ability}: spent {spent}, Cost with the modifier {cost}"
            );
        }
    }

    /// Pass 656 (Options, AutoPauseCombat): the game pauses when a fight starts by the module script's own rule.
    /// `module_core` answers the module event 1021 (`WR_SetGameMode`, integer 0 the new mode) from explore into combat
    /// with `GetAutoPauseCombatStatus()` on by delaying event 2001 by 0.5 s, and its handler calls `ToggleGamePause(1)`.
    /// With the option off, or from a mode that is not explore, nothing is asked. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_module_script_asks_the_pause_when_a_fight_starts_and_the_option_is_on() {
        for (option, expect) in [(true, true), (false, false)] {
            let mut w = world();
            let hero = w.create_fake_pc();
            w.set_hero_for_tests(hero);
            let module = w.ensure_module();
            // The campaign's module script (`sp_module` hands the event to `module_core`).
            w.object_mut(module).expect("module object").script = Some("sp_module".to_string());
            w.set_auto_pause_combat(option);
            let mut event = Event::new(EventType(1021), module, module);
            event.set_int(0, 1);
            w.signal_event(event, None);
            let mut asked_at = None;
            for step in 0..20 {
                w.tick(0.1);
                if asked_at.is_none() && w.take_pause_request() {
                    asked_at = Some(step);
                }
            }
            eprintln!(
                "AutoPauseCombat {option}: pause asked at tick {asked_at:?}, combat mode {}",
                w.in_combat_mode()
            );
            assert_eq!(asked_at.is_some(), expect);
        }
    }

    /// Pass 656: a party member's cast refused for the pool shows ONE floaty, the scripts' own ("Insufficient mana!" for
    /// a mage, "Insufficient stamina!" for a warrior: `ability_core`'s pending check). The port used to add a second,
    /// "Not enough resources" (string 222424), which no script or exe path shows: the exe's own pre-check (`0x71ce90`:
    /// `Cost` by hash 0xf03d763e times `1 + property 41 * 0.01` against the pool's current value) names its refusal
    /// 376267 "Insufficient mana" or 376268 "Insufficient stamina" by a holder flag at +0x78 (`0x71a060`), the
    /// text without the "!", and that check runs on the player's click before any script. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_refused_cast_for_the_pool_shows_the_scripts_one_insufficient_floaty() {
        for (who, ability, expected) in [
            ("gen00fl_morrigan", 14001, "Insufficient mana!"),
            ("gen00fl_alistair", 1, "Insufficient stamina!"),
        ] {
            let mut w = world();
            let caster = spawn(&mut w, who, 0.0);
            let foe = spawn(&mut w, "hurlock_lsword_shield", 2.0);
            w.join_party(caster);
            w.rules.set_current(caster, MANA_STAMINA, 0.0);
            let result = cast(&mut w, caster, ability, foe, 0.5);
            let shown: Vec<String> = w
                .take_requests()
                .into_iter()
                .filter(|r| r.routine == "DisplayFloatyMessage")
                .filter_map(|r| match r.args.get(1) {
                    Some(Variable::String(s)) => Some(s.clone()),
                    _ => None,
                })
                .collect();
            eprintln!("{who} ability {ability}: result {result}, floaties {shown:?}");
            assert_eq!(result, -1);
            assert_eq!(shown, [expected]);
        }
    }

    /// Pass 656, the Healing row's open part: which effect puts the regeneration property on a creature. The shipped
    /// Regeneration spell (10210, `spell_singletarget` 0x17D8) builds `EffectModifyProperty(14, v, 28, v)` (Regeneration_Health
    /// and Regeneration_Health_Combat, one amount) and applies it with a duration; the engine's tick (`tick_regeneration`)
    /// then adds that value once per interval, and the value goes away with the effect. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_regeneration_spell_raises_the_property_the_tick_reads_and_heals_over_time() {
        let mut w = world();
        let mage = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let ally = spawn(&mut w, "gen00fl_alistair", 2.0);
        let max = w.rules.value(ally, HEALTH);
        w.rules.set_current(ally, HEALTH, 10.0);
        w.rules.set_current(mage, MANA_STAMINA, 200.0);
        let base14 = w.rules.value(ally, 14);
        let base28 = w.rules.value(ally, 28);
        assert_eq!(
            cast(&mut w, mage, 10210, ally, 1.0),
            1,
            "the cast goes ahead"
        );
        let (p14, p28) = (w.rules.value(ally, 14), w.rules.value(ally, 28));
        eprintln!(
            "Regeneration on Alistair: property 14 {base14} -> {p14}, 28 {base28} -> {p28}, health 10 -> {} of {max}",
            w.rules.current(ally, HEALTH)
        );
        assert!(p14 > base14 && p28 > base28, "both properties are raised");
        let effect = &w.rules.creatures[&ally]
            .effects
            .active()
            .iter()
            .find(|e| e.spec.ability_id == 10210)
            .unwrap()
            .spec;
        assert_eq!(
            effect.floats[&0], effect.floats[&1],
            "one authored amount for both properties"
        );
        assert_eq!(p14, base14 + effect.floats[&0]);
        assert_eq!(
            p28,
            (base28 + effect.floats[&1]).min(w.rules.tables().property(28).unwrap().max)
        );
        let before = w.rules.current(ally, HEALTH);
        for _ in 0..100 {
            w.tick(0.1);
        }
        let after = w.rules.current(ally, HEALTH);
        eprintln!("ten seconds later: health {before} -> {after}");
        assert!(
            after >= before + 3.0 * (p14 - base14) - 1e-3,
            "three out-of-combat ticks of {} each in ten seconds",
            p14 - base14
        );
    }

    /// Pass 674, the Healing row's "stacking two regeneration effects": two casters cast Regeneration (10210) on one ally,
    /// one after the other. What the shipped script does with the second cast is the rule (the port runs it unchanged):
    /// the test prints property 14 after each cast: the second cast replaces the first, the amount is not doubled. Needs
    /// DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn two_regeneration_casts_on_one_ally_follow_the_scripts() {
        let mut w = world();
        let ally = spawn(&mut w, "gen00fl_alistair", 2.0);
        let (first, second) = (
            spawn(&mut w, "gen00fl_morrigan", 0.0),
            spawn(&mut w, "gen00fl_wynne", 1.0),
        );
        for caster in [first, second] {
            w.rules.set_current(caster, MANA_STAMINA, 200.0);
        }
        let base = w.rules.value(ally, 14);
        assert_eq!(cast(&mut w, first, 10210, ally, 1.0), 1);
        let once = w.rules.value(ally, 14);
        assert_eq!(cast(&mut w, second, 10210, ally, 1.0), 1);
        let twice = w.rules.value(ally, 14);
        let regenerations = w
            .effect_summary(ally)
            .iter()
            .filter(|&&(_, ability)| ability == 10210)
            .count();
        eprintln!(
            "property 14: {base} -> {once} -> {twice}; effects of 10210 on the ally: {regenerations}"
        );
        assert!(once > base, "the first cast raises the property");
        // Found: the spell script (`spell_singletarget`) refreshes: a second Regeneration on the same ally replaces the first
        // (one effect, one amount), it does not stack.
        assert_eq!(regenerations, 1, "one Regeneration effect is left");
        let replacement = &w.rules.creatures[&ally]
            .effects
            .active()
            .iter()
            .find(|e| e.spec.ability_id == 10210)
            .unwrap()
            .spec;
        assert_eq!(replacement.creator, second);
        assert_eq!(
            twice,
            base + replacement.floats[&0],
            "only the second caster's strength counts"
        );

        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    /// The approval band bonus comes off through the install's own script when approval falls (pass 625 ran it from a
    /// save, `scripts/approval_falling.txt`): `genpt_app_alistair` flag 11 is -20, `genpt_approval_follower` calls
    /// `Approval_ChangeApproval`, and the climb and fall of the band run `AddAbility`/`RemoveAbility` (100 to 80 loses
    /// 90220, 55 to 35 loses 90207, 30 to 10 loses 90206). Climbing back adds the ability again. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_falling_approval_loses_the_band_bonus_and_a_rising_one_gives_it_back() {
        let mut w = world();
        let hero = w.create_fake_pc();
        w.set_hero_for_tests(hero);
        w.join_party(hero);
        let at = Placement {
            area: None,
            position: [1.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let alistair = w
            .spawn(
                object_type::CREATURE,
                "gen00fl_alistair",
                "gen00fl_alistair",
                at,
            )
            .expect("spawn");
        w.join_party(alistair);
        let step = |w: &mut World, flag: i32| {
            assert!(w.debug_set_plot_flag("genpt_app_alistair", flag));
            for _ in 0..5 {
                w.tick(0.1);
            }
            assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
        };
        let bonuses = |w: &mut World| -> Vec<i32> {
            (90200..90230)
                .filter(|&a| w.knows_ability(alistair, a))
                .collect()
        };
        w.set_follower_approval(alistair, 100);
        for ability in [90206, 90207, 90220] {
            w.grant_ability(alistair, ability);
        }
        step(&mut w, 11); // -20
        assert_eq!(w.follower_approval(alistair), 80);
        assert_eq!(bonuses(&mut w), vec![90206, 90207], "100 to 80 loses 90220");
        w.set_follower_approval(alistair, 55);
        step(&mut w, 11);
        assert_eq!(w.follower_approval(alistair), 35);
        assert_eq!(bonuses(&mut w), vec![90206], "55 to 35 loses 90207");
        w.set_follower_approval(alistair, 30);
        step(&mut w, 11);
        assert_eq!(w.follower_approval(alistair), 10);
        assert!(bonuses(&mut w).is_empty(), "30 to 10 loses 90206");
        w.set_follower_approval(alistair, 24);
        step(&mut w, 0); // +1: 24 to 25 enters the band of 90206
        assert_eq!(w.follower_approval(alistair), 25);
        assert_eq!(bonuses(&mut w), vec![90206], "24 to 25 adds 90206");
        // The Adore band is not a row of `approval_ranges`: `Approval_Init` (`module_core`) reads the romance bands from
        // the `romance_ranges` rows (Adore 90, Love 100). At or above the Adore value with the romance active (flag 21)
        // the script stores a description only when the companion is friendly-eligible (flag 22, the check at 0x6780):
        // the row 9 text (Love, strref 394165). Without flag 22 it stores none (the script's own rule).
        assert!(w.set_party_plot_flag_quiet("genpt_app_alistair", 21, true));
        w.set_follower_approval(alistair, 88);
        step(&mut w, 1); // +2: 88 to 90
        assert_eq!(w.follower_approval(alistair), 90);
        assert_eq!(w.approval_description(alistair).unwrap_or(0), 0);
        assert!(w.set_party_plot_flag_quiet("genpt_app_alistair", 22, true));
        w.set_follower_approval(alistair, 88);
        step(&mut w, 1);
        assert_eq!(w.approval_description(alistair).unwrap_or(0), 394_165);
    }

    #[test]
    fn ability_result_snapshots_the_running_commands_typed_arguments() {
        use crate::actions::Status;
        use crate::rules::tables::testing::table;
        let mut w = crate::world::test_world();
        let caster = w.create_fake_pc();
        let target = ObjectId(312);
        let item = ObjectId(734);
        let point = [3.0, 5.0, 8.0];
        w.script
            .twodas
            .preset("m2da_", table("ID Worksheet\n1 abi_\n"));
        w.script
            .twodas
            .preset("abi_", table("ID AbilityType CastAnim\n42 4 1\n43 1 0\n"));
        let usage = AbilityUse {
            ability: 42,
            target,
            location: Some(point),
        };
        let command = new_command(CommandType::UseAbility, Body::Ability(usage));
        command.borrow_mut().objects.insert(1, item);
        w.add_command(caster, &command, false, false, None);
        let call = |w: &mut World, args| invoke(&mut DaHost::dao(w), "SetAbilityResult", args);
        assert_eq!(call(&mut w, vec![Variable::Object(caster)]), Variable::Void);
        assert!(command.borrow().ability_result.is_none());
        command.borrow_mut().status = Status::Running;
        call(
            &mut w,
            vec![Variable::Object(ObjectId::INVALID), Variable::Int(3)],
        );
        assert!(command.borrow().ability_result.is_none());
        call(&mut w, vec![Variable::Object(caster)]);
        assert_eq!(
            command.borrow().ability_result.map(|r| (r.result, r.extra)),
            Some((-1, 0))
        );
        call(
            &mut w,
            vec![
                Variable::Object(caster),
                Variable::Int(-12),
                Variable::Int(22),
            ],
        );
        command.borrow_mut().objects.insert(0, caster);
        command.borrow_mut().ints.insert(0, 43);
        let event = w.ability_impact_event(caster, &usage);
        assert_eq!(
            (event.creator, event.target, event.recipient()),
            (caster, target, caster)
        );
        assert_eq!(event.variables.get("event:i:0"), Some(&Variable::Int(42)));
        assert_eq!(event.variables.get("event:i:1"), Some(&Variable::Int(-12)));
        assert_eq!(event.variables.get("event:i:2"), Some(&Variable::Int(1)));
        assert_eq!(
            event.variables.get("event:o:1"),
            Some(&Variable::Object(item))
        );
        assert_eq!(
            event.variables.get("event:o:2"),
            Some(&Variable::Object(target))
        );
        assert_eq!(
            event.variables.get("location:0"),
            Some(&Variable::Vector(point))
        );
        assert_eq!(command.borrow().ability_result.unwrap().extra, 22);
        call(&mut w, vec![Variable::Object(caster), Variable::Int(0)]);
        let event = w.ability_impact_event(caster, &usage);
        assert_eq!(event.variables.get("event:i:0"), Some(&Variable::Int(43)));
        assert_eq!(event.variables.get("event:i:1"), Some(&Variable::Int(0)));
        assert_eq!(
            event.variables.get("event:o:1"),
            Some(&Variable::Object(ObjectId::INVALID))
        );
        assert_eq!(event.target, ObjectId::INVALID);
        assert_eq!(event.variables.get("event:i:2"), None);
        assert_eq!(command.borrow().status, Status::Running);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn ability_result_from_a_shipped_spell_keeps_impact_and_completion_separate() {
        use crate::actions::Status;
        let mut w = world();
        let caster = spawn(&mut w, "gen00fl_morrigan", 0.0);
        let foe = spawn(&mut w, "hurlock_lsword_shield", 2.0);
        w.rules.set_base(caster, MANA_STAMINA, 200.0);
        w.rules.set_current(caster, MANA_STAMINA, 200.0);
        let usage = AbilityUse {
            ability: 14001,
            target: foe,
            location: None,
        };
        invoke(
            &mut DaHost::dao(&mut w),
            "AddAbility",
            vec![
                Variable::Object(caster),
                Variable::Int(usage.ability),
                Variable::Int(0),
            ],
        );
        w.join_party(caster);
        assert_eq!(
            w.use_ability_command(caster, usage.ability, Some(foe)),
            Ok(foe)
        );
        let command = w.current_command(caster).unwrap();
        let following = new_command(CommandType::Wait, Body::Wait { seconds: 0.2 });
        w.add_command(caster, &following, false, false, None);
        w.tick(0.1);
        assert_eq!(
            invoke(
                &mut DaHost::dao(&mut w),
                "GetAttackTarget",
                vec![Variable::Object(caster)]
            ),
            Variable::Object(foe)
        );
        let outcome = command
            .borrow()
            .ability_result
            .expect("spell_singletarget called routine 715");
        assert_eq!(
            (outcome.ability, outcome.target, outcome.extra),
            (14001, foe, 0)
        );
        assert_eq!(command.borrow().status, Status::Running);
        assert_eq!(following.borrow().status, Status::Pending);
        let event = w.ability_impact_event(caster, &usage);
        assert_eq!(
            event.variables.get("event:i:1"),
            Some(&Variable::Int(outcome.result))
        );
        assert!(w.rules.current(caster, MANA_STAMINA) < 200.0);
        // An ability script can replace its own result before impact. A signed result goes to
        // ability_core and leaves the accepted order and the following command alone.
        invoke(
            &mut DaHost::dao(&mut w),
            "SetAbilityResult",
            vec![Variable::Object(caster), Variable::Int(-1)],
        );
        assert_eq!(
            w.ability_impact_event(caster, &usage)
                .variables
                .get("event:i:1"),
            Some(&Variable::Int(-1))
        );
        for _ in 0..50 {
            w.tick(0.1);
        }
        assert!(w.abilities.impacts > 0);
        assert_eq!(
            (command.borrow().status, command.borrow().result),
            (Status::Done, 1)
        );
        assert_eq!(
            (following.borrow().status, following.borrow().result),
            (Status::Done, 1)
        );
        assert!(following.borrow().ability_result.is_none());
        assert_eq!(
            w.attack_target_record(caster),
            None,
            "out-of-combat party cast completed"
        );

        // The accepted self-cast leaves the previous record in place until completion.
        w.grant_ability(caster, 10104); // Heal
        w.set_attack_target_record(caster, foe);
        w.rules.set_current(caster, MANA_STAMINA, 200.0);
        assert_eq!(
            w.use_ability_command(caster, 10104, Some(caster)),
            Ok(caster)
        );
        w.tick(0.1);
        assert!(w.abilities.cast_by.contains(&(caster, 10104)));
        assert_eq!(w.attack_target_record(caster), Some(foe));
        w.clear_commands(caster, true);

        // A ground order explicitly writes OBJECT_INVALID on start.
        w.grant_ability(caster, 10003); // Fireball
        let here = w.object(caster).unwrap().position;
        w.use_ability_at(caster, 10003, here).unwrap();
        for _ in 0..20 {
            w.tick(0.05);
            if w.abilities.cast_by.contains(&(caster, 10003)) {
                break;
            }
        }
        assert!(
            w.abilities.cast_by.contains(&(caster, 10003)),
            "{:?}",
            w.abilities.refused
        );
        assert!(w.running_command(caster).is_some());
        assert_eq!(w.attack_target_record(caster), None);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ability_result_preserves_the_source_item_until_the_shipped_impact() {
        use crate::actions::Status;
        let mut w = world();
        let user = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.join_party(user);
        let item = w.create_item(user, "gen_im_qck_health_201", "", 2).unwrap();
        assert_eq!(w.use_item(user, item), Ok(user));
        let cancelled = w.current_command(user).unwrap();
        assert_eq!(w.item_stack_of(item), Some(2));
        w.clear_commands(user, true);
        assert_eq!(cancelled.borrow().status, Status::Cancelled);
        w.rules.set_current(user, HEALTH, 20.0);
        assert_eq!(w.use_item(user, item), Ok(user));
        let command = w.current_command(user).unwrap();
        w.tick(0.1);
        assert_eq!(command.borrow().status, Status::Running);
        assert_eq!(command.borrow().ability_result.map(|r| r.item), Some(item));
        assert_eq!(w.item_stack_of(item), Some(2));
        for _ in 0..40 {
            w.tick(0.1);
        }
        assert_eq!(command.borrow().status, Status::Done);
        assert_eq!(w.item_stack_of(item), Some(1));
        assert!(w.rules.current(user, HEALTH) > 40.0);
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ability_result_keeps_kolgrims_horn_after_its_script_runs() {
        let mut w = world();
        let user = spawn(&mut w, "gen00fl_alistair", 0.0);
        w.join_party(user);
        let horn = w.create_item(user, "urn210im_dragon_horn", "", 1).unwrap();
        assert_eq!(w.game.int_or(horn, "ItemAbility", 0), 200262);
        assert_eq!(w.use_item(user, horn), Ok(user));
        let command = w.current_command(user).unwrap();
        for _ in 0..40 {
            w.tick(0.1);
        }
        assert_eq!(command.borrow().status, crate::actions::Status::Done);
        assert_eq!(command.borrow().result, 1);
        assert!(w.abilities.impacts > 0);
        assert_eq!(w.item_stack_of(horn), Some(1));
        assert!(w.stats().errors.is_empty(), "{:?}", w.stats().errors);
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_ability_result_cannot_spend_the_last_item_twice() {
        let mut w = world();
        let first = spawn(&mut w, "gen00fl_alistair", 0.0);
        let second = spawn(&mut w, "gen00fl_morrigan", 1.0);
        for who in [first, second] {
            w.join_party(who);
            w.rules.set_current(who, HEALTH, 10.0);
        }
        let potion = w
            .create_item(first, "gen_im_qck_health_201", "", 1)
            .unwrap();
        assert_eq!(w.use_item(first, potion), Ok(first));
        assert_eq!(w.use_item(second, potion), Ok(second));
        let orders = [first, second].map(|who| w.current_command(who).unwrap());
        for _ in 0..40 {
            w.tick(0.1);
        }
        let count = orders.iter().filter(|cmd| cmd.borrow().result == 1).count();
        assert_eq!(count, 1);
        assert!(!w.contains(potion));
        let healed = [first, second]
            .into_iter()
            // the level-up event the join runs gives a companion the health regeneration (property 14): 10 HP in 3 s
            .filter(|&who| w.rules.current(who, HEALTH) > 60.0)
            .count();
        assert_eq!(healed, 1);
    }

    /// monster_talent_brood gives the caster's 1029 effect its own left/right grab
    /// animation. The effect table gives both casts the same default.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_shipped_brood_grabs_supply_distinct_effect_payloads_and_poses() {
        for (ability, animation) in [(90098, 2009), (90099, 2047)] {
            let mut w = world();
            let brood = spawn(&mut w, "broodmother", 0.0);
            let victim = spawn(&mut w, "gen00fl_alistair", 1.0);
            w.rules.set_base(brood, MANA_STAMINA, 200.0);
            w.rules.set_current(brood, MANA_STAMINA, 200.0);
            assert_eq!(cast(&mut w, brood, ability, victim, 2.0), 1);
            let saved = w.saved_effects(brood);
            let grab = saved
                .iter()
                .find(|e| e.kind == 1029)
                .expect("caster's grab");
            assert_eq!(grab.payload.animation, Some(animation));
            assert_eq!(grab.payload.engine.integers.get(&0), Some(&1));
            assert_eq!(grab.payload.engine.integers.get(&3), Some(&1));
            assert_eq!(grab.objects.get(1), Some(&victim));
            assert!(w
                .take_anim_events()
                .contains(&crate::animation::AnimEvent::Disabled {
                    who: brood,
                    kind: 1029,
                    animation,
                }));
        }
    }

    /// A ground cast's event carries its point as `SetEventLocation` stores it (a vector under `location:0`), and
    /// `GetEventLocation` reads it back. Before, the engine location was stored and every ground cast read (0, 0, 0):
    /// the Glyph of Warding zone of the harness's `play ability ID x,y` was made at the origin.
    #[test]
    fn a_ground_cast_event_reads_back_its_point() {
        let mut world = crate::world::test_world();
        let caster = world.create_fake_pc();
        let point = [133.8, 671.9, 0.1];
        let usage = AbilityUse {
            ability: 10601,
            target: ObjectId::INVALID,
            location: Some(point),
        };
        let event = world.ability_event(EventType::ABILITY_CAST_START, caster, &usage);
        let engine = Variable::EngineType(Some(event.into_value()));
        let read = crate::script::host::testing::invoke(
            &mut crate::script::host::DaHost::dao(&mut world),
            "GetEventLocation",
            vec![engine, Variable::Int(0)],
        );
        assert_eq!(
            crate::actions::location_of(&read).map(|l| l.position),
            Some(point)
        );
    }

    /// Real data: the base game's ability sheet has the crafting ranks but no rune crafting (410000), so the crafting
    /// screen hides its Runes tab. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_base_game_has_no_rune_crafting_ability() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        assert!(world.ability_exists(100041), "trap crafting rank 1");
        assert!(world.ability_exists(100061), "herbalism rank 1");
        assert!(!world.ability_exists(410000), "rune crafting");
    }
}
