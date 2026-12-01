//! Active effects: what an effect does while it lasts, how it stacks, and when it expires.
//!
//! An effect is applied from an [`EffectSpec`], the script's recipe for it. Permanent and
//! temporary effects are kept in an [`EffectSet`] until they expire or are removed. Instant
//! effects are not kept: [`EffectSet::apply`] reports them and the caller applies them once.
//!
//! The effect type ids are the rows of the effects GDA. The integer and float indices that the
//! property effects read come from the ability-effects data (see NOTES.md, unverified).

use crate::det::HashMap;
use nwscript::ObjectId;

use super::tables::Tables;

/// `EFFECT_TYPE_MODIFY_PROPERTY`: integer 0 is the property, float 0 the amount (EffectModifyProperty,
/// handler 0x662bb0, also keeps up to two further property/amount pairs at indices 1 and 2).
pub const MODIFY_PROPERTY: i32 = 1012;
/// `EFFECT_TYPE_MODIFYATTRIBUTE`: integer 0 is the attribute (a property id), float 0 the amount.
pub const MODIFY_ATTRIBUTE: i32 = 1015;
/// The effect type EffectModifyPropertyHostile makes (0x422, handler 0x662bb0): laid out like
/// MODIFY_PROPERTY; the script passes the (negative) amount itself.
pub const DECREASE_PROPERTY: i32 = 1058;
/// `EFFECT_TYPE_UPKEEP` (1016, effects.gda row 25): the effect `talent_modal` (0x2BB6, from 0x2467) builds when a
/// modal ability is turned on: integer 0 is 1, integer 1 the ability, float 0 the NEGATIVE `CostUpkeep`
/// (`talent_modal` 0x249D multiplies the cost by -1), float 1 a penalty (2.0 in THREATEN's). It is not a property
/// modifier: the pool is lowered by `rules_core`'s APPLY_EFFECT case for 1016 (0xCE51: `UpdateCreatureProperty(self,
/// MANA_STAMINA, float 0, 4)`, refused when the maximum plus float 0 is below 0) and raised again by its REMOVE_EFFECT
/// case (0x112CF). The exe's own branch for 1016 (0x7a0e30, type 0x3f8) only keeps the creature's `AbilityUpkeepCost`
/// stat (0x69eb40, creature +0x754) equal to the sum of the effects' float 0 and has no reader that lowers a pool.
/// Permanent (AllowPermanent in effects.gda). Pass 354 read integer 0 as the pool and made it a native modifier; that
/// raised Strength by the cost (integer 0 is 1) on top of the script's own reduction.
pub const UPKEEP: i32 = 1016;
/// `EFFECT_TYPE_HEAL`: instant, float 0 is the health restored.
pub const HEAL: i32 = 1010;
/// `EFFECT_TYPE_DAMAGE`: instant, float 0 is the damage dealt, before armor.
pub const DAMAGE: i32 = 1013;
/// `EFFECT_TYPE_DEATH`: applying it kills the target (decompiled from ApplyEffectOnObject).
pub const DEATH: i32 = 7;
/// A living actor holds its corpse pose until the encounter script removes the effect.
pub const SIMULATE_DEATH: i32 = 1045;
/// `EFFECT_TYPE_SHAPECHANGE`: a modal form (the ability that made it is the effect's ability id). Its APPLY_EFFECT
/// handler in `rules_core` sets the appearance row and the form's abilities; a save keeps the row (`PORT_APPEARANCE`).
pub const SHAPECHANGE: i32 = 1004;
/// `EFFECT_TYPE_STEALTH` (effects.gda, 1021): the stealth skill's script (`skill_stealth`, 0x10F0) builds it. While it is
/// on a creature the creature is stealthy (`World::is_stealthy`); the port reads it from the effect list.
pub const STEALTH: i32 = 1021;

/// `EffectMovementSpeedDebuff` (effects.gda row 11): built by the same scripts with the same call shape as
/// [`MOVEMENT_SPEED`] (`Effect(11)` or `Effect(9)` picked by a flag, then `SetEffectEngineFloat(effect, 1, factor)`: Blizzard
/// 0x3636, `talent_singletarget` 0x12BDF), so its engine float 1 is the same factor. Pass 765: applied like type 9. It is
/// hostile and dispellable (`CancelOnPlotEvent`, `BConsiderHostile` 1) where type 9 is not; nothing else differs in the table.
pub const MOVEMENT_SPEED_DEBUFF: i32 = 11;

