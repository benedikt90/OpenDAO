//! Effect queries on creatures: which effects an object has, the effects as values, and their
//! removal by type and creator. Also the level cap and the humanoid test.
//!
//! The effects themselves are kept in [`crate::rules::effects`]. The matching is the engine's
//! filter (0xa64950): effect type (0 matches any), creator (OBJECT_INVALID any), ability id
//! (0 any), effect id (-1 any) and duration type (0 any). The engine also skips effects with
//! the internal marker at +0x48 and duration types 4 to 6 on removal; the port has neither.

use std::cell::RefCell;

use nwscript::{new_array, Engine, Error, FunctionContext, ObjectId, Variable};

use super::funcs_effect::Effect;
use super::funcs_object::object_param;
use super::host::{DaHost, WorldRoutineFn};
use crate::rules::effects::{ActiveEffect, DurationType, EffectSpec};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("GetHasEffects", get_has_effects),
    ("GetEffects", get_effects),
    ("GetEffectsByCreator", get_effects_by_creator),
    ("RemoveEffectsByCreator", remove_effects_by_creator),
    ("RemoveEffectsByParameters", remove_effects_by_parameters),
    ("IsHumanoid", is_humanoid),
    ("GetMaxLevel", get_max_level),
    ("GetEffectsFlags", get_effects_flags),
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

/// What a query asks for. Zero or `INVALID` in a field means any (-1 for the effect id).
#[derive(Clone, Copy)]
struct Filter {
    kind: i32,
    creator: ObjectId,
    ability: i32,
    id: i32,
    duration: i32,
}

impl Filter {
    fn new(kind: i32, creator: ObjectId) -> Filter {
        Filter {
            kind,
            creator,
            ability: 0,
            id: -1,
            duration: 0,
        }
    }

    fn with_ability(mut self, ability: i32) -> Filter {
        self.ability = ability;
        self
    }
}

/// True if an active effect is one the filter asks for (0xa64950 compares +0x24 type, +0x40
/// creator, +0x44 ability id, +0x20 effect id and +0x28 duration type).
fn matches(active: &ActiveEffect, f: Filter) -> bool {
    let spec = &active.spec;
    (f.kind == 0 || spec.kind == f.kind)
        && (f.creator == ObjectId::INVALID || spec.creator == f.creator)
        && (f.ability == 0 || spec.ability_id == f.ability)
        && (f.id == -1 || active.handle as i32 == f.id)
        && (f.duration == 0 || spec.duration.engine_value_of() == f.duration)
}

/// The engine-effect types a worn item's property row makes (the `Effect` column of `itemprps` 1500 backstabs, 1508 Lucky,
/// 6060 blood magic, 6072 trap detection, 6076 and 6081 codex XP and money gain, 10019 Spellshield). The exe's equip
/// handler makes an effect of the row's own type for each property, and the scripts ask for it with `GetEffects(type)`
/// (`creature_core` 1065, `player_core` 1066, `rules_core` 1031 and 1069). The port keeps worn properties out of the
/// effect list ([`crate::rules::effects::EffectSet`]), so these are made at the query (audit-items row 3). The other
/// engine types (1015 random attribute, 1012 the property modifier) are not made here.
const ITEM_ENGINE_EFFECTS: [i32; 6] = [1031, 1064, 1065, 1066, 1067, 1069];

/// The effects `target`'s worn items make for their engine-effect properties: type from the row's `Effect`, integers 0 and 1
/// from `Int0` and `Int1`, float 0 the row's `Float0` times the power (the item property's amount), the item as creator,
/// duration 4 as a worn item's effects have. GUESSED: the integers and floats the scripts read are taken as the row's
/// columns (the exe's fill-in of the effect from the row was not read).
pub(crate) fn worn_engine_effects(world: &World, target: ObjectId) -> Vec<ActiveEffect> {
    let Some(creature) = world.rules.creatures.get(&target) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &item_id in creature.inventory.equipped.values() {
        let Some(item) = world.rules.items.get(&item_id) else {
            continue;
        };
        for p in item.bonuses() {
            if !ITEM_ENGINE_EFFECTS.contains(&p.effect) {
                continue;
            }
            let int1 = world
                .rules
                .tables()
                .item_property(p.property_id)
                .map_or(0, |def| def.int1);
            let mut spec = EffectSpec::new(p.effect, DurationType::Permanent, 0.0, item_id);
            spec.engine_duration = 4;
            spec.integers.insert(0, p.int0);
            spec.integers.insert(1, int1);
            spec.floats.insert(0, p.float0);
            out.push(ActiveEffect {
                handle: 0,
                spec,
                remaining: f64::INFINITY,
            });
        }
    }
    out
}

