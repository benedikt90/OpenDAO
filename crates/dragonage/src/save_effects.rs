//! The active effects of a creature in a save: its effect list (`SAVEGAME_EFFECT_LIST`, 16623), one record per effect,
//! in the layout the real saves hold (gaps/saves.md; gaps/playthrough-blockers.md, pass 115).
//!
//! The original writer (0xa65490) saves the animation (+0x34) in 16619, priority (+0x38)
//! in 16620, and flags (+0x3c) in 16627. Both it and the loader (0xa656f0) visit the script
//! parameter block under 16640 and the independent engine block (+0x54) under 16624.
//! Their DTA1 lists (0xa5c6d0) are integers, floats, bytes, object IDs, strings, vectors and
//! quaternions. Real saves carry, among others, engine speed factors, visual positions, named
//! area effects and death animation IDs. Field 16625 holds a type-5 effect's zone object.
//!
//! A temporary effect (duration type 2) was given 16616 ms and has run 16618 ms, so its time left is the difference. The
//! ran time rises with the game clock: the same effect (its id is one numbering over the game) holds 63042 in one save and
//! 62002 in a save 990 ms earlier (pass 505, Slot_18 and Slot_20). The real saves hold 16625 = -1 for every temporary
//! effect but a type-5 area effect's, so a restore that read 16625 made every timed effect permanent.
//!
//! A restore puts the effects back without running any script. The saved list already holds the stacked state, and
//! an APPLY_EFFECT handler would apply it again (a shape change's sets its appearance and the form's abilities; the
//! abilities are in the save already). The shape change's modal ability is set again, which the quickbar reads, and
//! the creature's appearance row (`PORT_APPEARANCE`) is set again, which is the port's own field: no real save holds a
//! shape change, so the real layout of that effect is not verified.

use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};
use nwscript::ObjectId;

use crate::rules::effects::{
    ActiveEffect, DurationType, EffectPayload, EffectSpec, EngineParameters, DEATH,
    MODIFY_PROPERTY, SHAPECHANGE, UPKEEP,
};
use crate::save_session::{int_of, saved_object_value};
use crate::world::World;

/// `SAVEGAME_EFFECT_LIST` (16623): a creature record's active effects, a list of effect records.
pub(crate) const EFFECT_LIST: u32 = 16623;
pub(crate) const EFFECT_ID: u32 = 16613;
pub(crate) const EFFECT_TYPE: u32 = 16614;
const EFFECT_DURATION_TYPE: u32 = 16615;
const EFFECT_PRIORITY: u32 = 16620;
const EFFECT_FLAGS: u32 = 16627;
const EFFECT_CREATOR: u32 = 16621;
pub(crate) const EFFECT_ABILITY: u32 = 16622;
const EFFECT_ENGINE: u32 = 16624;
const EFFECT_ANIMATION: u32 = 16619;
/// The duration in ms of a temporary effect (`SavegameEffectDuration`); 0 for an effect with no time.
const EFFECT_DURATION: u32 = 16616;
/// The ms a temporary effect has run (`SavegameEffectTimeIndex`). It rises with the game clock: the time left is
/// `EFFECT_DURATION` less this.
const EFFECT_TIME_INDEX: u32 = 16618;
/// `SavegameEffectResource2`: -1 in the real saves, except a type-5 area effect's (type 5), which holds its first object.
const EFFECT_RESOURCE: u32 = 16625;
pub(crate) const EFFECT_PARAMS: u32 = 16640;
/// The arrays of an effect's script values (16640): the integers and the floats, by index. (The dump shows them as
/// 0x01410000 and 0x02410000: the labels' bytes swapped, as its keys are for every label.)
pub(crate) const PARAM_INTS: u32 = 16641;
pub(crate) const PARAM_FLOATS: u32 = 16642;
/// The object values of an effect's script values (16640), by index. An area effect's first one is its zone, which 16625 holds.
const PARAM_OBJECTS: u32 = 16644;
const PARAM_BOOLS: u32 = 16643;
const PARAM_STRINGS: u32 = 16645;
const PARAM_VECTORS: u32 = 16646;
const PARAM_ORIENTATIONS: u32 = 16647;
/// The area-of-effect type (5): its first object is the zone id `EFFECT_RESOURCE` holds in the real saves.
const AREA_OF_EFFECT: i32 = 5;
/// The engine's duration type of a temporary effect (the duration is in ms; the others have none).
const DURATION_TEMPORARY: i64 = 2;
/// The engine's duration type of a permanent effect (`EFFECT_DURATION_TYPE` 3).
const DURATION_PERMANENT: i32 = 3;
/// The engine's duration type of a worn item's property effect (the real saves hold 4 for every one of them, 3 for an
/// ability's permanent effect). The port writes it for the items it derives the bonuses from.
const ITEM_EFFECT_DURATION: i32 = 4;
/// `EFFECT_TYPE_VISUALEFFECT` (4): an effect whose visual (the first integer, a `vfx_base` row) plays while it lasts.
pub(crate) const VISUAL_EFFECT: i32 = 4;
/// How long a restored permanent visual plays: the window keeps the duration phase until the visual is stopped, so this
/// is longer than any run.
const PERSISTENT_VISUAL_SECONDS: f32 = 1.0e6;
/// The port's own field of a creature record (90004, not in the real saves): the creature's appearance row, which
/// SetAppearanceType gave it (a shape change's row). The restore sets it again. 0 where the creature has none: the label
/// is written on every record of a list (`save_session::saved_appearance`).
pub(crate) const PORT_APPEARANCE: u32 = 90004;
/// Match the VM's maximum array length when a script supplies a sparse index. Native 0xa5b710 grows to index + 1.
const MAX_PARAMS: i32 = 1 << 20;

/// One effect of a creature, as a save holds it.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedEffect {
    /// The effect's id (`EFFECT_ID`). A restore numbers the effect afresh, so the id is kept for the record only.
    pub id: i32,
    /// The effect type (`EFFECT_TYPE`): 1012 modifies a property, 1004 is a shape change, 7 is a death effect.
    pub kind: i32,
    /// The engine's duration type (`EFFECT_DURATION_TYPE`).
    pub engine_duration: i32,
    /// Seconds left: infinite for an effect with no time.
    pub remaining: f32,
    /// Seconds the effect was given, for a temporary one (`EFFECT_DURATION`); 0 for one with no time.
    pub seconds: f32,
    /// The creature that applied it (`EFFECT_CREATOR`). A restore maps it to the restored object, else none.
    pub creator: ObjectId,
    /// The ability that made it (`EFFECT_ABILITY`), 0 for none.
    pub ability: i32,
    pub flags: i32,
    /// The integer and float values by index (index 0 is the property of a property effect).
    pub integers: Vec<i32>,
    pub floats: Vec<f32>,
    /// The object values by index (16644). A load maps each to the restored object the save names (`saved_ids`), else keeps it.
    pub objects: Vec<ObjectId>,
    pub payload: EffectPayload,
}

impl SavedEffect {
    /// The effect a live creature has.
    fn of(effect: &ActiveEffect) -> SavedEffect {
        let spec = &effect.spec;
        SavedEffect {
            payload: spec.payload.clone(),
            id: effect.handle as u32 as i32,
            kind: spec.kind,
            engine_duration: spec.engine_duration,
            remaining: effect.remaining as f32,
            seconds: spec.seconds,
            creator: spec.creator,
            ability: spec.ability_id,
            flags: spec.flags,
            integers: dense(spec.integers.iter().map(|(&i, &v)| (i, v)), 0),
            floats: dense(spec.floats.iter().map(|(&i, &v)| (i, v)), 0.0),
            objects: dense(spec.objects.iter().map(|(&i, &v)| (i, v)), ObjectId(0)),
        }
    }