/// `EffectMovementSpeed` (effects.gda row 9, temporary only): built by `skill_stealth` (0x1117, with `SetEffectEngineFloat(
/// effect, 1, speed)`: 0.6, +0.2 for each of the talents 310030 and 310032) and `gwb_modal` (1.2); the float is the factor
/// on the creature's walking and running speed. Row 11 (`EffectMovementSpeedDebuff`, the same call shape, a flag picks
/// it) is built by the monster talents ([`MOVEMENT_SPEED_DEBUFF`]).
pub const MOVEMENT_SPEED: i32 = 9;

/// `EFFECT_TYPE_KNOCKBACK` (effects.gda, instant, `Animation` 273 = `anim_base` row "Knockback Animation", state
/// `knockback`, `Priority` 4, `SimpleEffect` 1): a creature thrown back plays the one-shot and cannot act meanwhile
/// (`World::stagger`).
pub const KNOCKBACK: i32 = 1057;
/// `EFFECT_TYPE_HEAVY_IMPACT` (effects.gda, instant, `Priority` 990, `Animation` 141, a row `anim_base` does not have):
/// the port plays the heavy hit reaction.
pub const HEAVY_IMPACT: i32 = 1032;

/// The bits of the lock mask (`effects.gda` `Flags`, OR-ed over a creature's active effects by the exe's `0xa64740`).
/// Readers: `0x7aa560` the move command (returns -8 on bit 0), `0x7a87c0` the attack command (-8 on bit 2), `0x71ce90`
/// the player's ability pre-check (refuses `(4 << kind | 0x80) & mask`), `0x69f200` ("Effect_DisableInput"), `0x6bbcb0`
/// the HUD (bit 8 the quickbar, bit 9 the inventory and character screen).
pub const LOCK_MOVE: i32 = 1;
pub const LOCK_ATTACK: i32 = 4;
pub const LOCK_INPUT: i32 = 0x80;
pub const LOCK_QUICKBAR: i32 = 0x100;
pub const LOCK_INVENTORY: i32 = 0x200;

/// Daze 1020 and petrify 1052 have `Flags` 0 and `Priority` 0 in effects.gda, so the exe's lock mask does not hold them;
/// the port keeps them as full holds (GUESSED: the scripts that apply them may also apply paralysis, not walked) so a
/// dazed or petrified creature does not keep fighting.
/// `EFFECT_TYPE_TRANSPARENCY` (type 10, effects.gda `EffectTransparency`).
pub const TRANSPARENCY: i32 = 10;
pub const HELD_ANYWAY: [i32; 2] = [1020, 1052];

/// How long an effect lasts. Engine_ApplyEffectOnObject's first argument is 1 (instant),
/// 2 (temporary: only this type takes the duration, stored in ms) or 3 (permanent); the setter
/// 0x65c760 keeps 1 to 4 and 6 and turns every other value (0, 5, 7 and up, negatives) into 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DurationType {
    Instant,
    Temporary,
    #[default]
    Permanent,
}

impl DurationType {
    /// The duration type a script passes (see the type). 4 and 6 are kept by the engine with
    /// meanings that are not decoded; they count as permanent here.
    pub fn from_script(value: i32) -> DurationType {
        match value {
            1 => DurationType::Instant,
            2 => DurationType::Temporary,
            _ => DurationType::Permanent,
        }
    }

    /// The engine value of a kept effect's duration type.
    pub fn engine_value_of(self) -> i32 {
        match self {
            DurationType::Instant => 1,
            DurationType::Temporary => 2,
            DurationType::Permanent => 3,
        }
    }

    /// The value GetEffectDurationType reads back after the engine normalised `value`
    /// (0x65c760): 1 to 4 and 6 stay, anything else is 3.
    pub fn engine_value(value: i32) -> i32 {
        match value {
            1..=4 | 6 => value,
            _ => 3,
        }
    }
}

/// Fields shared by a constructed effect, the applied effect and its save record.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectPayload {
    pub animation: Option<i32>,
    pub priority: i32,
    pub engine: EngineParameters,
    /// The remaining script parameters. Script integers, floats and object IDs live on the effect.
    pub strings: HashMap<i32, String>,
    pub vectors: Vec<[f32; 3]>,
    pub booleans: Vec<u8>,
    pub orientations: Vec<[f32; 4]>,
}

/// Values in the native effect's second parameter block (+0x54, save field 16624).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EngineParameters {
    pub integers: HashMap<i32, i32>,
    pub floats: HashMap<i32, f32>,
    pub objects: HashMap<i32, ObjectId>,
    pub vectors: HashMap<i32, [f32; 3]>,
    pub strings: Vec<String>,
    pub booleans: Vec<u8>,
    pub orientations: Vec<[f32; 4]>,
}