/// The active effects on `target` that match, in the order they were applied. Empty for an
/// object that is not a creature. A worn item's engine-effect properties come after them ([`worn_engine_effects`]).
fn matching_effects(world: &mut World, target: ObjectId, filter: Filter) -> Vec<ActiveEffect> {
    if !world.ensure_creature(target) {
        return Vec::new();
    }
    match world.rules.creatures.get(&target) {
        Some(creature) => creature
            .effects
            .active()
            .iter()
            .cloned()
            .chain(worn_engine_effects(world, target))
            .filter(|e| matches(e, filter))
            .collect(),
        None => Vec::new(),
    }
}

/// An active effect as an engine effect value, applied to `target` under its handle, so that
/// RemoveEffect and IsEffectValid act on the creature's effect.
pub(crate) fn effect_value(target: ObjectId, active: &ActiveEffect) -> Variable {
    let mut effect = Effect::new(active.spec.kind);
    effect.integers = active.spec.integers.clone();
    effect.floats = active.spec.floats.clone();
    effect.objects = active.spec.objects.clone();
    effect.creator = active.spec.creator;
    // The ability it was applied with: the injury rows (500000 + row) are found through it (GetEffectAbilityID).
    effect.ability_id = active.spec.ability_id;
    effect.payload = active.spec.payload.clone();
    effect.flags = active.spec.flags;
    effect.duration_type = active.spec.engine_duration;
    effect.applied = Some((target, active.handle));
    Variable::EngineType(Some(Engine::new(RefCell::new(effect))))
}

/// `GetHasEffects(obj, type = 0, ability id = -1)` (0x673d70, case 177): TRUE if `obj` has an
/// active effect of `type` (0 any) whose ability id is the third argument (-1 and 0 any).
fn get_has_effects(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = ctx.params[0].as_object()?;
    let kind = ctx.params[1].as_int()?;
    let ability = ctx.params[2].as_int()?.max(0);
    let filter = Filter::new(kind, ObjectId::INVALID).with_ability(ability);
    let found = !matching_effects(world, target, filter).is_empty();
    ctx.ret = Variable::Int(found as i32);
    Ok(())
}

/// `GetEffects(obj, type = 0, ability id = 0, creator, duration type = 0, effect id = -1)`
/// (0x673d70, case 712 then filter 0xa64950): the active effects that match, as engine effect
/// values. A third argument of -1 counts as 0.
fn get_effects(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = ctx.params[0].as_object()?;
    let kind = ctx.params[1].as_int()?;
    let ability = ctx.params[2].as_int()?.max(0);
    let creator = ctx.params[3].as_object()?;
    let filter = Filter {
        duration: ctx.params[4].as_int()?,
        id: ctx.params[5].as_int()?,
        ..Filter::new(kind, creator).with_ability(ability)
    };
    let array = new_array();
    for active in matching_effects(world, target, filter) {
        array.borrow_mut().push(effect_value(target, &active));
    }
    // A trap placeable carries the area effect its script applied to it (pass 734).
    if matches!(kind, 0 | 5) {
        if let Some(zone) = world.anchored_zone_effect(target) {
            array
                .borrow_mut()
                .push(Variable::EngineType(Some(Engine::new(RefCell::new(zone)))));
        }
    }
    ctx.ret = Variable::Array(array);
    Ok(())
}

/// The creatures whose effects a by-creator query scans: those of the creator's area. The port plays one area at a
/// time, so that is every creature, and an object that is not in the world has no area to scan.
fn creatures_around(world: &World, creator: ObjectId) -> Vec<ObjectId> {
    if !world.contains(creator) {
        return Vec::new();
    }
    world
        .objects_in_order()
        .into_iter()
        .filter(|&id| {
            world
                .object(id)
                .is_some_and(|o| o.object_type & crate::world::object_type::CREATURE != 0)
        })
        .collect()
}

