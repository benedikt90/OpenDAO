//! What the window needs to animate combat: the moments the rules go through, queued by the world
//! and taken by the play view, which picks the animation states for them (see `origins_engine::combat_anim`).
//!
//! The engine drives its animation from the same moments. The states themselves come from the
//! install's animation trees (`anim_combat.gda`, the weapon trees `ow`, `ws`, `tw`, `dw`, `bow`,
//! `staff`, and `combat_humanoid.anb`); nothing here names an animation.

use nwscript::ObjectId;

use crate::world::World;

/// The selected row of `syncdeathanimations` and its final corpse pose from `anim_base`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeathBlowAnimation {
    pub(crate) row: i32,
    pub cast: i32,
    pub reaction: i32,
    pub looping: u32,
}

/// A moment of combat the view animates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AnimEvent {
    /// `who` starts a swing at `target` that takes `duration` seconds. `miss` is the scripted
    /// result code 3 (the attack missed).
    Attack {
        who: ObjectId,
        target: ObjectId,
        duration: f32,
        miss: bool,
    },
    /// An attack on `who` landed and hurt it (`heavy` for a big share of its health).
    Hurt { who: ObjectId, heavy: bool },
    /// An attack on `who` missed: it evades or blocks.
    Evade { who: ObjectId },
    /// `who` died.
    Death { who: ObjectId },
    /// `who` was knocked down, stunned, put to sleep or otherwise stopped by an effect of type `kind`
    /// (the effect whose `Priority` is highest among those that lock movement, `EffectSet::pose_kind`); the view holds its pose until [`AnimEvent::Recovered`].
    Disabled {
        who: ObjectId,
        kind: i32,
        animation: i32,
    },
    /// `who` was thrown back by an instant knockback (effect 1057): it plays `anim_base` row 273 once.
    Knockback { who: ObjectId },
    /// The effect of type `kind` that stopped `who` is gone: it gets up.
    Recovered { who: ObjectId, kind: i32 },
    /// `attacker` killed `who` with a deathblow (`CommandDeathBlow`). Instead of [`AnimEvent::Death`]:
    /// the row of `syncdeathanimations` for the attacker's weapon gives the attacker's `CastAnim`
    /// and the victim's `React`.
    DeathBlow {
        who: ObjectId,
        attacker: ObjectId,
        animation: Option<DeathBlowAnimation>,
    },
    /// `who` starts casting `ability`; `conjure` and `cast` are the ids of the `ConjureAnim` and
    /// `CastAnim` columns of its row (rows of `anim_base`, 0 for none). `conjure_time` is
    /// the time before the cast animation starts. `delay` is the cast's running time for its visuals.
    Cast {
        who: ObjectId,
        /// The ability's target, where its impact visuals play (the caster for a self ability).
        target: ObjectId,
        ability: i32,
        conjure: i32,
        cast: i32,
        conjure_time: f32,
        delay: f32,
    },
    /// The ability reached its impact, where the view plays its impact visuals.
    CastImpact {
        who: ObjectId,
        target: ObjectId,
        ability: i32,
    },
}

impl World {
    /// Take the combat moments queued since the last call, oldest first.
    pub fn take_anim_events(&mut self) -> Vec<AnimEvent> {
        std::mem::take(&mut self.abilities.anim_events)
    }

    pub(crate) fn push_anim_event(&mut self, event: AnimEvent) {
        // The queue is for the window; a world that nobody takes from stays bounded
        // An evade right after the same evade (the dodge's reaction effect, then the miss) is one reaction
        if matches!(event, AnimEvent::Evade { .. })
            && self.abilities.anim_events.last() == Some(&event)
        {
            return;
        }
        if self.abilities.anim_events.len() < 4096 {
            self.abilities.anim_events.push(event);
        }
    }

    /// The `ConjureAnim` and `CastAnim` ids of an ability's row.
    pub(crate) fn ability_animations(&mut self, ability: i32) -> (i32, i32) {
        (
            self.ability_row(ability, "ConjureAnim") as i32,
            self.ability_row(ability, "CastAnim") as i32,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pass 798: the evade of Evasion's reaction effect and the evade of the miss that follows it are one reaction.
    #[test]
    fn two_evades_in_a_row_for_one_creature_queue_once() {
        let mut world = crate::world::test_world();
        let (a, b) = (ObjectId(1), ObjectId(2));
        world.push_anim_event(AnimEvent::Evade { who: a });
        world.push_anim_event(AnimEvent::Evade { who: a });
        world.push_anim_event(AnimEvent::Evade { who: b });
        world.push_anim_event(AnimEvent::Evade { who: a });
        assert_eq!(world.take_anim_events().len(), 3);
    }
}