/// The recipe for an effect: its type, duration and the values the script set on it.
#[derive(Clone, Debug, PartialEq)]
pub struct EffectSpec {
    pub kind: i32,
    pub duration: DurationType,
    /// Seconds, for a temporary effect.
    pub seconds: f32,
    pub creator: ObjectId,
    pub integers: HashMap<i32, i32>,
    pub floats: HashMap<i32, f32>,
    pub payload: EffectPayload,
    /// The object values the script set (SetEffectObject), by index. A fade's first one is its object (see `save_effects`).
    pub objects: HashMap<i32, ObjectId>,
    /// The instance flags (effects table defaults or SetEffectFlags, save field 16627).
    pub flags: i32,
    /// The ability that created the effect, from SetEffectAbilityID (0 when none was set).
    pub ability_id: i32,
    /// The duration type the engine kept (GetEffectDurationType's value: 1 to 4 and 6 as the setter keeps them). A
    /// save writes this value (`EFFECT_DURATION_TYPE`, 16615); the real injuries hold 4 where `duration` is Permanent.
    pub engine_duration: i32,
}

impl EffectSpec {
    pub fn new(kind: i32, duration: DurationType, seconds: f32, creator: ObjectId) -> EffectSpec {
        EffectSpec {
            kind,
            duration,
            seconds,
            creator,
            integers: HashMap::default(),
            floats: HashMap::default(),
            payload: EffectPayload::default(),
            objects: HashMap::default(),
            flags: 0,
            ability_id: 0,
            engine_duration: duration.engine_value_of(),
        }
    }

    /// True for an effect the script-level removers leave alone: the engine's duration types 4 to 6 (4 is what an item
    /// applies while it is worn: its property bonus and its visual; 6 is the kept death effect). Every script remover
    /// (RemoveEffect 0x674590, RemoveEffectsByParameters 0x673940, RemoveEffectsByCreator 0x674690, RemoveAllEffects
    /// 0x673ab0) goes through the walker 0x7a0c90, which with its flag at 0 first adds the filters "duration is not 6,
    /// 5 or 4" (predicate 0x695400 with the exclude flag, evaluated by 0xa64770). The item's own unequip (0x757b90)
    /// passes the flag as 1 and removes the creator's duration-4 effects.
    pub fn is_item_bound(&self) -> bool {
        matches!(self.engine_duration, 4..=6)
    }

    /// The property this effect changes and by how much, or None if it does not change one.
    pub fn property_modifier(&self) -> Option<(i32, f32)> {
        let property = *self.integers.get(&0)?;
        let amount = *self.floats.get(&0).unwrap_or(&0.0);
        match self.kind {
            MODIFY_PROPERTY | MODIFY_ATTRIBUTE | DECREASE_PROPERTY => Some((property, amount)),
            _ => None,
        }
    }

    /// EffectModifyProperty and its hostile variant carry up to three authored pairs.
    /// Other effect integers are not additional property slots.
    pub fn property_modifiers(&self) -> impl Iterator<Item = (i32, f32)> + '_ {
        let count = match self.kind {
            MODIFY_PROPERTY | DECREASE_PROPERTY => 3,
            MODIFY_ATTRIBUTE => 1,
            _ => 0,
        };
        (0..count).filter_map(|index| {
            self.integers
                .get(&index)
                .map(|&property| (property, self.floats.get(&index).copied().unwrap_or(0.0)))
        })
    }
}

/// An effect that is on a creature.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveEffect {
    pub handle: u64,
    pub spec: EffectSpec,
    /// Seconds left. Infinite for a permanent effect. Keep the countdown precise enough
    /// to retain the native save's millisecond effect index across repeated updates.
    pub remaining: f64,
}

/// What [`EffectSet::apply`] did with an effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The effect type does not allow this duration type, so nothing was applied.
    Rejected,
    /// An instant effect: not kept, and the caller applies it now.
    Instant,
    /// Kept under this handle. A refresh of the same type from the same creator gives the
    /// handle of the effect it refreshed.
    Kept(u64),
}

/// The effects on one creature.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectSet {
    next_handle: u64,
    active: Vec<ActiveEffect>,
}