    /// The recipe a restore gives `EffectSet::restore`: a creator is the restored object (or none).
    fn spec(&self, creator: ObjectId) -> EffectSpec {
        let timed = self.remaining.is_finite();
        let duration = if timed {
            DurationType::Temporary
        } else {
            DurationType::Permanent
        };
        let mut spec = EffectSpec::new(
            self.kind,
            duration,
            if timed { self.seconds } else { 0.0 },
            creator,
        );
        for (i, &v) in self.integers.iter().enumerate() {
            spec.integers.insert(i as i32, v);
        }
        for (i, &v) in self.floats.iter().enumerate() {
            spec.floats.insert(i as i32, v);
        }
        spec.payload = self.payload.clone();
        spec.flags = self.flags;
        spec.ability_id = self.ability;
        spec.engine_duration = self.engine_duration;
        spec
    }

    fn record(&self) -> Record {
        let mut r = Record::new();
        r.set(EFFECT_ID, Value::Sint32(self.id));
        r.set(EFFECT_TYPE, Value::Sint32(self.kind));
        r.set(EFFECT_DURATION_TYPE, Value::Sint32(self.engine_duration));
        r.set(EFFECT_FLAGS, Value::Sint32(self.flags));
        r.set(
            EFFECT_CREATOR,
            Value::Sint32(saved_object_value(self.creator) as i32),
        );
        r.set(EFFECT_ABILITY, Value::Sint32(self.ability));
        let animation = self.payload.animation.unwrap_or(0);
        let priority = if self.engine_duration == 6 {
            999
        } else if self.kind >= 12 && animation == 0 {
            0
        } else {
            self.payload.priority
        };
        r.set(EFFECT_ANIMATION, Value::Sint32(animation));
        r.set(EFFECT_PRIORITY, Value::Sint32(priority));
        r.set(
            EFFECT_ENGINE,
            Value::Struct(engine_record(&self.payload.engine)),
        );
        let timed = self.remaining.is_finite();
        let ms = |seconds: f32| (seconds * 1000.0).round() as i32;
        r.set(
            EFFECT_DURATION,
            Value::Sint32(if timed { ms(self.seconds) } else { 0 }),
        );
        r.set(
            EFFECT_TIME_INDEX,
            Value::Sint32(if timed {
                ms(self.seconds - self.remaining)
            } else {
                0
            }),
        );
        // A type-5 effect holds its zone object here, every other effect -1 (the real saves).
        let object = self.objects.first().filter(|_| self.kind == AREA_OF_EFFECT);
        r.set(
            EFFECT_RESOURCE,
            Value::Sint32(object.map_or(-1, |o| saved_object_value(*o) as i32)),
        );
        let mut params = Record::new();
        set_list(
            &mut params,
            PARAM_INTS,
            FieldType::Sint32,
            self.integers.iter().copied().map(Value::Sint32),
        );
        set_list(
            &mut params,
            PARAM_FLOATS,
            FieldType::Float32,
            self.floats.iter().copied().map(Value::Float32),
        );
        set_list(
            &mut params,
            PARAM_OBJECTS,
            FieldType::Uint32,
            self.objects
                .iter()
                .map(|o| Value::Uint32(saved_object_value(*o))),
        );
        set_other_params(
            &mut params,
            &self.payload.booleans,
            &dense_map(&self.payload.strings, String::new()),
            &self.payload.vectors,
            &self.payload.orientations,
        );
        r.set(EFFECT_PARAMS, Value::Struct(params));
        r
    }

    fn of_record(r: &Record) -> SavedEffect {
        let field = |label: u32, default: i64| r.get(label).and_then(int_of).unwrap_or(default);
        let engine_duration = field(EFFECT_DURATION_TYPE, 3) as i32;
        let (seconds, remaining) = if engine_duration as i64 == DURATION_TEMPORARY {
            let given = field(EFFECT_DURATION, 0) as f32 / 1000.0;
            let ran = field(EFFECT_TIME_INDEX, 0) as f32 / 1000.0;
            (given, (given - ran).max(0.0))
        } else {
            (0.0, f32::INFINITY)
        };
        let empty = Record::new();
        let block = |label| match r.get(label) {
            Some(Value::Struct(params)) => params,
            _ => &empty,
        };
        let params = block(EFFECT_PARAMS);
        let integers = read_ints(params);
        let floats = read_floats(params);
        let objects = read_objects(params);
        let payload = EffectPayload {
            animation: r.get(EFFECT_ANIMATION).and_then(int_of).map(|i| i as i32),
            priority: field(EFFECT_PRIORITY, 0) as i32,
            engine: read_engine(block(EFFECT_ENGINE)),
            strings: indexed(read_strings(params)),
            vectors: read_vectors(params),
            booleans: read_booleans(params),
            orientations: read_orientations(params),
        };
        SavedEffect {
            payload,
            id: field(EFFECT_ID, 0) as i32,
            kind: field(EFFECT_TYPE, 0) as i32,
            engine_duration,
            remaining,
            seconds,
            creator: object_from_save(field(EFFECT_CREATOR, -1) as u32),
            ability: field(EFFECT_ABILITY, 0) as i32,
            // Older port records omitted both 16619 and 16627 and wrote flags under 16620.
            flags: r.get(EFFECT_FLAGS).and_then(int_of).unwrap_or_else(|| {
                if r.get(EFFECT_ANIMATION).is_none() {
                    field(EFFECT_PRIORITY, 0)
                } else {
                    0
                }
            }) as i32,
            integers,
            floats,
            objects,
        }
    }
}

fn set_list(record: &mut Record, label: u32, kind: FieldType, values: impl Iterator<Item = Value>) {
    record.set(label, Value::List(kind, values.collect()));
}

pub(super) fn set_other_params(
    record: &mut Record,
    booleans: &[u8],
    strings: &[String],
    vectors: &[[f32; 3]],
    orientations: &[[f32; 4]],
) {
    set_list(
        record,
        PARAM_BOOLS,
        FieldType::Uint8,
        booleans.iter().copied().map(Value::Uint8),
    );
    set_list(
        record,
        PARAM_STRINGS,
        FieldType::String,
        strings.iter().cloned().map(Value::String),
    );
    set_list(
        record,
        PARAM_VECTORS,
        FieldType::Vector3f,
        vectors.iter().copied().map(Value::Vector3f),
    );
    set_list(
        record,
        PARAM_ORIENTATIONS,
        FieldType::Quaternionf,
        orientations.iter().copied().map(Value::Quaternionf),
    );
}

fn engine_record(engine: &EngineParameters) -> Record {
    let mut record = Record::new();
    set_list(
        &mut record,
        PARAM_INTS,
        FieldType::Sint32,
        dense_map(&engine.integers, 0)
            .into_iter()
            .map(Value::Sint32),
    );
    set_list(
        &mut record,
        PARAM_FLOATS,
        FieldType::Float32,
        dense_map(&engine.floats, 0.0)
            .into_iter()
            .map(Value::Float32),
    );
    set_list(
        &mut record,
        PARAM_OBJECTS,
        FieldType::Uint32,
        dense_map(&engine.objects, ObjectId(0))
            .into_iter()
            .map(|o| Value::Uint32(saved_object_value(o))),
    );
    set_other_params(
        &mut record,
        &engine.booleans,
        &engine.strings,
        &dense_map(&engine.vectors, [0.0; 3]),
        &engine.orientations,
    );
    record
}

fn read_engine(record: &Record) -> EngineParameters {
    EngineParameters {
        integers: indexed(read_ints(record)),
        floats: indexed(read_floats(record)),
        objects: indexed(read_objects(record)),
        vectors: indexed(read_vectors(record)),
        strings: read_strings(record),
        booleans: read_booleans(record),
        orientations: read_orientations(record),
    }
}

fn indexed<T>(values: Vec<T>) -> crate::det::HashMap<i32, T> {
    values
        .into_iter()
        .enumerate()
        .map(|(i, v)| (i as i32, v))
        .collect()
}

fn read_ints(r: &Record) -> Vec<i32> {
    list_of(r.get(PARAM_INTS), |v| int_of(v).map(|i| i as i32))
}

fn read_floats(r: &Record) -> Vec<f32> {
    list_of(r.get(PARAM_FLOATS), |v| match v {
        Value::Float32(f) => Some(*f),
        other => int_of(other).map(|i| i as f32),
    })
}