/// `GetEffectsByCreator(creator, ability id = 0, type = 0)`: the active effects `creator` applied, with that ability
/// id and type (0 for any), on every creature in the creator's area. Handler 0x673fb0 resolves the area from the
/// creator, walks the area's creature list (area+0x690) and runs the filter 0xa64950 with (type = third argument,
/// creator, ability = second argument, any effect id, any duration); a missing creator gives an empty array.
fn get_effects_by_creator(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let creator = ctx.params[0].as_object()?;
    let ability = ctx.params[1].as_int()?;
    let kind = ctx.params[2].as_int()?;
    let filter = Filter::new(kind, creator).with_ability(ability);
    let array = new_array();
    for target in creatures_around(world, creator) {
        for active in matching_effects(world, target, filter) {
            array.borrow_mut().push(effect_value(target, &active));
        }
    }
    ctx.ret = Variable::Array(array);
    Ok(())
}

/// Takes the effects of `target` that `matches` picks off, and fires REMOVE_EFFECT (34) for each one, in the order
/// they were applied. The exe's bulk removals all go through 0x7a0c90, whose walker runs 0x7a0840 on each effect:
/// 0x7a0840 fires 34 at the creature, then 0x7a0150 takes the effect out. The port fires after the removal (see
/// [`World::fire_removed_effect`]). Without this a stun removed in bulk kept its -1000 Dexterity.
pub(crate) fn remove_effects_firing(
    world: &mut World,
    target: ObjectId,
    matches: impl Fn(&ActiveEffect) -> bool,
) {
    // The walker's default filters leave the duration types 4 to 6 alone (0x7a0c90, flag 0).
    let taken = match world.rules.creatures.get_mut(&target) {
        Some(creature) => creature
            .effects
            .take_where(|e| !e.spec.is_item_bound() && matches(e)),
        None => return,
    };
    if crate::script::host::trace_enabled() && !taken.is_empty() {
        eprintln!(
            "  bulk removal off {target:?}: {} effect(s), REMOVE_EFFECT each",
            taken.len()
        );
    }
    for active in &taken {
        world.fire_removed_effect(target, active);
    }
}

/// `RemoveEffectsByCreator(creator, ability id = 0)`: removes the effects `creator` applied (with that ability id,
/// 0 for any) from every creature in its area. Handler 0x674690 walks the area's creatures like the getter and
/// builds the predicates creator == argument 1 (0x6517d0) and, when the integer is not 0, ability id == it (0x6517f0).
/// Each effect taken off fires REMOVE_EFFECT ([`remove_effects_firing`]).
fn remove_effects_by_creator(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let creator = ctx.params[0].as_object()?;
    let ability = ctx.params[1].as_int()?;
    let filter = Filter::new(0, creator).with_ability(ability);
    for target in creatures_around(world, creator) {
        remove_effects_firing(world, target, |e| matches(e, filter));
    }
    Ok(())
}

/// `RemoveEffectsByParameters(obj, type = 0, ability id = 0, creator)` (0x673940): removes the active effects with
/// that type (when not 0), ability id (when above 0) and creator (when valid), and fires REMOVE_EFFECT for each.
fn remove_effects_by_parameters(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let target = ctx.params[0].as_object()?;
    let kind = ctx.params[1].as_int()?;
    let ability = ctx.params[2].as_int()?.max(0);
    let creator = ctx.params[3].as_object()?;
    let filter = Filter::new(kind, creator).with_ability(ability);
    if world.ensure_creature(target) {
        remove_effects_firing(world, target, |e| matches(e, filter));
    }
    Ok(())
}