/// Whether `existing` is refreshed by `spec` (the same stack): the same type from the same creator. An injury (an
/// ability that is a row of the `injuries` table, 500000 + row) stacks only with the same injury: the hero is the
/// creator of his own injuries, so without this a second injury replaced the first, and an ordinary effect of the
/// same type never replaced an injury. Property modifiers also require the same ordered property
/// bundle. Ordinary Mana Shields retain their separate handles. Other script-defined effects
/// still use the historical refresh rule until their script and priority handling is checked.
fn stacks_with(existing: &EffectSpec, spec: &EffectSpec, tables: &Tables) -> bool {
    let injury = |ability: i32| {
        ability
            .checked_sub(500_000)
            .is_some_and(|row| tables.injuries.contains_key(&row))
    };
    existing.kind == spec.kind
        && existing.creator == spec.creator
        // DAOrigins.exe 0x7a1920 ultimately appends at 0xa64900. The removal path at
        // 0x7a0e30 requires positive priority for a script effect (0xa653d0).
        // Normal Mana Shields have priority zero, even when one caster applies several.
        && !(spec.kind == super::combat::MANA_SHIELD && spec.payload.priority == 0)
        // The type-5 effect carries its own live zone, including when two auras share a creator.
        && (spec.kind != 5 || existing.objects.get(&0) == spec.objects.get(&0))
        // A spell may apply multiple same-kind effects to different properties (Glyph of
        // Warding applies a defense/resistance bundle and a separate missile-shield effect).
        // Preserve the existing refresh policy only for the same property bundle.
        && (!matches!(spec.kind, MODIFY_PROPERTY | MODIFY_ATTRIBUTE | DECREASE_PROPERTY)
            || existing.property_modifiers().map(|(property, _)| property)
                .eq(spec.property_modifiers().map(|(property, _)| property)))
        && (!(injury(existing.ability_id) || injury(spec.ability_id))
            || existing.ability_id == spec.ability_id)
}

impl EffectSet {
    /// Apply `spec`. Script-defined effects carry the duration chosen by the caller.
    ///
    /// Stacking: an effect of the same type from the same creator refreshes the one already there (its duration and
    /// values are replaced, its handle kept), except that injuries require the same injury and property modifiers
    /// require the same property bundle (`stacks_with`).
    /// An effect from another creator is a separate effect, so property modifiers from both count.
    pub fn apply(&mut self, spec: EffectSpec, tables: &Tables) -> Applied {
        let mut next = self.next_handle;
        let applied = self.apply_numbered(spec, tables, &mut next);
        self.next_handle = next;
        applied
    }

    /// [`EffectSet::apply`] with the handle of a new effect taken from `next`, the counter of the world: a save's
    /// handles (16613) are one numbering over the whole game, not one per creature (`Rules::next_effect_handle`).
    pub fn apply_numbered(
        &mut self,
        mut spec: EffectSpec,
        tables: &Tables,
        next: &mut u64,
    ) -> Applied {
        if let Some(def) = tables.effect(spec.kind) {
            if spec.kind >= 12 && spec.payload.animation.is_none() {
                spec.payload.animation = Some(def.animation);
                spec.payload.priority = def.priority;
            }
            let allowed = match spec.duration {
                DurationType::Instant => def.allow_instant,
                DurationType::Temporary => def.allow_temporary,
                DurationType::Permanent => def.allow_permanent,
            };
            // The native generic apply path (0x65c760, 0x7a1920, 0x7a0e30) uses the
            // supplied duration. Lifeward, for example, has zero in all three GDA columns
            // and spell_singletarget applies it for 60 seconds. Types 1–11 have native handlers.
            if spec.kind < 12 && !allowed {
                return Applied::Rejected;
            }
        }
        let remaining = match spec.duration {
            DurationType::Instant => return Applied::Instant,
            DurationType::Temporary => f64::from(spec.seconds),
            DurationType::Permanent => f64::INFINITY,
        };
        if let Some(existing) = self
            .active
            .iter_mut()
            .find(|e| stacks_with(&e.spec, &spec, tables))
        {
            existing.spec = spec;
            existing.remaining = remaining;
            return Applied::Kept(existing.handle);
        }
        *next += 1;
        let handle = *next;
        self.active.push(ActiveEffect {
            handle,
            spec,
            remaining,
        });
        Applied::Kept(handle)
    }

    /// Put back an effect a save held, with `remaining` seconds left (infinite for a permanent one). The saved list is
    /// already stacked, so nothing is refreshed and the duration type is not checked: two effects of one type from
    /// one creator (or from none) both come back. Returns the handle.
    pub fn restore(&mut self, spec: EffectSpec, remaining: f32) -> u64 {
        self.next_handle += 1;
        let handle = self.next_handle;
        self.restore_with_handle(spec, remaining, handle)
    }