fn object_from_save(id: u32) -> ObjectId {
    if id == u32::MAX {
        ObjectId::INVALID
    } else {
        ObjectId(id)
    }
}

fn read_objects(r: &Record) -> Vec<ObjectId> {
    list_of(r.get(PARAM_OBJECTS), |v| {
        int_of(v).map(|i| object_from_save(i as u32))
    })
}

fn read_strings(r: &Record) -> Vec<String> {
    list_of(r.get(PARAM_STRINGS), |v| match v {
        Value::String(s) => Some(s.clone()),
        _ => None,
    })
}

pub(super) fn read_booleans(r: &Record) -> Vec<u8> {
    list_of(r.get(PARAM_BOOLS), |v| int_of(v).map(|i| i as u8))
}

pub(super) fn read_vectors(r: &Record) -> Vec<[f32; 3]> {
    list_of(r.get(PARAM_VECTORS), |v| match v {
        Value::Vector3f(x) => Some(*x),
        _ => None,
    })
}

pub(super) fn read_orientations(r: &Record) -> Vec<[f32; 4]> {
    list_of(r.get(PARAM_ORIENTATIONS), |v| match v {
        Value::Quaternionf(x) => Some(*x),
        _ => None,
    })
}

fn dense_map<T: Clone>(map: &crate::det::HashMap<i32, T>, missing: T) -> Vec<T> {
    dense(map.iter().map(|(&i, v)| (i, v.clone())), missing)
}

/// Whether a saved effect is the bonus of a worn item's property: a property modifier with no ability, of the duration type
/// the items' bonuses have (`ITEM_EFFECT_DURATION`). A spell's property modifier has another duration type.
fn is_item_bonus(effect: &SavedEffect) -> bool {
    effect.kind == MODIFY_PROPERTY
        && effect.ability == 0
        && effect.engine_duration == ITEM_EFFECT_DURATION
}

/// Whether two property bonuses change the same property by the same amount (their first integer and first float).
fn same_bonus(a: &SavedEffect, b: &SavedEffect) -> bool {
    a.integers.first() == b.integers.first() && a.floats.first() == b.floats.first()
}

/// Remove the first entry of `list` that `matches`. Whether one was removed.
fn take_first(list: &mut Vec<SavedEffect>, matches: impl Fn(&SavedEffect) -> bool) -> bool {
    match list.iter().position(matches) {
        Some(i) => {
            list.remove(i);
            true
        }
        None => false,
    }
}

/// The values of a sparse map as an array by index: a missing index is `missing` (0, or the invalid object), as a script
/// reads it.
fn dense<T: Clone>(values: impl Iterator<Item = (i32, T)>, missing: T) -> Vec<T> {
    let pairs: Vec<(usize, T)> = values
        .filter(|(i, _)| (0..MAX_PARAMS).contains(i))
        .map(|(i, v)| (i as usize, v))
        .collect();
    let len = pairs.iter().map(|(i, _)| i + 1).max().unwrap_or(0);
    let mut out = vec![missing; len];
    for (i, v) in pairs {
        out[i] = v;
    }
    out
}