/// `IsHumanoid(obj)`: TRUE for a creature whose appearance (`apr_base`) has `combat_humanoid` in its
/// `CombatModelTree`. Verified: handler 0x666450 takes the object's appearance id and 0x69f030
/// reads that column of table 2 (hash 0xde80b418) and searches it for "combat_humanoid". A creature
/// with no known appearance is not humanoid.
fn is_humanoid(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let target = ctx.params[0].as_object()?;
    // The creature's appearance is its blueprint's (`Appearance Data` `Appearance_Type`, or
    // `Appearance`) unless SetAppearanceType recorded another row: the same answer as
    // GetAppearanceType. Only a recorded row counted before, so a hero straight from its blueprint
    // (the creation's hero, before any SetAppearanceType) was never humanoid, and the creation
    // script's `IsHumanoid` branch (the skill point, sys_chargen 0x2226) gave it none.
    let humanoid = world.ensure_creature(target) && {
        let appearance = super::funcs_state::appearance_of(world, target);
        world.rules.tables().is_humanoid_appearance(appearance)
    };
    ctx.ret = Variable::Int(humanoid as i32);
    Ok(())
}

/// `GetMaxLevel()` (0x662f00): the party object's field `+0xc4`, which the party constructor (0x63a3c0) fills with
/// the last `exptable` row whose XP is within the `Max` of the Experience property ([`Tables::max_level`]). 25 in
/// Origins.
///
/// [`Tables::max_level`]: crate::rules::tables::Tables::max_level
fn get_max_level(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    ctx.ret = Variable::Int(world.rules.tables().max_level());
    Ok(())
}