    /// [`EffectSet::restore`] under the handle the save holds (16613), so the handle the game numbered stays the effect's.
    pub fn restore_with_handle(&mut self, spec: EffectSpec, remaining: f32, handle: u64) -> u64 {
        self.active.push(ActiveEffect {
            handle,
            spec,
            remaining: f64::from(remaining),
        });
        handle
    }

    /// Advance the effects by `dt` seconds. Returns the effects that ran out, in the order they
    /// were applied.
    pub fn tick(&mut self, dt: f32) -> Vec<ActiveEffect> {
        for effect in &mut self.active {
            if effect.remaining.is_finite() {
                effect.remaining -= f64::from(dt);
            }
        }
        let (expired, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|e| e.remaining <= 0.0);
        self.active = kept;
        expired
    }

    /// Remove the effect with `handle`. Returns true if it was there.
    pub fn remove(&mut self, handle: u64) -> bool {
        self.remove_where(|e| e.handle == handle) > 0
    }

    /// Remove every effect for which `matches` is true. Returns how many went.
    pub fn remove_where(&mut self, matches: impl Fn(&ActiveEffect) -> bool) -> usize {
        self.take_where(matches).len()
    }

    /// Remove every effect for which `matches` is true, and return them in the order they were applied.
    pub fn take_where(&mut self, matches: impl Fn(&ActiveEffect) -> bool) -> Vec<ActiveEffect> {
        let (taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.active)
            .into_iter()
            .partition(|e| matches(e));
        self.active = kept;
        taken
    }

    pub fn get(&self, handle: u64) -> Option<&ActiveEffect> {
        self.active.iter().find(|e| e.handle == handle)
    }

    pub(crate) fn relink_creator(&mut self, handle: u64, creator: ObjectId) {
        if let Some(effect) = self
            .active
            .iter_mut()
            .find(|effect| effect.handle == handle && effect.spec.creator == ObjectId::INVALID)
        {
            effect.spec.creator = creator;
        }
    }

    pub(crate) fn relink_zone(&mut self, saved: ObjectId, live: ObjectId, creator: ObjectId) {
        for effect in &mut self.active {
            if effect.spec.kind == 5 && effect.spec.objects.get(&0) == Some(&saved) {
                effect.spec.objects.insert(0, live);
                effect.spec.creator = creator;
            }
        }
    }

    pub fn active(&self) -> &[ActiveEffect] {
        &self.active
    }

    /// True if an effect of type `kind` is on the creature.
    pub fn has_kind(&self, kind: i32) -> bool {
        self.active.iter().any(|e| e.spec.kind == kind)
    }

    /// The lock mask of the creature: the OR of the `Flags` of its effects (see [`LOCK_MOVE`]). A kind the table does
    /// not list adds nothing; [`HELD_ANYWAY`] adds move and attack.
    pub fn lock_mask(&self, tables: &Tables) -> i32 {
        self.active.iter().fold(0, |mask, e| {
            let flags = tables.effect(e.spec.kind).map_or(0, |d| d.flags);
            let held = if HELD_ANYWAY.contains(&e.spec.kind) {
                LOCK_MOVE | LOCK_ATTACK
            } else {
                0
            };
            mask | flags | held
        })
    }

    /// The type of the effect whose pose the creature shows: the highest `Priority` among the effects that lock its
    /// movement (`0x79f7a0` takes the maximum of `0x7e9ca0`, which reads `Priority`); the first applied wins a tie.
    pub fn pose_kind(&self, tables: &Tables) -> Option<i32> {
        self.pose(tables).map(|(kind, _)| kind)
    }

    /// The selected effect's animation can be changed by its script (e.g. a brood grab).
    pub(crate) fn pose(&self, tables: &Tables) -> Option<(i32, i32)> {
        let mut best = None;
        for e in &self.active {
            let def = tables.effect(e.spec.kind);
            let holds = e.spec.kind == SIMULATE_DEATH
                || HELD_ANYWAY.contains(&e.spec.kind)
                || def.is_some_and(|d| d.flags & LOCK_MOVE != 0);
            if holds {
                let animation = e
                    .spec
                    .payload
                    .animation
                    .unwrap_or_else(|| def.map_or(0, |d| d.animation));
                let priority = match e.spec.payload.animation {
                    Some(_) => e.spec.payload.priority,
                    None => def.map_or(0, |d| d.priority),
                };
                if best.is_none_or(|(p, _, _)| priority > p) {
                    best = Some((priority, e.spec.kind, animation));
                }
            }
        }
        best.map(|(_, kind, animation)| (kind, animation))
    }

