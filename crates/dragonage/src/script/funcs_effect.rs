//! Effect value routines: Effect, the effect setters and the handle they return.
//!
//! An effect is an engine value holding a `RefCell<Effect>`, as events hold `RefCell<Event>`. The
//! setters change the effect and return the same handle, as the C++ setters do. Applying an
//! effect to a creature, and the effect getters that need its state, are in `funcs_rules`.

use crate::det::HashMap;
use nwscript::{Engine, Error, FunctionContext, ObjectId, Variable};
use std::cell::RefCell;

use super::host::{DaHost, WorldRoutineFn};
use crate::rules::effects::{DAMAGE, DECREASE_PROPERTY, MODIFY_PROPERTY};
use crate::world::World;

/// NWScript name to routine, for every routine in this module.
pub const ROUTINES: &[(&str, WorldRoutineFn)] = &[
    ("Effect", effect),
    ("SetEffectInteger", set_effect_integer),
    ("SetEffectCreator", set_effect_creator),
    ("SetEffectEngineFloat", set_effect_engine_float),
    ("SetEffectAbilityID", set_effect_ability_id),
    ("GetEffectAbilityID", get_effect_ability_id),
    ("SetEffectFlags", set_effect_flags),
    ("GetEffectFlags", get_effect_flags),
    ("SetEffectEngineVector", set_effect_engine_vector),
    ("SetEffectAnimation", set_effect_animation),
    ("GetEffectAnimation", get_effect_animation),
    ("SetEffectEngineObject", set_effect_engine_object),
    ("EffectDamage", effect_damage),
    ("EffectModifyProperty", effect_modify_property),
    (
        "EffectModifyPropertyHostile",
        effect_modify_property_hostile,
    ),
    ("EffectImpact", effect_impact),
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

/// What an effect records.
#[derive(Debug)]
pub struct Effect {
    /// The effect type the script created it with.
    pub kind: i32,
    /// Integer values set with SetEffectInteger, by index.
    pub integers: HashMap<i32, i32>,
    /// Float values set with SetEffectFloat, by index.
    pub floats: HashMap<i32, f32>,
    /// Object values set with SetEffectObject, by index.
    pub objects: HashMap<i32, ObjectId>,
    pub payload: crate::rules::effects::EffectPayload,
    pub creator: ObjectId,
    /// The duration type it was applied with (0 until then).
    pub duration_type: i32,
    /// The target and the handle it was kept under, once it has been applied and kept.
    pub applied: Option<(ObjectId, u64)>,
    /// The flags it was applied with (SetEffectFlags sets them too), copied to the spec.
    pub flags: i32,
    /// The ability that created it (SetEffectAbilityID), copied to the spec when applied.
    pub ability_id: i32,
}

impl Effect {
    /// The native constructor looks up these three defaults for script-defined types
    /// (0xa652a0 / 0xa650c0, effects worksheet 136, IDs from 12).
    fn from_table(world: &World, kind: i32) -> Effect {
        let mut effect = Self::new(kind);
        if let Some(def) = world.rules.tables().effect(kind).filter(|_| kind >= 12) {
            effect.payload.animation = Some(def.animation);
            effect.payload.priority = def.priority;
            effect.flags = def.flags;
        }
        effect
    }

    pub fn new(kind: i32) -> Effect {
        Effect {
            kind,
            integers: HashMap::default(),
            floats: HashMap::default(),
            objects: HashMap::default(),
            payload: Default::default(),
            creator: ObjectId::INVALID,
            duration_type: 0,
            applied: None,
            flags: 0,
            ability_id: 0,
        }
    }
}

/// The effect cell in a handle, or None for a null handle.
pub(crate) fn effect_cell(value: &Variable) -> Option<&RefCell<Effect>> {
    match value {
        Variable::EngineType(Some(engine)) => engine.downcast_ref::<RefCell<Effect>>(),
        _ => None,
    }
}

fn effect(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let kind = ctx.params[0].as_int()?;
    let cell = RefCell::new(Effect::from_table(world, kind));
    ctx.ret = Variable::EngineType(Some(Engine::new(cell)));
    Ok(())
}

/// The handle in parameter 0, returned as the result of a setter. A null handle stays null.
pub(crate) fn handle(ctx: &FunctionContext<'_>) -> Variable {
    match &ctx.params[0] {
        value @ Variable::EngineType(Some(_)) => value.clone(),
        _ => Variable::EngineType(None),
    }
}

pub(crate) fn set_effect_integer(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_int()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().integers.insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

fn set_effect_creator(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let creator = ctx.params[1].as_object()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().creator = creator;
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `SetEffectFloat(effect, index, value)` (0x651430): a float in the script value block.
pub(crate) fn set_effect_float(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_float()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().floats.insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `SetEffectEngineFloat(effect, index, value)` (0x660650): the engine writes the effect's second value block
/// (effect+0x54), which `GetEffectFloat` (the first block) never reads.
pub(crate) fn set_effect_engine_float(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_float()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().payload.engine.floats.insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `SetEffectEngineInteger(effect, index, value)` (0x660650): see [`set_effect_engine_float`].
pub(crate) fn set_effect_engine_integer(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_int()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .payload
            .engine
            .integers
            .insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `SetEffectAbilityID(effect, id)`: the ability that created the effect.
fn set_effect_ability_id(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = ctx.params[1].as_int()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().ability_id = id;
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `GetEffectAbilityID(effect)`: the ability that created the effect, -1 for a null effect (handler 0x65c270).
fn get_effect_ability_id(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let id = effect_cell(&ctx.params[0]).map_or(-1, |cell| cell.borrow().ability_id);
    ctx.ret = Variable::Int(id);
    Ok(())
}

/// `SetEffectEngineObject(effect, index, object)`: an object value on the effect, returned as the same handle.
/// Handler 0x660650 writes the object array in the second parameter block (+0x54).
fn set_effect_engine_object(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_object()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .payload
            .engine
            .objects
            .insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `GetEffectAnimation(effect)`: the animation set with SetEffectAnimation (effect+0x34 in the engine), -1 for a
/// null effect.
fn get_effect_animation(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let animation =
        effect_cell(&ctx.params[0]).map_or(-1, |cell| cell.borrow().payload.animation.unwrap_or(0));
    ctx.ret = Variable::Int(animation);
    Ok(())
}

/// `SetEffectFlags(effect, flags)`: the flags the effect is applied with.
fn set_effect_flags(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flags = ctx.params[1].as_int()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().flags = flags;
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `GetEffectFlags(effect)`: the flags of the effect, -1 for a null effect.
fn get_effect_flags(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let flags = effect_cell(&ctx.params[0]).map_or(-1, |cell| cell.borrow().flags);
    ctx.ret = Variable::Int(flags);
    Ok(())
}

/// `EffectDamage(amount, a, b, c)` (0x662870): an effect of type 1013 holding float 0 = amount
/// and integers 0, 1 and 2 = the three ints (the damage type fields); the apply routine deals
/// float 0.
fn effect_damage(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mut effect = Effect::from_table(world, DAMAGE);
    effect.floats.insert(0, ctx.params[0].as_float()?);
    for i in 0..3 {
        effect
            .integers
            .insert(i, ctx.params[1 + i as usize].as_int()?);
    }
    ctx.ret = Variable::EngineType(Some(Engine::new(RefCell::new(effect))));
    Ok(())
}

/// `EffectModifyProperty(property, amount, property2, amount2, property3, amount3)` and the
/// Hostile variant (0x662bb0): type 1012 (Hostile 0x422 = 1058) with integer 0 = property and
/// float 0 = amount; a second pair is stored at index 1 when `property2 > 0`, and a third at
/// index 2 when both earlier properties are > 0. `rules::effects` applies all stored pairs.
fn effect_modify_property(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    effect_modify_property_of(world, MODIFY_PROPERTY, ctx)
}

fn effect_modify_property_hostile(
    world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    effect_modify_property_of(world, DECREASE_PROPERTY, ctx)
}

fn effect_modify_property_of(
    world: &World,
    kind: i32,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let mut effect = Effect::from_table(world, kind);
    effect.integers.insert(0, ctx.params[0].as_int()?);
    effect.floats.insert(0, ctx.params[1].as_float()?);
    let second = ctx.params[2].as_int()?;
    if second > 0 {
        effect.integers.insert(1, second);
        effect.floats.insert(1, ctx.params[3].as_float()?);
        let third = ctx.params[4].as_int()?;
        if third > 0 {
            effect.integers.insert(2, third);
            effect.floats.insert(2, ctx.params[5].as_float()?);
        }
    }
    ctx.ret = Variable::EngineType(Some(Engine::new(RefCell::new(effect))));
    Ok(())
}

/// `EffectImpact(damage, weapon, int0, int1, int2)`: the effect `rules_core` builds for one swing
/// (type `EFFECT_TYPE_IMPACT`, 1024). Verified (handler 0x662a00, string 0xb08f90): it reads a
/// float, an object and three ints, makes an effect of type 0x400 and stores the float at float
/// index 0 (helper 0xa5b7d0), the object at object index 0 (0xa5b950) and the ints at integer
/// indices 0, 1 and 2 (0xa5b710). `rules_core` reads them back with GetEffectFloat/Object/Integer.
fn effect_impact(world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let mut effect = Effect::from_table(world, 1024);
    effect.floats.insert(0, ctx.params[0].as_float()?);
    effect.objects.insert(0, ctx.params[1].as_object()?);
    for i in 0..3 {
        effect
            .integers
            .insert(i, ctx.params[2 + i as usize].as_int()?);
    }
    ctx.ret = Variable::EngineType(Some(Engine::new(RefCell::new(effect))));
    Ok(())
}

/// `SetEffectEngineVector(effect, index, vector)`: a vector value of the effect, by index.
fn set_effect_engine_vector(
    _world: &mut World,
    ctx: &mut FunctionContext<'_>,
) -> Result<(), Error> {
    let index = ctx.params[1].as_int()?;
    let value = ctx.params[2].as_vector()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut()
            .payload
            .engine
            .vectors
            .insert(index, value);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

/// `SetEffectAnimation(effect, animation)`: the active instance animation (+0x34), including per-hand grab poses.
fn set_effect_animation(_world: &mut World, ctx: &mut FunctionContext<'_>) -> Result<(), Error> {
    let animation = ctx.params[1].as_int()?;
    if let Some(cell) = effect_cell(&ctx.params[0]) {
        cell.borrow_mut().payload.animation = Some(animation);
    }
    ctx.ret = handle(ctx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::host::testing::invoke;

    #[test]
    fn setters_change_the_effect_and_return_its_handle() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let made = invoke(&mut h, "Effect", vec![Variable::Int(4)]);
        let set = invoke(
            &mut h,
            "SetEffectInteger",
            vec![made.clone(), Variable::Int(2), Variable::Int(9)],
        );
        assert_eq!(
            effect_cell(&set).unwrap().borrow().integers.get(&2),
            Some(&9)
        );
        let creator = ObjectId(0x55);
        invoke(
            &mut h,
            "SetEffectCreator",
            vec![made.clone(), Variable::Object(creator)],
        );
        let cell = effect_cell(&made).unwrap().borrow();
        assert_eq!(cell.kind, 4);
        assert_eq!(cell.creator, creator);
    }

    #[test]
    fn a_null_handle_stays_null() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let null = Variable::EngineType(None);
        let ret = invoke(
            &mut h,
            "SetEffectInteger",
            vec![null.clone(), Variable::Int(0), Variable::Int(0)],
        );
        // Null engine values never compare equal, so check the variant.
        assert!(matches!(ret, Variable::EngineType(None)));
    }

    #[test]
    fn ability_id_and_flags_are_kept_on_the_effect() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let made = invoke(&mut h, "Effect", vec![Variable::Int(4)]);
        assert_eq!(
            invoke(&mut h, "GetEffectAbilityID", vec![made.clone()]),
            Variable::Int(0)
        );
        invoke(
            &mut h,
            "SetEffectAbilityID",
            vec![made.clone(), Variable::Int(77)],
        );
        invoke(
            &mut h,
            "SetEffectFlags",
            vec![made.clone(), Variable::Int(6)],
        );
        assert_eq!(
            invoke(&mut h, "GetEffectAbilityID", vec![made.clone()]),
            Variable::Int(77)
        );
        assert_eq!(
            invoke(&mut h, "GetEffectFlags", vec![made.clone()]),
            Variable::Int(6)
        );
        let null = Variable::EngineType(None);
        assert_eq!(
            invoke(&mut h, "GetEffectAbilityID", vec![null]),
            Variable::Int(-1)
        );
    }

    #[test]
    fn effect_constructors_set_the_type_and_the_value_the_apply_reads() {
        let mut world = crate::world::test_world();
        let pc = world.create_fake_pc();
        let (damage, modify) = {
            let mut h = DaHost::dao(&mut world);
            let damage = invoke(&mut h, "EffectDamage", vec![Variable::Float(7.0)]);
            {
                let cell = effect_cell(&damage).unwrap().borrow();
                assert_eq!(cell.kind, DAMAGE);
                assert_eq!(cell.floats.get(&0), Some(&7.0));
            }
            let modify = invoke(
                &mut h,
                "EffectModifyProperty",
                vec![Variable::Int(9), Variable::Float(-2.0)],
            );
            invoke(
                &mut h,
                "Engine_ApplyEffectOnObject",
                vec![
                    Variable::Int(3),
                    modify.clone(),
                    Variable::Object(pc),
                    Variable::Float(0.0),
                    Variable::Object(ObjectId::INVALID),
                    Variable::Int(0),
                ],
            );
            (damage, modify)
        };
        assert_eq!(effect_cell(&modify).unwrap().borrow().kind, MODIFY_PROPERTY);
        let modifiers: Vec<(i32, f32)> = world.rules.creatures[&pc].effects.modifiers().collect();
        assert_eq!(modifiers, vec![(9, -2.0)]);
        assert!(effect_cell(&damage).is_some());
    }

    #[test]
    fn constructors_store_the_fields_the_handlers_do() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let damage = invoke(
            &mut h,
            "EffectDamage",
            vec![
                Variable::Float(7.0),
                Variable::Int(3),
                Variable::Int(4),
                Variable::Int(5),
            ],
        );
        {
            let cell = effect_cell(&damage).unwrap().borrow();
            assert_eq!(cell.kind, DAMAGE);
            assert_eq!(
                (cell.integers[&0], cell.integers[&1], cell.integers[&2]),
                (3, 4, 5)
            );
        }
        let args = |p2: i32, p3: i32| {
            vec![
                Variable::Int(9),
                Variable::Float(-1.0),
                Variable::Int(p2),
                Variable::Float(-2.0),
                Variable::Int(p3),
                Variable::Float(-3.0),
            ]
        };
        let one = invoke(&mut h, "EffectModifyProperty", args(0, 5));
        let cell = effect_cell(&one).unwrap().borrow();
        assert_eq!(
            (cell.kind, cell.integers[&0], cell.floats[&0]),
            (1012, 9, -1.0)
        );
        // A second pair needs a property above 0; the third needs both.
        assert!(!cell.integers.contains_key(&1) && !cell.integers.contains_key(&2));
        drop(cell);
        let three = invoke(&mut h, "EffectModifyPropertyHostile", args(6, 7));
        let cell = effect_cell(&three).unwrap().borrow();
        assert_eq!(cell.kind, 1058);
        assert_eq!((cell.integers[&1], cell.floats[&1]), (6, -2.0));
        assert_eq!((cell.integers[&2], cell.floats[&2]), (7, -3.0));
    }

    #[test]
    fn engine_vectors_and_animations_are_kept_on_the_effect() {
        let mut world = crate::world::test_world();
        let mut h = DaHost::dao(&mut world);
        let made = invoke(&mut h, "Effect", vec![Variable::Int(4)]);
        invoke(
            &mut h,
            "SetEffectEngineVector",
            vec![
                made.clone(),
                Variable::Int(2),
                Variable::Vector([1.0, 2.0, 3.0]),
            ],
        );
        invoke(
            &mut h,
            "SetEffectAnimation",
            vec![made.clone(), Variable::Int(9)],
        );
        let cell = effect_cell(&made).unwrap().borrow();
        assert_eq!(cell.payload.engine.vectors.get(&2), Some(&[1.0, 2.0, 3.0]));
        assert_eq!(cell.payload.animation, Some(9));
    }
}