/// `GetEffectsFlags(object)`: the flags of the object's active effects, OR-ed together, 0 for an
/// object with none. The flags are those of Engine_ApplyEffectOnObject. Handler 0x668a20 (case 192)
/// returns two cached flag words of the object's effect component OR-ed (0xa64740); how effect
/// types set those bits is not read, so this OR of the applied flags is a stand-in.
fn get_effects_flags(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flags = match object_param(world, ctx, 0) {
        Some(target) => matching_effects(world, target, Filter::new(0, ObjectId::INVALID))
            .iter()
            .fold(0, |acc, e| acc | e.spec.flags),
        None => 0,
    };
    ctx.ret = Variable::Int(flags);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::tables::testing::table;
    use crate::rules::tables::Tables;
    use crate::rules::Rules;
    use crate::script::host::testing::invoke;

    const MODIFY: i32 = 1012;
    const MODIFY_ATTRIBUTE: i32 = 1015;
    const OTHER_TYPE: i32 = 1013;

    /// A world with one creature (the fake PC) and rules tables for three kept effect types,
    /// one instant type, and a four-row exptable.
    fn world_with_pc() -> (World, ObjectId) {
        let tables = Tables::from_source(|name| match name {
            "effects" => Some(table(
                "2DA V2.0\n\n  ID Label AllowPermanent AllowInstant AllowTemp\n\
                 1012 MODIFY 1 0 1\n\
                 1013 DAMAGE 0 1 0\n\
                 1015 MODIFYATTRIBUTE 1 0 1\n",
            )),
            "exptable" => Some(table("2DA V2.0\n\n  ID XP\n 0 0\n 1 1\n 2 2001\n 3 4501\n")),
            _ => None,
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let pc = world.create_fake_pc();
        (world, pc)
    }

    /// Apply a permanent effect of `kind` from `creator` to `target`, as a script does.
    fn apply(h: &mut DaHost<'_>, target: ObjectId, kind: i32, creator: ObjectId) {
        let effect = invoke(h, "Effect", vec![Variable::Int(kind)]);
        invoke(
            h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(3),
                effect,
                Variable::Object(target),
                Variable::Float(0.0),
                Variable::Object(creator),
                Variable::Int(0),
            ],
        );
    }

    /// Pass 767: a worn ring's engine-effect property (money gain, 1065) is an effect of that type on its wearer, with
    /// the row's integers and the power's amount; taken off, it is gone.
    #[test]
    fn a_worn_items_engine_effect_property_is_an_effect_on_its_wearer() {
        let (mut world, pc) = world_with_pc();
        let ring = world.create_item(pc, "ring", "ring", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            crate::rules::items::BaseItemDef {
                equippable_slots: 1 << crate::rules::items::slot::RING1,
                ..Default::default()
            },
        );
        world.rules.items.get_mut(&ring).unwrap().properties.push(
            crate::rules::items::ItemProperty {
                property_id: 6081,
                power: 1,
                effect: 1065,
                int0: 2,
                float0: 0.05,
                ..Default::default()
            },
        );
        assert!(
            worn_engine_effects(&world, pc).is_empty(),
            "carried, not worn"
        );
        assert!(world.equip_carried_item(pc, ring, crate::rules::items::slot::RING1));
        let made = worn_engine_effects(&world, pc);
        assert_eq!(made.len(), 1);
        assert_eq!(made[0].spec.kind, 1065);
        assert_eq!(made[0].spec.creator, ring);
        assert_eq!(made[0].spec.integers.get(&0), Some(&2));
        assert_eq!(made[0].spec.floats.get(&0), Some(&0.05));
        let filter = Filter::new(1065, ObjectId::INVALID);
        assert_eq!(matching_effects(&mut world, pc, filter).len(), 1);
        assert!(world.unequip_item_of(pc, ring));
        assert!(matching_effects(&mut world, pc, filter).is_empty());
    }

    fn has(h: &mut DaHost<'_>, target: ObjectId, kind: i32) -> Variable {
        invoke(
            h,
            "GetHasEffects",
            vec![Variable::Object(target), Variable::Int(kind)],
        )
    }

    fn effects(
        h: &mut DaHost<'_>,
        target: ObjectId,
        kind: i32,
        creator: ObjectId,
    ) -> Vec<Variable> {
        let ret = invoke(
            h,
            "GetEffects",
            vec![
                Variable::Object(target),
                Variable::Int(kind),
                Variable::Int(0),
                Variable::Object(creator),
                Variable::Int(0),
                Variable::Int(-1),
            ],
        );
        let Variable::Array(array) = ret else {
            panic!("GetEffects returns an array");
        };
        let found = array.borrow().clone();
        found
    }

    #[test]
    fn has_effects_by_type_and_any_type() {
        let (mut world, pc) = world_with_pc();
        let creator = ObjectId(0x200);
        let mut h = DaHost::dao(&mut world);
        apply(&mut h, pc, MODIFY, creator);
        assert_eq!(has(&mut h, pc, MODIFY), Variable::Int(1));
        assert_eq!(has(&mut h, pc, OTHER_TYPE), Variable::Int(0));
        assert_eq!(
            has(&mut h, pc, 0),
            Variable::Int(1),
            "type 0 matches any type"
        );
        // An object that is not a creature has no effects.
        assert_eq!(has(&mut h, ObjectId::INVALID, MODIFY), Variable::Int(0));
    }

    #[test]
    fn queries_filter_by_ability_duration_and_effect_id() {
        let (mut world, pc) = world_with_pc();
        let me = pc;
        let mut h = DaHost::dao(&mut world);
        for (ability, kind) in [(77, MODIFY), (88, MODIFY_ATTRIBUTE)] {
            let effect = invoke(&mut h, "Effect", vec![Variable::Int(kind)]);
            invoke(
                &mut h,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(3),
                    effect,
                    Variable::Object(pc),
                    Variable::Float(0.0),
                    Variable::Object(me),
                    Variable::Int(ability),
                ],
            );
        }
        let has_ability = |h: &mut DaHost<'_>, ability: i32| {
            invoke(
                h,
                "GetHasEffects",
                vec![
                    Variable::Object(pc),
                    Variable::Int(0),
                    Variable::Int(ability),
                ],
            )
        };
        assert_eq!(has_ability(&mut h, 77), Variable::Int(1));
        assert_eq!(has_ability(&mut h, 99), Variable::Int(0));
        assert_eq!(has_ability(&mut h, -1), Variable::Int(1), "-1 means any");
        let query = |h: &mut DaHost<'_>, duration: i32, id: i32| {
            let ret = invoke(
                h,
                "GetEffects",
                vec![
                    Variable::Object(pc),
                    Variable::Int(0),
                    Variable::Int(88),
                    Variable::Object(ObjectId::INVALID),
                    Variable::Int(duration),
                    Variable::Int(id),
                ],
            );
            let Variable::Array(array) = ret else {
                panic!("array")
            };
            let n = array.borrow().len();
            n
        };
        assert_eq!(query(&mut h, 0, -1), 1);
        assert_eq!(query(&mut h, 3, -1), 1, "3 is permanent");
        assert_eq!(query(&mut h, 2, -1), 0, "2 is temporary");
        assert_eq!(query(&mut h, 0, 12345), 0);
        // RemoveEffectsByCreator's second argument is an ability id.
        invoke(
            &mut h,
            "RemoveEffectsByCreator",
            vec![Variable::Object(me), Variable::Int(88)],
        );
        assert_eq!(has_ability(&mut h, 88), Variable::Int(0));
        assert_eq!(has_ability(&mut h, 77), Variable::Int(1));
    }

    #[test]
    fn remove_all_effects_keeps_item_effects_unless_told_not_to() {
        let (mut world, pc) = world_with_pc();
        let mut h = DaHost::dao(&mut world);
        for (ability, kind) in [(500_050, MODIFY), (77, MODIFY_ATTRIBUTE)] {
            let effect = invoke(&mut h, "Effect", vec![Variable::Int(kind)]);
            invoke(
                &mut h,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(3),
                    effect,
                    Variable::Object(pc),
                    Variable::Float(0.0),
                    Variable::Object(pc),
                    Variable::Int(ability),
                ],
            );
        }
        let remove = |h: &mut DaHost<'_>, keep: i32| {
            invoke(
                h,
                "RemoveAllEffects",
                vec![Variable::Object(pc), Variable::Int(keep), Variable::Int(0)],
            )
        };
        remove(&mut h, 1);
        assert_eq!(
            has(&mut h, pc, MODIFY),
            Variable::Int(1),
            "item effect kept"
        );
        assert_eq!(has(&mut h, pc, MODIFY_ATTRIBUTE), Variable::Int(0));
        remove(&mut h, 0);
        assert_eq!(has(&mut h, pc, MODIFY), Variable::Int(0));
    }

    #[test]
    fn get_effects_filters_by_creator_and_returns_removable_handles() {
        let (mut world, pc) = world_with_pc();
        let (me, other) = (ObjectId(0x200), ObjectId(0x201));
        let mut h = DaHost::dao(&mut world);
        apply(&mut h, pc, MODIFY, me);
        assert_eq!(effects(&mut h, pc, MODIFY, me).len(), 1);
        assert!(effects(&mut h, pc, MODIFY, other).is_empty());
        let any = effects(&mut h, pc, MODIFY, ObjectId::INVALID);
        assert_eq!(any.len(), 1);
        assert_eq!(
            invoke(&mut h, "GetEffectType", vec![any[0].clone()]),
            Variable::Int(MODIFY)
        );
        assert_eq!(
            invoke(&mut h, "GetEffectCreator", vec![any[0].clone()]),
            Variable::Object(me)
        );
        // The returned value is the effect on the creature, so RemoveEffect takes it off.
        invoke(
            &mut h,
            "RemoveEffect",
            vec![Variable::Object(pc), any[0].clone()],
        );
        assert_eq!(has(&mut h, pc, MODIFY), Variable::Int(0));
    }

    /// An injury is an effect on the creature with an ability id of 500000 + its row. The item kits
    /// (`item_singletarget` 0x5623, 0x52D3, 0x5498) and the camp's cure (`cam000ar_all_camps` 0xB85E) find the
    /// injuries with GetEffects and read each one's row with GetEffectAbilityID, so the value GetEffects returns
    /// must carry the ability the effect was applied with.
    #[test]
    fn get_effects_returns_the_ability_id_the_effect_was_applied_with() {
        let (mut world, pc) = world_with_pc();
        let mut h = DaHost::dao(&mut world);
        let effect = invoke(&mut h, "Effect", vec![Variable::Int(MODIFY)]);
        invoke(
            &mut h,
            "Engine_ApplyEffectOnObject",
            vec![
                Variable::Int(3),
                effect,
                Variable::Object(pc),
                Variable::Float(0.0),
                Variable::Object(pc),
                Variable::Int(500_006),
            ],
        );
        let found = effects(&mut h, pc, MODIFY, ObjectId::INVALID);
        assert_eq!(found.len(), 1);
        assert_eq!(
            invoke(&mut h, "GetEffectAbilityID", vec![found[0].clone()]),
            Variable::Int(500_006),
            "the injury's row is read back from the effect"
        );
    }

    #[test]
    fn remove_effects_by_parameters_takes_only_the_matching_effects() {
        let (mut world, pc) = world_with_pc();
        let (me, other) = (ObjectId(0x200), ObjectId(0x201));
        let mut h = DaHost::dao(&mut world);
        apply(&mut h, pc, MODIFY, me);
        apply(&mut h, pc, MODIFY, other);
        apply(&mut h, pc, MODIFY_ATTRIBUTE, me);
        invoke(
            &mut h,
            "RemoveEffectsByParameters",
            vec![
                Variable::Object(pc),
                Variable::Int(MODIFY),
                Variable::Int(0),
                Variable::Object(me),
            ],
        );
        assert_eq!(
            effects(&mut h, pc, MODIFY, other).len(),
            1,
            "other creator kept"
        );
        assert!(effects(&mut h, pc, MODIFY, me).is_empty());
        assert_eq!(has(&mut h, pc, MODIFY_ATTRIBUTE), Variable::Int(1));
        // Type 0 and OBJECT_INVALID match everything left.
        invoke(
            &mut h,
            "RemoveEffectsByParameters",
            vec![
                Variable::Object(pc),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Object(ObjectId::INVALID),
            ],
        );
        assert_eq!(has(&mut h, pc, 0), Variable::Int(0));
    }

    /// Pass 390 (DAOrigins.exe 0x7a0c90): every script remover walks the creature's effects through the walker, whose
    /// default filters leave the duration types 4 to 6 alone (4 is what a worn item applies: its property bonus; 6 is
    /// the kept death effect). Only the item's own unequip (0x757b90, flag 1) takes a duration-4 effect off.
    #[test]
    fn the_script_removers_leave_item_bound_effects_alone() {
        let (mut world, pc) = world_with_pc();
        // The creator is the creature itself, because RemoveEffectsByCreator walks the creatures of the creator's area.
        let item = pc;
        let mut h = DaHost::dao(&mut world);
        // Duration type 4 (the worn item's bonus, no ability) and 3 (a spell's, permanent).
        for (duration, kind, creator) in [(4, MODIFY, item), (3, MODIFY_ATTRIBUTE, item)] {
            let effect = invoke(&mut h, "Effect", vec![Variable::Int(kind)]);
            invoke(
                &mut h,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(duration),
                    effect,
                    Variable::Object(pc),
                    Variable::Float(0.0),
                    Variable::Object(creator),
                    Variable::Int(0),
                ],
            );
        }
        let bound_left = |h: &mut DaHost<'_>| has(h, pc, MODIFY);
        let spell_left = |h: &mut DaHost<'_>| has(h, pc, MODIFY_ATTRIBUTE);
        // RemoveEffectsByParameters with every filter open, by creator, and RemoveAllEffects with nothing kept.
        invoke(
            &mut h,
            "RemoveEffectsByParameters",
            vec![
                Variable::Object(pc),
                Variable::Int(0),
                Variable::Int(0),
                Variable::Object(ObjectId::INVALID),
            ],
        );
        assert_eq!(bound_left(&mut h), Variable::Int(1), "by parameters");
        assert_eq!(spell_left(&mut h), Variable::Int(0));
        apply(&mut h, pc, MODIFY_ATTRIBUTE, item);
        invoke(
            &mut h,
            "RemoveEffectsByCreator",
            vec![Variable::Object(item), Variable::Int(0)],
        );
        assert_eq!(bound_left(&mut h), Variable::Int(1), "by creator");
        assert_eq!(spell_left(&mut h), Variable::Int(0));
        apply(&mut h, pc, MODIFY_ATTRIBUTE, item);
        invoke(
            &mut h,
            "RemoveAllEffects",
            vec![Variable::Object(pc), Variable::Int(0), Variable::Int(0)],
        );
        assert_eq!(bound_left(&mut h), Variable::Int(1), "remove all");
        assert_eq!(spell_left(&mut h), Variable::Int(0));
        // RemoveEffect on the effect GetEffects returned: the same walker.
        let found = effects(&mut h, pc, MODIFY, item);
        assert_eq!(found.len(), 1);
        invoke(
            &mut h,
            "RemoveEffect",
            vec![Variable::Object(pc), found[0].clone()],
        );
        assert_eq!(bound_left(&mut h), Variable::Int(1), "remove effect");
        assert_eq!(effects(&mut h, pc, 0, ObjectId::INVALID).len(), 1);
    }

    #[test]
    fn is_humanoid_follows_the_appearance_combat_model_tree() {
        let (mut world, pc) = world_with_pc();
        world.rules.tables.humanoid_appearances.insert(2);
        let humanoid = |world: &mut World, appearance: Option<i32>, who: ObjectId| {
            match appearance {
                Some(a) => world.creation.appearance.insert(pc, a),
                None => world.creation.appearance.remove(&pc),
            };
            let mut h = DaHost::dao(world);
            invoke(&mut h, "IsHumanoid", vec![Variable::Object(who)])
        };
        assert_eq!(humanoid(&mut world, None, pc), Variable::Int(0));
        assert_eq!(humanoid(&mut world, Some(4), pc), Variable::Int(0));
        assert_eq!(humanoid(&mut world, Some(2), pc), Variable::Int(1));
        assert_eq!(
            humanoid(&mut world, Some(2), ObjectId::INVALID),
            Variable::Int(0)
        );
    }

    #[test]
    fn max_level_is_the_last_exptable_row() {
        let (mut world, _pc) = world_with_pc();
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetMaxLevel", vec![]), Variable::Int(3));
    }

    /// The party constructor (0x63a3c0) stops at the first exptable row above the Experience property's `Max`, so a
    /// maximum below the last row's XP lowers the answer (a longer table with the same maximum, as the Origins data
    /// has, would not raise it).
    #[test]
    fn max_level_stops_at_the_experience_property_maximum() {
        let tables = Tables::from_source(|name| {
            match name {
            "exptable" => Some(table("2DA V2.0\n\n  ID XP\n 0 0\n 1 1\n 2 2001\n 3 4501\n")),
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max EngineLink\n 19 Experience SIMPLE 0.0 2500.9 0\n",
            )),
            _ => None,
        }
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let mut h = DaHost::dao(&mut world);
        // 4501 is above the cap 2500; 2001 is within it
        assert_eq!(invoke(&mut h, "GetMaxLevel", vec![]), Variable::Int(2));
    }

    #[test]
    fn max_level_includes_the_row_equal_to_the_maximum() {
        let tables = Tables::from_source(|name| {
            match name {
            "exptable" => Some(table("2DA V2.0\n\n  ID XP\n 0 0\n 1 1\n 2 2001\n 3 4501\n")),
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max EngineLink\n 19 Experience SIMPLE 0.0 4501.0 0\n",
            )),
            _ => None,
        }
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let mut h = DaHost::dao(&mut world);
        assert_eq!(invoke(&mut h, "GetMaxLevel", vec![]), Variable::Int(3));
    }

    #[test]
    fn effects_flags_are_the_or_of_the_flags_set_on_the_effects() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        {
            let mut h = DaHost::dao(&mut world);
            assert_eq!(
                invoke(&mut h, "GetEffectsFlags", vec![Variable::Object(pc)]),
                Variable::Int(0)
            );
            for (kind, flags) in [(2, 1), (4, 4)] {
                let effect = invoke(&mut h, "Effect", vec![Variable::Int(kind)]);
                // SetEffectFlags writes effect+0x3c; the apply routine does not touch it.
                invoke(
                    &mut h,
                    "SetEffectFlags",
                    vec![effect.clone(), Variable::Int(flags)],
                );
                invoke(
                    &mut h,
                    "Engine_ApplyEffectOnObject",
                    vec![
                        Variable::Int(3),
                        effect,
                        Variable::Object(pc),
                        Variable::Float(0.0),
                        Variable::Object(ObjectId::INVALID),
                        Variable::Int(0),
                    ],
                );
            }
            assert_eq!(
                invoke(&mut h, "GetEffectsFlags", vec![Variable::Object(pc)]),
                Variable::Int(5)
            );
            assert_eq!(
                invoke(
                    &mut h,
                    "GetEffectsFlags",
                    vec![Variable::Object(ObjectId::INVALID)]
                ),
                Variable::Int(0)
            );
        }
        let kept: Vec<i32> = world.rules.creatures[&pc]
            .effects
            .active()
            .iter()
            .map(|e| e.spec.flags)
            .collect();
        assert_eq!(kept, vec![1, 4]);
    }
}