    /// The opacity the creature's [`TRANSPARENCY`] effects leave it (pass 772): the product of their engine float 1
    /// (the summon and form scripts set 0.0 for 0.75 s, GUESSED to be the alpha while the visual plays); 1 with none.
    pub fn alpha(&self) -> f32 {
        self.active
            .iter()
            .filter(|e| e.spec.kind == TRANSPARENCY)
            .map(|e| e.spec.payload.engine.floats.get(&1).copied().unwrap_or(1.0))
            .product()
    }

    /// The product of the speed factors of the [`MOVEMENT_SPEED`] effects on the creature (1 with none).
    pub fn speed_factor(&self) -> f32 {
        self.active
            .iter()
            .filter(|e| matches!(e.spec.kind, MOVEMENT_SPEED | MOVEMENT_SPEED_DEBUFF))
            .map(|e| e.spec.payload.engine.floats.get(&1).copied().unwrap_or(1.0))
            .product()
    }

    /// The property modifiers of every active effect, as `(property, amount)`.
    pub fn modifiers(&self) -> impl Iterator<Item = (i32, f32)> + '_ {
        self.active.iter().flat_map(|e| e.spec.property_modifiers())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tables::testing::table;
    use super::super::tables::InjuryDef;
    use super::*;

    fn tables() -> Tables {
        Tables::from_source(|name| match name {
            "effects" => Some(table(
                "2DA V2.0\n\n  ID Label AllowPermanent AllowInstant AllowTemp\n\
                 1012 MODIFY 1 0 1\n\
                 1013 DAMAGE 0 1 0\n",
            )),
            _ => None,
        })
    }

    fn creature(n: u32) -> ObjectId {
        ObjectId(0x100 + n)
    }

    fn modify(creator: ObjectId, duration: DurationType, seconds: f32, amount: f32) -> EffectSpec {
        let mut spec = EffectSpec::new(MODIFY_PROPERTY, duration, seconds, creator);
        spec.integers.insert(0, 1);
        spec.floats.insert(0, amount);
        spec
    }