fn list_of<T>(value: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Vec<T> {
    match value {
        Some(Value::List(_, items)) => items.iter().filter_map(read).collect(),
        _ => Vec::new(),
    }
}

/// The engine's duration type of the kept death effect: a creature that was killed holds an effect of the death type
/// with this duration type until it is dead (the duration type 6 of `HasDeathEffect`, 0x79f4a0). Verified on the
/// real saves: Slot_5's cultist archer (alive in the port's restore before this) holds one, applied by Alistair (creator
/// `gen00fl_alistair`, ability 3073), and most of Slot_12's `orz540cr_caridin_golem_dead` records hold one too.
pub(crate) const KEPT_DEATH_DURATION: i32 = 6;

/// The death effect the engine keeps on a killed creature, as Slot_3 holds it on Ostagar's dead ridge knight: type 7,
/// duration type [`KEPT_DEATH_DURATION`], no creator, no ability, integers 1, 0, 0, 0, 0. The saved death animation is 250 and duration type 6 has priority 999.
pub(crate) fn kept_death_effect() -> SavedEffect {
    SavedEffect {
        payload: EffectPayload {
            animation: Some(250),
            priority: 999,
            ..Default::default()
        },
        id: 0,
        kind: DEATH,
        engine_duration: KEPT_DEATH_DURATION,
        remaining: f32::INFINITY,
        seconds: 0.0,
        creator: ObjectId::INVALID,
        ability: 0,
        flags: 0,
        integers: vec![1, 0, 0, 0, 0],
        floats: Vec::new(),
        objects: Vec::new(),
    }
}

/// Whether a creature's saved effects say it was killed before the save: an effect of the death type that the engine
/// keeps (duration type [`KEPT_DEATH_DURATION`]).
pub(crate) fn killed_before_the_save(effects: &[SavedEffect]) -> bool {
    effects
        .iter()
        .any(|e| e.kind == DEATH && e.engine_duration == KEPT_DEATH_DURATION)
}

/// Whether a creature a save holds is dead on a load. A current health of 0 is dead: the stat loads the saved 16302
/// unclamped (0x79d230), so a zero stays a zero. With no health entry (an untouched creature in the save's stat list),
/// the kept death effect decides. A positive health is alive, whatever effects it holds: 115 creatures in the 21 saves
/// hold the death effect at a health above 0 (the sloth demon's and the broodmother's tentacles, gaps/playthrough-blockers.md
/// pass 130), and all 4873 with a health of 0 hold it.
pub(crate) fn dead_on_load(effects: &[SavedEffect], current: Option<f32>) -> bool {
    match current {
        Some(health) => health <= 0.0,
        None => killed_before_the_save(effects),
    }
}

/// The effect list of a creature record (`EFFECT_LIST`): one struct per effect.
pub(crate) fn effect_list(effects: &[SavedEffect]) -> Value {
    Value::List(
        FieldType::Struct,
        effects.iter().map(|e| Value::Struct(e.record())).collect(),
    )
}

/// The effects a creature record holds, in the save's order. None when it has no list.
pub(crate) fn read_effect_list(r: &Record) -> Vec<SavedEffect> {
    match r.get(EFFECT_LIST) {
        Some(Value::List(_, items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::Struct(e) => Some(SavedEffect::of_record(e)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

impl World {
    /// The effects of creature `id` as a save holds them (none for a creature with no effect): the kept effects, then the
    /// worn items' bonuses (see [`World::worn_bonus_effects`]).
    pub(crate) fn saved_effects(&self, id: ObjectId) -> Vec<SavedEffect> {
        let mut effects = self.kept_effects(id);
        effects.extend(self.worn_bonus_effects(id));
        effects
    }

    /// The effects creature `id` holds, not counting its worn items' bonuses: the ones a restore puts back
    /// (`restore_effects`).
    pub(crate) fn kept_effects(&self, id: ObjectId) -> Vec<SavedEffect> {
        self.rules.creatures.get(&id).map_or_else(Vec::new, |c| {
            c.effects.active().iter().map(SavedEffect::of).collect()
        })
    }

    /// The bonuses the creature's worn items give, as the exe's list holds them: one permanent effect per property, the
    /// item as its creator and no ability. The worn items' property bonuses are not kept as effects (see
    /// [`World::restore_effects`]), so a restore does not put these back: the items give them again.
    pub(crate) fn worn_bonus_effects(&self, id: ObjectId) -> Vec<SavedEffect> {
        self.rules.creatures.get(&id).map_or_else(Vec::new, |c| {
            let mut effects: Vec<SavedEffect> = Vec::new();
            for &item_id in c.inventory.equipped.values() {
                let Some(item) = self.rules.items.get(&item_id) else {
                    continue;
                };
                for p in item.bonuses() {
                    let Some((prop, amount)) = p.property_modifier() else {
                        continue;
                    };
                    // An all-attributes bonus is one record, as the blueprint has it (property -1000, the amount): the
                    // exe's list holds the belt's once (pass 405). Its six expanded entries are written by the first.
                    if p.all_attributes && Some(&p.int0) != crate::rules::tables::ATTRIBUTES.first()
                    {
                        continue;
                    }
                    let prop = if p.all_attributes {
                        crate::rules::items::ALL_ATTRIBUTES
                    } else {
                        prop
                    };
                    effects.push(SavedEffect {
                        payload: Default::default(),
                        id: 0,
                        kind: MODIFY_PROPERTY,
                        engine_duration: ITEM_EFFECT_DURATION,
                        remaining: f32::INFINITY,
                        seconds: 0.0,
                        creator: item_id,
                        ability: 0,
                        flags: 0,
                        integers: vec![prop],
                        floats: vec![amount],
                        objects: vec![],
                    });
                }
            }
            effects
        })
    }

    /// Each effect of creature `id` as (type, ability id), for the scripted runs' status line.
    pub fn effect_summary(&self, id: ObjectId) -> Vec<(i32, i32)> {
        self.rules.creatures.get(&id).map_or_else(Vec::new, |c| {
            c.effects
                .active()
                .iter()
                .map(|e| (e.spec.kind, e.spec.ability_id))
                .collect()
        })
    }

    /// The mana or stamina creature `id`'s sustained abilities hold, negative: the sum of its upkeep effects' float 0
    /// (the exe's `AbilityUpkeepCost`, creature +0x754, kept by its branch for 1016; see [`UPKEEP`]).
    pub fn ability_upkeep_cost(&self, id: ObjectId) -> f32 {
        self.rules.creatures.get(&id).map_or(0.0, |c| {
            c.effects
                .active()
                .iter()
                .filter(|e| e.spec.kind == UPKEEP)
                .filter_map(|e| e.spec.floats.get(&0))
                .sum()
        })
    }

    /// The state flags a creature's record holds (stealth, ghost, statue, the modal abilities on, the time since death).
    pub(crate) fn creature_flags(&self, id: ObjectId) -> crate::save_session::CreatureFlags {
        let mut modals: Vec<i32> = self
            .ai
            .modals()
            .into_iter()
            .filter(|&(owner, _)| owner == id)
            .map(|(_, ability)| ability)
            .collect();
        modals.sort_unstable();
        crate::save_session::CreatureFlags {
            perception: self.perception_flags(id),
            interactive: Some(self.script.state.is_interactive(id)),
            ghost: self.creation.ghosts.contains(&id),
            statue: self.script.state.is_statue(id),
            gore: self.script.state.gore_level(id),
            decapitated: self.object(id).is_some_and(|object| object.decapitated),
            modals,
            since_death: self
                .creation
                .died_at
                .get(&id)
                .map(|at| ((self.now().as_millis() as i64 - at).max(0) / 1000) as u32),
        }
    }

    pub(crate) fn perception_flags(&self, id: ObjectId) -> crate::save_session::PerceptionFlags {
        crate::save_session::PerceptionFlags {
            non_party_follower: self.game.int(id, "NonPartyFollower") == 1,
            stealth: self.game.int(id, "Stealth") as u8,
            trackable: self.game.int_or(id, "CanBeTracked", 1) as u8,
        }
    }

    pub(crate) fn restore_perception_flags(
        &mut self,
        id: ObjectId,
        flags: crate::save_session::PerceptionFlags,
    ) {
        for (key, value, default) in [
            ("NonPartyFollower", i32::from(flags.non_party_follower), 0),
            ("Stealth", i32::from(flags.stealth), 0),
            ("CanBeTracked", i32::from(flags.trackable), 1),
        ] {
            if self.game.int_or(id, key, default) != value {
                self.game.set_int(id, key, value);
            }
        }
    }

    /// Put back a creature record's flags (a load; the time since death counts back from now).
    pub(crate) fn restore_creature_flags(
        &mut self,
        id: ObjectId,
        flags: &crate::save_session::CreatureFlags,
    ) {
        self.restore_perception_flags(id, flags.perception);
        if let Some(interactive) = flags.interactive {
            self.script.state.set_interactive(id, interactive);
        }
        if let Some(object) = self.object_mut(id) {
            object.decapitated = flags.decapitated;
        }
        if flags.ghost {
            self.creation.ghosts.insert(id);
        }
        // A saved 0 wins over a level the spawn script drew again on this load (Anvil of the Void's dead genlocks: the
        // original keeps 0, the port wrote 0.14 to 0.99 over 31 of them)
        if flags.gore > 0.0 || self.script.state.gore_level(id) > 0.0 {
            self.script.state.set_gore_level(id, flags.gore);
        }
        if flags.statue {
            self.script.state.set_statue(id, true);
        }
        for &ability in &flags.modals {
            self.ai.set_modal(id, ability, true);
        }
        if let (Some(seconds), true) = (flags.since_death, self.is_dead(id)) {
            // Signed: the world clock stands near 0 at a load, before the death the save holds (a corpse of 5,000 s)
            let at = self.now().as_millis() as i64 - i64::from(seconds) * 1000;
            self.creation.died_at.insert(id, at);
        }
    }

    /// True if modal ability `ability` is on for creature `id` (`Engine_SetModalAbilityGUI`).
    pub fn is_modal_ability(&self, id: ObjectId, ability: i32) -> bool {
        self.ai.is_modal(id, ability)
    }

    /// Put back a creature's saved health, and its death if the save holds one (`dead_on_load`). The health is the
    /// save's current value (16302), unclamped as the stat loads it (the maximum clamps it on read). Nothing runs here:
    /// the death events ran before the save, so none run again.
    pub(crate) fn restore_health(
        &mut self,
        id: ObjectId,
        current: Option<f32>,
        effects: &[SavedEffect],
    ) {
        self.ensure_creature(id);
        if let Some(health) = current {
            self.rules
                .restore_current(id, crate::rules::tables::HEALTH, health);
        }
        if dead_on_load(effects, current) {
            self.script.state.mark_dead(id, true);
            self.rules
                .restore_current(id, crate::rules::tables::HEALTH, 0.0);
        }
    }

    /// A creature that is dead and holds a kept death effect: a corpse a save held, which the next save writes back as a
    /// record (an in-play kill has no such effect, and its body bag stands for it).
    pub(crate) fn is_restored_corpse(&self, id: ObjectId) -> bool {
        self.is_dead(id) && killed_before_the_save(&self.saved_effects(id))
    }

    /// Which of a creature's saved effects a restore does not keep, one per worn bonus (see [`World::restore_effects`]). A
    /// bonus whose creator is one of the creature's worn items is that item's. A bonus with no such creator is the worn
    /// item's too when an item the creature wears gives the same bonus (the property and the amount): an area creature's
    /// items have no saved id (pass 446's open item), so its bonuses come back with no creator, and they are matched by
    /// what they change instead. Each worn bonus takes one saved bonus, so a bonus of no item stays kept.
    fn worn_bonus_skips(&self, id: ObjectId, effects: &[SavedEffect]) -> Vec<bool> {
        let worn: Vec<ObjectId> = self
            .rules
            .creatures
            .get(&id)
            .map(|c| c.inventory.equipped.values().copied().collect())
            .unwrap_or_default();
        let mut given = self.worn_bonus_effects(id);
        let mut skip = vec![false; effects.len()];
        let creator_of = |saved: &SavedEffect| {
            self.saved_ids
                .get(&saved.creator.0)
                .copied()
                .unwrap_or(ObjectId::INVALID)
        };
        for (k, saved) in effects.iter().enumerate() {
            let creator = creator_of(saved);
            if saved.kind == MODIFY_PROPERTY && saved.ability == 0 && worn.contains(&creator) {
                skip[k] = true;
                take_first(&mut given, |g| g.creator == creator && same_bonus(g, saved));
            }
        }
        for (k, saved) in effects.iter().enumerate() {
            if !skip[k] && is_item_bonus(saved) {
                skip[k] = take_first(&mut given, |g| same_bonus(g, saved));
            }
        }
        skip
    }

    /// Put back a creature's saved effects and its appearance row. Nothing runs here: no APPLY_EFFECT event and no
    /// script, so a one-shot effect is not applied again (see the module note). A shape change turns its ability's
    /// modal state on. A creator is the restored object the save named (`saved_ids`), else none.
    pub(crate) fn restore_effects(
        &mut self,
        id: ObjectId,
        effects: &[SavedEffect],
        appearance: Option<i32>,
    ) {
        if effects.is_empty() && appearance.is_none() {
            return;
        }
        self.ensure_creature(id);
        // A worn item's property bonus is derived from the item (`Rules::modifier`), so its saved effect is not kept: kept,
        // it would count the bonus twice, and a bulk removal (RemoveAllEffects keeps only the ability 500000 range, and an
        // item's effect has ability 0) would take the bonus off the worn item. The items are back before this runs.
        let skip = self.worn_bonus_skips(id, effects);
        for (saved, skip) in effects.iter().zip(skip) {
            if skip {
                continue;
            }
            let creator = self
                .saved_ids
                .get(&saved.creator.0)
                .copied()
                .unwrap_or(ObjectId::INVALID);
            let mut spec = saved.spec(creator);
            // The objects map to the restored objects the save names (`saved_ids`, as the creator does), else keep the save's
            // id: the save writes it back, and a type-5 area effect's 16625 is its first object.
            for (i, object) in saved.objects.iter().enumerate() {
                let object = self.saved_ids.get(&object.0).copied().unwrap_or(*object);
                spec.objects.insert(i as i32, object);
            }
            for object in spec.payload.engine.objects.values_mut() {
                *object = self.saved_ids.get(&object.0).copied().unwrap_or(*object);
            }
            // The effect keeps the handle the save holds, and the game's counter is raised past it (new effects number
            // on from the highest saved handle, as the game's own counter does).
            // A record the save holds with no handle (a worn item's bonus, written as 0) takes the next one.
            let handle = match u64::try_from(saved.id) {
                Ok(h) if h > 0 => h,
                _ => self.rules.next_effect_handle + 1,
            };
            if let Some(creature) = self.rules.creatures.get_mut(&id) {
                creature
                    .effects
                    .restore_with_handle(spec, saved.remaining, handle);
                if saved.remaining.is_finite() {
                    creature.restored_effect_clock_pending = true;
                }
                if creator == ObjectId::INVALID && saved.creator != ObjectId::INVALID {
                    if let Some(pending) = self.loaded.pending_effect_creators.as_mut() {
                        pending.push((id, handle, saved.creator));
                    }
                }
            }
            self.rules.next_effect_handle = self.rules.next_effect_handle.max(handle);
            if (saved.kind == SHAPECHANGE || saved.kind == UPKEEP) && saved.ability != 0 {
                self.ai.set_modal(id, saved.ability, true);
            }
        }
        if let Some(row) = appearance {
            self.creation.appearance.insert(id, row);
        }
    }

    /// Area effects load before the party is recreated. Resolve their source IDs after the roster and zones exist.
    pub(crate) fn relink_saved_effect_creators(&mut self) {
        for (id, handle, saved) in self
            .loaded
            .pending_effect_creators
            .take()
            .into_iter()
            .flatten()
        {
            if let (Some(&creator), Some(target)) = (
                self.saved_ids.get(&saved.0),
                self.rules.creatures.get_mut(&id),
            ) {
                target.effects.relink_creator(handle, creator);
            }
        }
    }

    /// Put back the effects of a creature a load made from the area file, whose record holds its whole effect list: what
    /// its spawn applied (a hostile's Flaming Weapons, say, which the AI turns on) goes, so the saved list is not laid over
    /// it. Before, each load added a pair of the mode's effects (1006 and 1016) to every such creature, and each save
    /// wrote the longer list (pass 703: the census saves of 8 scenarios; `census_resave_real`). A worn item's bonus
    /// (duration 4 to 6) stays: the items give it.
    pub(crate) fn replace_effects(
        &mut self,
        id: ObjectId,
        effects: &[SavedEffect],
        appearance: Option<i32>,
    ) {
        if let Some(creature) = self.rules.creatures.get_mut(&id) {
            creature.effects.remove_where(|e| !e.spec.is_item_bound());
        }
        self.restore_effects(id, effects, appearance);
    }

    /// Start the visuals of a party member's restored effects. An `EFFECT_TYPE_VISUALEFFECT` (4) holds the visual's row
    /// (`vfx_base`) in its first integer, and it plays while the effect lasts. Only the effects a restored creature
    /// applied are started: one whose creator is a creature of the save (the creature itself, or the summoner). A permanent
    /// one plays as long as the window keeps it; a timed one plays for the time it has left (`remaining`, the time the
    /// save's run leaves). An item's visual is not one of these: it is [`World::restore_item_visuals`].
    pub(crate) fn restore_visuals(&mut self, id: ObjectId, effects: &[SavedEffect]) {
        for saved in effects.iter().filter(|e| e.kind == VISUAL_EFFECT) {
            let Some(&row) = saved.integers.first() else {
                continue;
            };
            let seconds = if saved.engine_duration == DURATION_PERMANENT {
                PERSISTENT_VISUAL_SECONDS
            } else if saved.engine_duration as i64 == DURATION_TEMPORARY {
                saved.remaining
            } else {
                continue;
            };
            if row == 0 || seconds <= 0.0 || !self.saved_ids.contains_key(&saved.creator.0) {
                continue;
            }
            self.push_restored_visual(id, row, seconds);
        }
    }

    /// Start the visuals of the items a restored creature wears (`worn_visual_rows`, the rows of the worn items' visual
    /// effects). The item applies its visual while it is worn, so the visual plays on the creature for as long as the
    /// item is worn; a stowed or carried item's visual is not among `rows`.
    pub(crate) fn restore_item_visuals(&mut self, id: ObjectId, rows: &[i32]) {
        for &row in rows {
            self.push_worn_visual(id, row, PERSISTENT_VISUAL_SECONDS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_area_effect_resolves_its_creator_after_the_party_loads() {
        use crate::world::{object_type, Object};

        let mut world = crate::world::test_world();
        let corpse = world.insert(Object::new(object_type::CREATURE, "spider"));
        let mut effect = kept_death_effect();
        effect.creator = ObjectId(172);
        world.loaded.pending_effect_creators = Some(Vec::new());
        world.restore_effects(corpse, &[effect], None);
        assert_eq!(world.kept_effects(corpse)[0].creator, ObjectId::INVALID);

        let gorim = world.insert(Object::new(object_type::CREATURE, "gorim"));
        world.saved_ids.insert(172, gorim);
        world.relink_saved_effect_creators();
        assert_eq!(world.kept_effects(corpse)[0].creator, gorim);
    }

    #[test]
    fn effect_payload_survives_application_enumeration_and_serialized_reload() {
        use crate::script::funcs_effect::effect_cell;
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable::{Float, Int, Object, String as Text, Vector};

        let mut w = crate::world::test_world();
        let who = w.create_fake_pc();
        let mut host = DaHost::dao(&mut w);
        let effect = invoke(&mut host, "Effect", vec![Int(1028)]);
        for (setter, args) in [
            ("SetEffectInteger", vec![Int(0), Int(18)]),
            ("SetEffectEngineInteger", vec![Int(0), Int(-19)]),
            ("SetEffectEngineFloat", vec![Int(2), Float(1.5)]),
            (
                "SetEffectEngineVector",
                vec![Int(17), Vector([0.0, -0.5, 12.0])],
            ),
            ("SetEffectEngineObject", vec![Int(2), Object(who)]),
            (
                "SetEffectEngineObject",
                vec![Int(3), Object(ObjectId::INVALID)],
            ),
            ("SetEffectObject", vec![Int(1), Object(who)]),
            (
                "SetEffectString",
                vec![Int(1), Text("monster_talent_brood".into())],
            ),
            ("SetEffectAnimation", vec![Int(2047)]),
            ("SetEffectFlags", vec![Int(17)]),
        ] {
            let mut params = vec![effect.clone()];
            params.extend(args);
            invoke(&mut host, setter, params);
        }
        invoke(
            &mut host,
            "Engine_ApplyEffectOnObject",
            vec![
                Int(2),
                effect,
                Object(who),
                Float(12.0),
                Object(who),
                Int(90099),
            ],
        );
        let check = |w: &mut World, owner, referenced| {
            let mut host = DaHost::dao(w);
            let effects = invoke(&mut host, "GetEffects", vec![Object(owner), Int(1028)]);
            let handle = effects.as_array().unwrap().borrow()[0].clone();
            assert_eq!(
                invoke(&mut host, "GetEffectInteger", vec![handle.clone(), Int(0)]),
                Int(18)
            );
            assert_eq!(
                invoke(&mut host, "GetEffectObject", vec![handle.clone(), Int(1)]),
                Object(referenced)
            );
            assert_eq!(
                invoke(&mut host, "GetEffectObject", vec![handle.clone(), Int(0)]),
                Object(ObjectId(0))
            );
            assert_eq!(
                invoke(&mut host, "GetEffectString", vec![handle.clone(), Int(1)]),
                Text("monster_talent_brood".into())
            );
            assert_eq!(
                invoke(&mut host, "GetEffectAnimation", vec![handle.clone()]),
                Int(2047)
            );
            assert_eq!(
                invoke(&mut host, "GetEffectFlags", vec![handle.clone()]),
                Int(17)
            );
            assert_eq!(
                invoke(&mut host, "GetEffectDurationType", vec![handle.clone()]),
                Int(2)
            );
            let effect = effect_cell(&handle).unwrap().borrow();
            let engine = &effect.payload.engine;
            assert_eq!(engine.integers.get(&0), Some(&-19));
            assert_eq!(engine.floats.get(&2), Some(&1.5));
            assert_eq!(engine.vectors.get(&17), Some(&[0.0, -0.5, 12.0]));
            assert_eq!(engine.objects.get(&2), Some(&referenced));
            assert_eq!(engine.objects.get(&3), Some(&ObjectId::INVALID));
        };
        check(&mut w, who, who);
        let mut root = Record::new();
        root.set(EFFECT_LIST, effect_list(&w.saved_effects(who)));
        let bytes = aurora::gff4_write::write(&root, *b"SAVE", *b"V1.1").unwrap();
        let decoded = crate::das::parse(&bytes).unwrap();
        let Some(Value::List(_, written)) = decoded.get(EFFECT_LIST) else {
            panic!("effect list")
        };
        let Value::Struct(effect) = &written[0] else {
            panic!("effect")
        };
        let Some(Value::Struct(engine)) = effect.get(EFFECT_ENGINE) else {
            panic!("engine block")
        };
        assert_eq!(
            engine.get(PARAM_OBJECTS),
            Some(&Value::List(
                FieldType::Uint32,
                vec![
                    Value::Uint32(0),
                    Value::Uint32(0),
                    Value::Uint32(who.0),
                    Value::Uint32(u32::MAX)
                ]
            ))
        );
        let mut reloaded = crate::world::test_world();
        reloaded.create_fake_pc();
        let owner = reloaded.create_fake_pc();
        assert_ne!(owner, who);
        reloaded.saved_ids.insert(who.0, owner);
        reloaded.restore_effects(owner, &read_effect_list(&decoded), None);
        check(&mut reloaded, owner, owner);
    }

    #[test]
    #[ignore = "needs original Slot_1 in DAO_SAVES"]
    fn original_effect_payloads_round_trip_through_live_creatures() {
        use std::collections::BTreeMap;
        // Slot_1 has an active slow, a named floor-pad area, a positioned visual, a stun
        // and a death with animation 250. Check both DTA1 blocks, including empty lists.
        const IDS: [i32; 5] = [266, 369, 649, 30860, 31163];
        fn visit(value: &Value, found: &mut BTreeMap<i32, Record>) {
            match value {
                Value::Struct(r) | Value::Generic(r) => {
                    if let Some(id) = r.get(EFFECT_ID).and_then(int_of) {
                        if IDS.contains(&(id as i32)) {
                            found.insert(id as i32, r.clone());
                        }
                    }
                    for (_, value) in r.fields() {
                        visit(value, found);
                    }
                }
                Value::List(_, values) => {
                    for value in values {
                        visit(value, found);
                    }
                }
                _ => {}
            }
        }
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_SAVES").unwrap());
        let raw =
            crate::das::parse(&std::fs::read(dir.join("Slot_1/savegame.das")).unwrap()).unwrap();
        let mut original = BTreeMap::new();
        visit(&Value::Struct(raw), &mut original);
        assert_eq!(original.len(), IDS.len());
        let mut w = crate::world::test_world();
        for (&id, raw) in &original {
            let owner = w.create_fake_pc();
            let saved = SavedEffect::of_record(raw);
            w.restore_effects(owner, std::slice::from_ref(&saved), None);
            let mut root = Record::new();
            root.set(EFFECT_LIST, effect_list(&w.saved_effects(owner)));
            let bytes = aurora::gff4_write::write(&root, *b"SAVE", *b"V1.1").unwrap();
            let decoded = crate::das::parse(&bytes).unwrap();
            let actual = read_effect_list(&decoded)
                .into_iter()
                .find(|e| e.id == id)
                .unwrap()
                .record();
            for label in [
                EFFECT_ANIMATION,
                EFFECT_PRIORITY,
                EFFECT_FLAGS,
                EFFECT_ENGINE,
                EFFECT_PARAMS,
            ] {
                assert_eq!(
                    actual.get(label),
                    raw.get(label),
                    "effect {id}, field {label}"
                );
            }
            if id == 266 {
                use crate::script::host::{testing::invoke, DaHost};
                use crate::world::{object_type, Object};
                use nwscript::Variable;
                let area = w.insert(Object::new(object_type::AREA, "floor"));
                w.saved_ids.insert(saved.objects[0].0, area);
                let wearer = w.create_fake_pc();
                w.restore_effects(wearer, std::slice::from_ref(&saved), None);
                let mut host = DaHost::dao(&mut w);
                let effects = invoke(
                    &mut host,
                    "GetEffects",
                    vec![Variable::Object(wearer), Variable::Int(VISUAL_EFFECT)],
                );
                let visual = effects.as_array().unwrap().borrow()[0].clone();
                let result = invoke(&mut host, "GetVisualEffectLocation", vec![visual.clone()]);
                let point = crate::script::funcs_query::location_of(&result).unwrap();
                assert_eq!(point.area, area);
                assert_eq!(point.position, saved.payload.vectors[0]);
                assert_eq!(point.orientation, saved.payload.vectors[1]);

                invoke(
                    &mut host,
                    "SetEffectObject",
                    vec![visual.clone(), Variable::Int(0), Variable::Object(wearer)],
                );
                let attached = w.object_mut(wearer).unwrap();
                attached.area = Some(area);
                attached.position = [9.0, 2.0, 7.0];
                let mut host = DaHost::dao(&mut w);
                let result = invoke(&mut host, "GetVisualEffectLocation", vec![visual]);
                let point = crate::script::funcs_query::location_of(&result).unwrap();
                assert_eq!(point.area, area);
                assert_eq!(point.position, [9.0, 2.0, 7.0]);
                assert_eq!(point.orientation, [0.0, 1.0, 0.0]);
            }
            if id == 31163 {
                assert_eq!(w.rules.creatures[&owner].effects.speed_factor(), 1.2);
            }
        }
    }

    #[test]
    fn a_worn_belts_all_attributes_bonus_is_one_record() {
        // Pass 405: the real Slot_4 belt (`gen_im_acc_blt_and`) holds its "all attributes" bonus as one effect with
        // property -1000 and the amount, not as six records (the port wrote six, pass 390).
        use crate::rules::items::{Item, ItemProperty, ALL_ATTRIBUTES};
        use crate::rules::tables::ATTRIBUTES;
        let mut world = crate::world::test_world();
        let (pc, belt) = (ObjectId(0x500), ObjectId(0x501));
        let properties = ATTRIBUTES
            .iter()
            .map(|&attribute| ItemProperty {
                property_id: 1,
                power: 1,
                effect: MODIFY_PROPERTY,
                int0: attribute,
                float0: 2.0,
                all_attributes: true,
            })
            .collect();
        world.rules.items.insert(
            belt,
            Item {
                properties,
                ..Default::default()
            },
        );
        world
            .rules
            .creatures
            .entry(pc)
            .or_default()
            .inventory
            .equipped
            .insert(12, belt);
        let written: Vec<SavedEffect> = world
            .saved_effects(pc)
            .into_iter()
            .filter(|e| e.creator == belt)
            .collect();
        assert_eq!(written.len(), 1, "the belt's bonus is one record");
        assert_eq!(written[0].integers, vec![ALL_ATTRIBUTES]);
        assert_eq!(written[0].floats, vec![2.0]);
    }

    #[test]
    fn a_worn_items_bonus_is_counted_once_after_a_load_and_survives_a_bulk_removal() {
        use crate::rules::items::{Item, ItemProperty};
        use crate::rules::tables::WILLPOWER;
        let mut world = crate::world::test_world();
        let (pc, item, saved_item) = (ObjectId(0x500), ObjectId(0x501), 0x601);
        world.rules.items.insert(
            item,
            Item {
                properties: vec![ItemProperty {
                    property_id: 1,
                    power: 1,
                    effect: MODIFY_PROPERTY,
                    int0: WILLPOWER,
                    float0: 5.0,
                    all_attributes: false,
                }],
                ..Default::default()
            },
        );
        world
            .rules
            .creatures
            .entry(pc)
            .or_default()
            .inventory
            .equipped
            .insert(11, item);
        world.saved_ids.insert(saved_item, item);
        // The save holds the amulet's bonus as an effect of the item (creator = the item, ability 0), and the modifier.
        let saved = SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: MODIFY_PROPERTY,
            engine_duration: ITEM_EFFECT_DURATION,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId(saved_item),
            ability: 0,
            flags: 0,
            integers: vec![WILLPOWER],
            floats: vec![5.0],
            objects: vec![],
        };
        world.restore_effects(pc, &[saved], None);
        world.rules.restore_modifier(pc, WILLPOWER, 5.0);
        assert_eq!(world.rules.modifier(pc, WILLPOWER), 5.0);
        // A bulk removal through the script routines (RemoveAllEffects with nothing kept, RemoveEffectsByParameters with
        // every filter open) leaves the worn bonus in place: the exe's walker skips the duration-4 effects of a worn item
        // (0x7a0c90), and the port does not keep the bonus as an effect at all.
        {
            use crate::script::host::testing::invoke;
            use crate::script::host::DaHost;
            use nwscript::Variable;
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "RemoveAllEffects",
                vec![Variable::Object(pc), Variable::Int(0), Variable::Int(0)],
            );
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
        }
        assert_eq!(world.rules.modifier(pc, WILLPOWER), 5.0);
        // A re-save writes the bonus as the exe's list does: one effect, the item as its creator.
        let written = world.saved_effects(pc);
        assert!(written.iter().any(|e| e.kind == MODIFY_PROPERTY
            && e.creator == item
            && e.integers == [WILLPOWER]
            && e.floats == [5.0]));
        // Taking the item off lowers the stat by exactly its bonus.
        world
            .rules
            .creatures
            .get_mut(&pc)
            .expect("pc")
            .inventory
            .unequip(11);
        assert_eq!(world.rules.modifier(pc, WILLPOWER), 0.0);
    }

    /// Pass 450: a creature of an area the load takes from the save's record wears ARE items, which have no saved ids, so
    /// the bonuses its save holds come back with no creator. Such a bonus is the worn item's when the item gives the same
    /// bonus (property and amount), and then it is not kept: the item gives it again. The bonus with no worn item to give
    /// it is kept, and each worn bonus takes one saved bonus.
    #[test]
    fn a_saved_bonus_with_no_creator_is_the_worn_items_bonus_and_is_not_kept_twice() {
        use crate::rules::items::{Item, ItemProperty};
        use crate::rules::tables::WILLPOWER;
        let mut world = crate::world::test_world();
        let (pc, item) = (ObjectId(0x500), ObjectId(0x501));
        world.rules.items.insert(
            item,
            Item {
                properties: vec![ItemProperty {
                    property_id: 1,
                    power: 1,
                    effect: MODIFY_PROPERTY,
                    int0: WILLPOWER,
                    float0: 5.0,
                    all_attributes: false,
                }],
                ..Default::default()
            },
        );
        world
            .rules
            .creatures
            .entry(pc)
            .or_default()
            .inventory
            .equipped
            .insert(11, item);
        // The save's bonus of the item (its creator, the item's save id, is not a restored object) and a bonus of
        // another amount that no worn item gives: a kept effect, with no creator either.
        let bonus = |creator: ObjectId, amount: f32| SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: MODIFY_PROPERTY,
            engine_duration: ITEM_EFFECT_DURATION,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator,
            ability: 0,
            flags: 0,
            integers: vec![WILLPOWER],
            floats: vec![amount],
            objects: vec![],
        };
        let saved = [bonus(ObjectId(0x601), 5.0), bonus(ObjectId::INVALID, 3.0)];
        world.restore_effects(pc, &saved, None);
        let mut amounts: Vec<f32> = world
            .saved_effects(pc)
            .into_iter()
            .filter(|e| e.kind == MODIFY_PROPERTY && e.integers == [WILLPOWER])
            .map(|e| e.floats[0])
            .collect();
        amounts.sort_by(f32::total_cmp);
        assert_eq!(
            amounts,
            vec![3.0, 5.0],
            "the worn item's bonus is written once (by the item), and the bonus of no item is kept"
        );
    }

    #[test]
    fn dense_fills_the_missing_indices_with_zero() {
        assert_eq!(dense([(0, 3), (2, 7)].into_iter(), 0), vec![3, 0, 7]);
        assert!(dense(std::iter::empty::<(i32, i32)>(), 0).is_empty());
        assert_eq!(
            dense([(-1, 9), (MAX_PARAMS, 9)].into_iter(), 0),
            Vec::<i32>::new()
        );
    }

    #[test]
    fn a_kept_death_effect_marks_the_creature_killed_before_the_save() {
        let effect = |kind, engine_duration| SavedEffect {
            payload: Default::default(),
            id: 1,
            kind,
            engine_duration,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId(4156),
            ability: 3073,
            flags: 0,
            integers: vec![0, 0, 0, 1],
            floats: vec![],
            objects: vec![],
        };
        // Slot_5's cultist archer: a death effect with duration type 6, applied by Alistair.
        assert!(killed_before_the_save(&[effect(
            DEATH,
            KEPT_DEATH_DURATION
        )]));
        // A modify-property effect, and a death effect of another duration type, do not kill.
        assert!(!killed_before_the_save(&[effect(1012, 4)]));
        assert!(!killed_before_the_save(&[effect(DEATH, 4)]));
        assert!(!killed_before_the_save(&[]));
    }

    #[test]
    fn a_creature_is_dead_on_a_load_by_its_health_or_its_death_effect() {
        let death = SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: DEATH,
            engine_duration: KEPT_DEATH_DURATION,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId(4156),
            ability: 3073,
            flags: 999,
            integers: vec![],
            floats: vec![],
            objects: vec![],
        };
        let none: &[SavedEffect] = &[];
        // A saved zero is dead, with or without the death effect (the genlocks of Slot_14, the archer of Slot_5).
        assert!(dead_on_load(std::slice::from_ref(&death), Some(0.0)));
        assert!(dead_on_load(none, Some(0.0)));
        // A positive health is alive, even with the effect (the sloth demon's tentacles, 115 records).
        assert!(!dead_on_load(std::slice::from_ref(&death), Some(1.0)));
        assert!(!dead_on_load(std::slice::from_ref(&death), Some(493.0)));
        // No health entry: the death effect decides (the dead genlocks of the 21 saves have no entry).
        assert!(dead_on_load(std::slice::from_ref(&death), None));
        assert!(!dead_on_load(none, None));
    }

    #[test]
    fn a_record_reads_back_as_it_was_written() {
        let saved = SavedEffect {
            payload: EffectPayload {
                animation: Some(0),
                ..Default::default()
            },
            id: 5,
            kind: 1012,
            engine_duration: 4,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId(26608),
            ability: 100081,
            flags: 999,
            integers: vec![3, 0],
            floats: vec![5.0, 0.0],
            objects: vec![],
        };
        let list = effect_list(std::slice::from_ref(&saved));
        let mut root = Record::new();
        root.set(EFFECT_LIST, list);
        assert_eq!(read_effect_list(&root), vec![saved]);
    }

    #[test]
    fn a_timed_effect_keeps_its_time_in_ms() {
        // A 12.5 s effect that has run 3 s: 16616 holds 12500 (the time given) and 16618 holds 3000 (the time run).
        let saved = SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: 1012,
            engine_duration: 2,
            remaining: 9.5,
            seconds: 12.5,
            creator: ObjectId::INVALID,
            ability: 0,
            flags: 0,
            integers: vec![3],
            floats: vec![1.0],
            objects: vec![],
        };
        let list = effect_list(std::slice::from_ref(&saved));
        let Value::List(_, items) = &list else {
            panic!("an effect list");
        };
        let Value::Struct(record) = &items[0] else {
            panic!("an effect record");
        };
        assert_eq!(record.get(EFFECT_DURATION), Some(&Value::Sint32(12500)));
        assert_eq!(record.get(EFFECT_TIME_INDEX), Some(&Value::Sint32(3000)));
        assert_eq!(record.get(EFFECT_RESOURCE), Some(&Value::Sint32(-1)));
        let mut root = Record::new();
        root.set(EFFECT_LIST, list);
        let back = read_effect_list(&root);
        assert_eq!(back[0].remaining, 9.5);
        assert_eq!(back[0].seconds, 12.5);
        assert_eq!(
            back[0].spec(ObjectId::INVALID).duration,
            DurationType::Temporary
        );
        assert_eq!(back[0].spec(ObjectId::INVALID).seconds, 12.5);
    }

    /// The first owner update establishes its clock. After that a loaded effect only counts the time it has left.
    #[test]
    fn a_loaded_timed_effect_expires_when_its_time_runs_out() {
        let saved = SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: 1012,
            engine_duration: 2,
            remaining: 2.0,
            seconds: 5.0,
            creator: ObjectId::INVALID,
            ability: 0,
            flags: 0,
            integers: vec![3],
            floats: vec![1.0],
            objects: vec![],
        };
        let mut root = Record::new();
        root.set(EFFECT_LIST, effect_list(std::slice::from_ref(&saved)));
        let loaded = read_effect_list(&root);
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.restore_effects(pc, &loaded, None);
        world.tick(0.392);
        assert_eq!(
            world.rules.creatures[&pc].effects.active()[0].remaining,
            2.0
        );
        world.tick(1.9);
        assert_eq!(world.rules.creatures[&pc].effects.active().len(), 1);
        world.tick(0.2);
        assert!(world.rules.creatures[&pc].effects.active().is_empty());
    }

    /// A type-5 area effect holds its first object in 16625 and its objects in 16644; an effect of another type writes -1 in 16625 with the
    /// same objects (the real saves: a type-5 area effect's 16625 equals its first object, every other type's is -1).
    #[test]
    fn an_area_effect_writes_its_zone_as_16625() {
        let aura = SavedEffect {
            payload: EffectPayload {
                animation: Some(0),
                ..Default::default()
            },
            id: 1,
            kind: AREA_OF_EFFECT,
            engine_duration: 3,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId::INVALID,
            ability: 0,
            flags: 0,
            integers: vec![],
            floats: vec![],
            objects: vec![ObjectId(2567), ObjectId(9)],
        };
        assert_eq!(
            aura.record().get(EFFECT_RESOURCE),
            Some(&Value::Sint32(2567))
        );
        let other = SavedEffect {
            kind: 1012,
            ..aura.clone()
        };
        assert_eq!(
            other.record().get(EFFECT_RESOURCE),
            Some(&Value::Sint32(-1))
        );
        let mut root = Record::new();
        root.set(EFFECT_LIST, effect_list(&[aura.clone(), other.clone()]));
        assert_eq!(read_effect_list(&root), vec![aura, other]);
    }

    /// A timed visual plays for the time it has left, not for a permanent one's window: the 10 s visual that has run 7 s
    /// (from a creature of the save) plays for the 3 s left.
    #[test]
    fn a_timed_visual_plays_for_the_time_it_has_left() {
        let mut world = crate::world::test_world();
        let (pc, creator) = (ObjectId(0x500), ObjectId(0x501));
        world.saved_ids.insert(creator.0, creator);
        let saved = SavedEffect {
            payload: Default::default(),
            id: 1,
            kind: VISUAL_EFFECT,
            engine_duration: 2,
            remaining: 3.0,
            seconds: 10.0,
            creator,
            ability: 0,
            flags: 0,
            integers: vec![4321],
            floats: vec![],
            objects: vec![],
        };
        world.restore_visuals(pc, &[saved]);
        let visuals = world.take_restored_visuals();
        assert_eq!(visuals.len(), 1);
        assert_eq!((visuals[0].vfx, visuals[0].duration), (4321, 3.0));
    }

    /// Slot_17's hero (gaps/playthrough-blockers.md, pass 115) holds its 20 effects: each a property modifier (1012) that
    /// is permanent, the first one +5 to property 3 from creator 26608. A restore puts all 20 back into a world.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_hero_of_slot_17_loads_with_its_20_effects() {
        use crate::save_session::restore_from_tree;
        use crate::world::{object_type, test_world, Object};

        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_17/savegame.das")).unwrap();
        let restore = restore_from_tree(&crate::das::parse(&bytes).unwrap()).unwrap();
        let effects = &restore.hero.effects;
        assert_eq!(effects.len(), 20);
        assert!(effects
            .iter()
            .all(|e| e.kind == 1012 && e.remaining.is_infinite()));
        let first = &effects[0];
        assert_eq!(first.engine_duration, 4);
        assert_eq!(first.creator, ObjectId(26608));
        assert_eq!(
            first.spec(ObjectId::INVALID).property_modifier(),
            Some((3, 5.0))
        );

        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.restore_effects(pc, effects, restore.hero.appearance);
        assert_eq!(world.rules.creatures[&pc].effects.active().len(), 20);
        assert_eq!(world.effect_summary(pc).len(), 20);
    }

    /// A creature the area file made has the effects its spawn applied; the record's list replaces them (pass 703).
    #[test]
    fn a_saved_effect_list_replaces_what_the_spawn_applied() {
        use crate::rules::effects::{DurationType, EffectSpec, UPKEEP};
        let owner = ObjectId(0x100);
        let mut world = crate::world::test_world();
        let upkeep = |world: &mut World| {
            let mut spec = EffectSpec::new(UPKEEP, DurationType::Permanent, 0.0, owner);
            spec.floats.insert(0, -50.0);
            spec.ability_id = 10204;
            world
                .rules
                .creatures
                .entry(owner)
                .or_default()
                .effects
                .restore(spec, f32::INFINITY);
        };
        upkeep(&mut world);
        let saved = world.saved_effects(owner);
        // Laid over the spawn's, the saved effect makes two; replacing them keeps the one
        upkeep(&mut world);
        world.replace_effects(owner, &saved, None);
        assert_eq!(world.saved_effects(owner).len(), 1);
        // A record with none clears what the spawn applied
        world.replace_effects(owner, &[], None);
        assert!(world.saved_effects(owner).is_empty());
    }
}