    #[test]
    fn temporary_effects_expire_and_permanent_ones_do_not() {
        let t = tables();
        let mut set = EffectSet::default();
        set.apply(modify(creature(1), DurationType::Temporary, 2.0, 5.0), &t);
        set.apply(modify(creature(2), DurationType::Permanent, 0.0, 5.0), &t);
        assert!(set.tick(1.5).is_empty());
        let expired = set.tick(1.0);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].spec.creator, creature(1));
        assert_eq!(set.active().len(), 1);
        assert!(set.tick(1e6).is_empty());
        assert_eq!(set.active().len(), 1);
    }

    #[test]
    fn a_long_effect_retains_millisecond_precision_across_many_updates() {
        let t = tables();
        let mut set = EffectSet::default();
        set.apply(modify(creature(1), DurationType::Temporary, 180.0, 5.0), &t);
        for _ in 0..1_500 {
            assert!(set.tick(0.01).is_empty());
        }
        assert_eq!((set.active()[0].remaining * 1000.0).round(), 165_000.0);
    }

    #[test]
    fn same_type_from_the_same_creator_refreshes() {
        let t = tables();
        let mut set = EffectSet::default();
        let first = set.apply(modify(creature(1), DurationType::Temporary, 2.0, 5.0), &t);
        set.tick(1.5);
        let second = set.apply(modify(creature(1), DurationType::Temporary, 2.0, 7.0), &t);
        let (Applied::Kept(a), Applied::Kept(b)) = (first, second) else {
            panic!("kept");
        };
        assert_eq!(a, b, "a refresh keeps the handle");
        assert_eq!(set.active().len(), 1);
        assert!(set.tick(1.0).is_empty(), "the refresh restarted the timer");
        assert_eq!(set.modifiers().collect::<Vec<_>>(), vec![(1, 7.0)]);
    }

    #[test]
    fn same_creator_property_bundles_coexist_and_keep_all_three_pairs() {
        let t = tables();
        let mut set = EffectSet::default();
        let mut ward = modify(creature(1), DurationType::Permanent, 0.0, 30.0);
        ward.integers.insert(0, 10);
        ward.integers.insert(1, 32);
        ward.floats.insert(1, 50.0);
        ward.integers.insert(2, 33);
        ward.floats.insert(2, 5.0);
        set.apply(ward.clone(), &t);
        let mut shield = modify(creature(1), DurationType::Permanent, 0.0, 30.0);
        shield.integers.insert(0, 22);
        set.apply(shield, &t);
        assert_eq!(set.active().len(), 2);
        assert_eq!(
            set.modifiers().collect::<Vec<_>>(),
            vec![(10, 30.0), (32, 50.0), (33, 5.0), (22, 30.0)]
        );
        ward.floats.insert(0, 40.0);
        set.apply(ward, &t);
        assert_eq!(
            set.active().len(),
            2,
            "same bundle refreshes without deleting unrelated properties"
        );
        assert_eq!(
            set.modifiers()
                .filter(|&(property, _)| property == 10)
                .collect::<Vec<_>>(),
            vec![(10, 40.0)]
        );
    }

    /// Two injuries are two effects: both are applied with the hero as the creator (the scripts pass the target),
    /// and a second injury must not overwrite the first (it did: `Engine_ApplyEffectOnObject` refreshed the
    /// effect of the same type and creator, so a Bleeding (500006) was replaced by a Gaping Wound (500007) and
    /// the kit had nothing to remove). The same ability still refreshes.
    #[test]
    fn different_injuries_from_the_same_creator_do_not_refresh_each_other() {
        let mut t = tables();
        for row in [5, 6, 7] {
            t.injuries.insert(row, InjuryDef::default());
        }
        let mut set = EffectSet::default();
        let mut bleeding = modify(creature(1), DurationType::Permanent, 0.0, -5.0);
        bleeding.ability_id = 500_006;
        let mut gaping = modify(creature(1), DurationType::Permanent, 0.0, -25.0);
        gaping.ability_id = 500_007;
        set.apply(bleeding.clone(), &t);
        set.apply(gaping, &t);
        assert_eq!(set.active().len(), 2, "both injuries are kept");
        bleeding.floats.insert(0, -3.0);
        set.apply(bleeding, &t);
        assert_eq!(
            set.active().len(),
            2,
            "the same ability refreshes its own effect"
        );
        let total: f32 = set.modifiers().map(|(_, amount)| amount).sum();
        assert_eq!(total, -28.0);
    }

    /// An ordinary effect never replaces an injury, and ordinary effects of one type from one creator still refresh
    /// each other whatever their ability (the rule before the injury fix, unchanged for them).
    #[test]
    fn ordinary_effects_stack_as_before_and_never_refresh_an_injury() {
        let mut t = tables();
        t.injuries.insert(6, InjuryDef::default());
        let mut set = EffectSet::default();
        let mut injury = modify(creature(1), DurationType::Permanent, 0.0, -5.0);
        injury.ability_id = 500_006;
        set.apply(injury, &t);
        let mut ordinary = modify(creature(1), DurationType::Permanent, 0.0, 3.0);
        ordinary.ability_id = 77;
        set.apply(ordinary, &t);
        assert_eq!(set.active().len(), 2, "an ordinary effect keeps the injury");
        let mut other = modify(creature(1), DurationType::Permanent, 0.0, 4.0);
        other.ability_id = 78;
        set.apply(other, &t);
        assert_eq!(set.active().len(), 2, "ordinary effects refresh each other");
        assert_eq!(set.modifiers().map(|(_, amount)| amount).sum::<f32>(), -1.0);
    }

    #[test]
    fn a_restored_list_keeps_every_saved_effect_and_its_time() {
        let mut set = EffectSet::default();
        set.restore(
            modify(ObjectId::INVALID, DurationType::Permanent, 0.0, 5.0),
            f32::INFINITY,
        );
        set.restore(
            modify(ObjectId::INVALID, DurationType::Permanent, 0.0, 3.0),
            f32::INFINITY,
        );
        set.restore(modify(creature(1), DurationType::Temporary, 4.0, 2.0), 4.0);
        assert_eq!(
            set.active().len(),
            3,
            "no refresh: same kind, no creator, both kept"
        );
        assert!(set.tick(3.0).is_empty());
        let expired = set.tick(1.5);
        assert_eq!(expired.len(), 1);
        assert_eq!(set.modifiers().map(|(_, amount)| amount).sum::<f32>(), 8.0);
    }

    #[test]
    fn ordinary_mana_shields_keep_each_application_and_its_payload() {
        let mut set = EffectSet::default();
        let t = tables();
        let mut shield = EffectSpec::new(
            super::super::combat::MANA_SHIELD,
            DurationType::Temporary,
            60.0,
            creature(1),
        );
        for (ability, value) in [(0, 1.5), (487654, 2.0), (487654, 3.0)] {
            shield.ability_id = ability;
            shield.floats.insert(0, value);
            set.apply(shield.clone(), &t);
        }
        let shields: Vec<_> = set
            .active()
            .iter()
            .map(|effect| {
                (
                    effect.handle,
                    effect.spec.ability_id,
                    effect.spec.floats[&0],
                )
            })
            .collect();
        assert_eq!(shields.len(), 3);
        assert_eq!(
            shields.iter().map(|s| (s.1, s.2)).collect::<Vec<_>>(),
            [(0, 1.5), (487654, 2.0), (487654, 3.0)]
        );
        assert!(shields.windows(2).all(|pair| pair[0].0 != pair[1].0));
    }

    #[test]
    fn different_creators_stack() {
        let t = tables();
        let mut set = EffectSet::default();
        set.apply(modify(creature(1), DurationType::Permanent, 0.0, 5.0), &t);
        set.apply(modify(creature(2), DurationType::Permanent, 0.0, 3.0), &t);
        let total: f32 = set.modifiers().map(|(_, amount)| amount).sum();
        assert_eq!(total, 8.0);
    }

    #[test]
    fn script_effects_use_the_duration_supplied_to_the_generic_handler() {
        let t = tables();
        let mut set = EffectSet::default();
        // MODIFY has AllowInstant=0. The native generic handler still delivers the instant.
        let instant = modify(creature(1), DurationType::Instant, 0.0, 5.0);
        assert_eq!(set.apply(instant, &t), Applied::Instant);
        assert!(set.active().is_empty());
    }

    /// Pass 405: the handles of a save (16613) number the whole game. Two creatures' effects take the next handles of one
    /// counter (1, 2, then 3 on the first again), not 1 on each creature (red before: each set numbered its own).
    #[test]
    fn handles_are_numbered_over_the_game_not_per_creature() {
        let t = tables();
        let mut next = 0u64;
        let (mut a, mut b) = (EffectSet::default(), EffectSet::default());
        let handle = |applied: Applied| match applied {
            Applied::Kept(h) => h,
            other => panic!("kept, not {other:?}"),
        };
        let ha = handle(a.apply_numbered(
            modify(creature(1), DurationType::Permanent, 0.0, 1.0),
            &t,
            &mut next,
        ));
        let hb = handle(b.apply_numbered(
            modify(creature(2), DurationType::Permanent, 0.0, 1.0),
            &t,
            &mut next,
        ));
        let ha2 = handle(a.apply_numbered(
            modify(creature(3), DurationType::Permanent, 0.0, 1.0),
            &t,
            &mut next,
        ));
        assert_eq!((ha, hb, ha2), (1, 2, 3));
        // A restore under a saved handle keeps it: the effect is found by that handle.
        let restored = modify(creature(4), DurationType::Permanent, 0.0, 1.0);
        assert_eq!(a.restore_with_handle(restored, f32::INFINITY, 77), 77);
        assert!(a.get(77).is_some());
    }

    #[test]
    fn instant_effects_are_reported_and_not_kept() {
        let t = tables();
        let mut set = EffectSet::default();
        let damage = EffectSpec::new(DAMAGE, DurationType::Instant, 0.0, creature(1));
        assert_eq!(set.apply(damage, &t), Applied::Instant);
        assert!(set.active().is_empty());
    }

    #[test]
    fn remove_by_handle_and_by_predicate() {
        let t = tables();
        let mut set = EffectSet::default();
        let Applied::Kept(h) =
            set.apply(modify(creature(1), DurationType::Permanent, 0.0, 1.0), &t)
        else {
            panic!("kept");
        };
        set.apply(modify(creature(2), DurationType::Permanent, 0.0, 1.0), &t);
        assert!(set.remove(h));
        assert!(!set.remove(h));
        assert_eq!(set.remove_where(|e| e.spec.creator == creature(2)), 1);
        assert!(set.active().is_empty());
    }

    #[test]
    fn the_hostile_variant_keeps_the_amount_the_script_gave() {
        let mut spec =
            EffectSpec::new(DECREASE_PROPERTY, DurationType::Permanent, 0.0, creature(1));
        spec.integers.insert(0, 9);
        spec.floats.insert(0, -20.0);
        assert_eq!(spec.property_modifier(), Some((9, -20.0)));
    }

    #[test]
    fn duration_type_from_script_defaults_to_permanent() {
        assert_eq!(DurationType::from_script(2), DurationType::Temporary);
        assert_eq!(DurationType::from_script(3), DurationType::Permanent);
        assert_eq!(DurationType::from_script(9), DurationType::Permanent);
        assert_eq!(DurationType::from_script(1), DurationType::Instant);
        // 0x65c760 keeps 1 to 4 and 6 and turns the rest into 3.
        let kept: Vec<i32> = (-1..9).map(DurationType::engine_value).collect();
        assert_eq!(kept, vec![3, 3, 1, 2, 3, 4, 3, 6, 3, 3]);
    }
}
