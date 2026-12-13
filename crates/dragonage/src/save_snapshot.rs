//! Writing a save from the live session: the snapshot of a [`World`] in the layout the loader reads
//! (`save_session.rs`), as a `.das` tree, and the `.das.met` beside it.
//!
//! The layout is the one the real saves show (see gaps/saves.md): the campaign's current
//! area (17101) and the hero (16002/16208), the party (16003: money, the active companions as pool
//! members with status 1, the backpack, the plot store 16400). What the port has and the real saves
//! do not is kept in one clearly named struct, `ORIGINS_PORT_STATE` (label 90000), which the game would
//! ignore as an unknown field. The area list holds one record per visited area: the current area from the
//! world, and each area the session left from `World::visited_areas` (kept by `leave_area`). Not written:
//! the pool members who are not in the party, and the variables of the areas (the port does not keep them).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use aurora::gff4_write::{Record, Value};
use aurora::Result;
use nwscript::ObjectId;

use crate::das::{self, label as L};
use crate::game_state::GLOBAL;
use crate::rules::tables::{PropertyKind, HEALTH, LEVEL};
use crate::save_effects::{
    effect_list, EFFECT_ABILITY, EFFECT_LIST, EFFECT_PARAMS, EFFECT_TYPE, PARAM_FLOATS, PARAM_INTS,
    PORT_APPEARANCE,
};
use crate::save_events::{self, SavedEvent};
use crate::save_session::{
    area_record, int_of, same_template, tactics_of, CreatureSave, PlaceableSave, SavedAbilities,
    SavedItem, APPROVAL_OBJECT, APPROVAL_TEXT, APPROVAL_VALUE, AREA_CREATURES, AREA_LIST,
    AREA_PLACEABLES, AREA_STORES, AREA_TAG, CAPACITY, CONTAINER_ITEMS, EQUIPMENT_ACTIVE_SET,
    ITEM_ABILITY, ITEM_DROPPABLE, ITEM_STACK, ITEM_TEMPLATE, ITEM_VFX_PROPERTY, NEW_ITEM_ID,
    NO_ITEM_PROPERTY, OBJECT_ID, PARTY_APPROVAL_LIST, PARTY_NEW_ITEM_LIST, PARTY_RECIPES,
    PARTY_SEEN_LINES, SCRIPT_VARS, SPAWNED_INDEX, STAT_DERIVED, STAT_FLAGS, STAT_NO_BASE,
    STAT_NO_CURRENT, STORE_GOLD, STORE_ITEMS, STORE_MARK_DOWN, STORE_MARK_UP, STORE_MAX_BUY,
    STORE_NO_BUY_A, STORE_NO_BUY_B, TACTICS, TEMPLATE,
};
use crate::world::World;

/// Worn slots and the other weapon set, as (slot, item) pairs.
type GearSlots = Vec<(u32, ObjectId)>;

/// The campaign's resource name in a single-player save.
pub const CAMPAIGN_RESOURCE: &str = "single player";
/// `ORIGINS_PORT_STATE`: the port's own fields (label 90000, a struct). Not in any real save.
pub const PORT_STATE: u32 = 90000;
/// `ORIGINS_PORT_VERSION` (90001, Uint32, in the port state): the port's layout version.
pub const PORT_VERSION: u32 = 90001;
/// A character's carried items (the unequipped ones), as a list of item records (`ITEM_TEMPLATE`, `ITEM_STACK`). Not in
/// any real save: the real saves hold no member's carried items in the member's record (gaps/playthrough-blockers.md, pass 115).
pub const PORT_CARRIED: u32 = 90003;
/// The version of the port's fields. Bump on a change to them. 3: the group state is in the engine's layout (the
/// campaign's group list, and each creature record's group), not in the port's own block. 4: each creature record
/// names its index in the area file (`ARE_INDEX`), so a load matches the instances exactly. 5: each character record
/// holds its carried items (`PORT_CARRIED`), and the backpack's items keep their stack sizes. 6: each creature record
/// holds its active effects (`EFFECT_LIST`, 16623) and its appearance row (`PORT_APPEARANCE`), so a load puts them back.
/// 7: every stat entry holds its base, its current and its flags (`STAT_FLAGS`), and every creature and character record
/// its appearance row (0 for none), since a list's records share one template: a layout 6 save may read a value a record
/// never had as 0 (the round trip tests in this module go through the `.das` bytes).
/// 8: area creature records hold the current SetObjectInteractive state.
/// 9: visited areas retain their named entry waypoints.
/// 10: areas restored from original saves retain their authoritative audio records.
pub const PORT_LAYOUT: u32 = 10;
pub(crate) const PORT_AREA_CREATURE_INTERACTION: u32 = 8;
const PORT_VISITED_WAYPOINTS: u32 = 9;

/// The party status of a companion (`SAVEGAME_PARTYMEMBERS`), and the worn items of each character (`EQUIPMENT_ITEMS`).
const PARTY_MEMBERS: u32 = 16203;
const EQUIPMENT_ITEMS: u32 = 16219;
/// The campaign's current area and entry position (see `save_session`).
const CIF_AREA: u32 = 17101;
/// The area list of the current area (`CAMPAIGN_CIF_ENTRY_AREA_LIST`): the `.lst` that names it, else the area itself.
const CIF_AREA_LIST: u32 = 17100;
/// The install's area lists (`*al_*.lst`, a GFF3 `LST ` with an `Area_List` of `Area_Name`s; from `res-ls` of the GOG
/// install, pass 716). The exe writes the list's name for an area one names, the area's own for the rest: of the 21 real
/// saves 20 hold the area (none lists it) and Slot_9 holds `pre05al_flemeth` for `pre210ar_flemeths_hut_ext`.
const AREA_LISTS: [&str; 38] = [
    "arl01al_redcliffe_village",
    "arl02al_redcliffe_castle",
    "arl03al_fade",
    "bdc01al_commons",
    "bdc02al_slums",
    "bdn01al_nobles_quarter",
    "bdn02al_ruined_taig",
    "bdn03al_orzammar_prison",
    "bdn04al_deep_roads_outskirt",
    "bdn120ar_royal_palace",
    "bec01al_alienage",
    "bec02al_estate_exterior",
    "bec03al_estate_interior",
    "bhn01al_castle_cousland",
    "bhn02al_castle_after_siege",
    "cli03al_redcliffe_castle",
    "den02al_den_market",
    "den03al_den_elven_alienage",
    "den07al_eamon",
    "ntb01al_dalish_camp",
    "ntb02al_brecilian_forest",
    "ntb02al_brecilian_forest_2",
    "orz01al_orzammar_entrance",
    "orz02al_orzammar_commons",
    "orz03al_orzammar_nobles",
    "orz04al_orzammar_slums",
    "orz05al_orzammar_proving",
    "orz06al_orzammar_mines",
    "orz07al_ortan_taig",
    "orz08al_dead_trenches",
    "orz09al_shale_taig",
    "orz320ar_royal_palace",
    "pre01al_kings_camp",
    "pre02al_korcari_wilds",
    "pre04al_kings_camp_night",
    "pre05al_flemeth",
    "urn01al_ruined_village",
    "zz_al_debug",
];

/// The data-driven area-list index for the mounted campaign. A World made directly
/// from a nameless ResMan can still resolve the original base lists.
#[derive(Default)]
pub(crate) struct AreaLists {
    names: Option<Vec<String>>,
    by_area: std::cell::OnceCell<BTreeMap<String, String>>,
}

impl AreaLists {
    pub(crate) fn set_names(&mut self, resources: &[(String, u16)]) {
        let lst = aurora::filetype::from_extension("lst").expect("known LST type");
        let mut names: Vec<_> = resources
            .iter()
            .filter(|(_, ty)| *ty == lst)
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect();
        names.sort_unstable();
        names.dedup();
        self.names = Some(names);
        self.by_area.take();
    }

    fn for_area(&self, resources: &aurora::resman::ResMan, area: &str) -> String {
        let members = self.by_area.get_or_init(|| {
            let mut members = BTreeMap::new();
            let lst = aurora::filetype::from_extension("lst").expect("known LST type");
            let mut index = |name: &str| {
                let Ok(data) = resources.get(name, lst) else {
                    return;
                };
                let Ok(gff) =
                    aurora::gff3::Gff3::parse_expecting(&data, u32::from_be_bytes(*b"LST "))
                else {
                    return;
                };
                if let Ok(areas) = gff.top().list("Area_List") {
                    for entry in areas.iter() {
                        if let Ok(Some(area)) = entry.get_string("Area_Name") {
                            members
                                .entry(area.to_ascii_lowercase())
                                .or_insert_with(|| name.to_owned());
                        }
                    }
                }
            };
            match &self.names {
                Some(names) => names.iter().for_each(|name| index(name)),
                None => AREA_LISTS.into_iter().for_each(index),
            }
            members
        });
        members
            .get(&area.to_ascii_lowercase())
            .cloned()
            .unwrap_or_else(|| area.to_owned())
    }
}
const CIF_POSITION: u32 = 17102;
const CIF_ORIENTATION: u32 = 17103;

/// The player and party state a snapshot needs that the world does not keep.
/// The hero's look as a save holds it, kept on the world so a save written from the session keeps
/// it: the head morph (`MORP` bytes), the gender and the race. Empty until a save is loaded.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeroLook {
    pub head_morph: Vec<u8>,
    pub gender: Option<u32>,
    pub race: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    /// Time played, in seconds (`SAVEGAME_PLAYER_TIME_PLAYED`).
    pub seconds: i64,
}

/// The records a load held: the player (16002), the party (16003) and each character's record by its world id. The
/// next save writes them over again, so the fields the port has no model of are kept as the save had them (`over_base`).
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub player: Option<Record>,
    pub party: Option<Record>,
    pub characters: std::collections::HashMap<ObjectId, Record>,
    /// Saved movement commands resumed on the active party.
    pub(crate) movements: std::collections::HashMap<ObjectId, crate::actions::Handle>,
    /// Supported commands at the start of each saved waiting list, in native order.
    pub(crate) waiting_abilities: std::collections::HashMap<ObjectId, Vec<crate::actions::Handle>>,
    /// The whole save tree the load read (its root record). A save keeps the fields the port does not write from it.
    pub tree: Option<Record>,
    /// Original save records successfully restored as live spell areas. A re-save replaces these with the live state.
    pub(crate) modeled_zones: std::collections::HashSet<u32>,
    /// During a load, effects awaiting the saved ID of their source object.
    pub(crate) pending_effect_creators: Option<Vec<(ObjectId, u64, ObjectId)>>,
}

impl Loaded {
    /// The struct under `label` of the loaded root (the campaign, the game state), when the load read one.
    pub(crate) fn part(&self, label: u32) -> Option<&Record> {
        match self.tree.as_ref()?.get(label)? {
            Value::Struct(r) | Value::Generic(r) => Some(r),
            _ => None,
        }
    }

    /// The loaded area records (the area list's entries), in label order.
    fn areas(&self) -> Vec<Record> {
        let Some(list) = self.part(AREA_LIST) else {
            return Vec::new();
        };
        let mut entries: Vec<(u32, Record)> = list
            .fields()
            .iter()
            .filter_map(|(label, v)| match v {
                Value::Struct(a) | Value::Generic(a) => Some((*label, a.clone())),
                _ => None,
            })
            .collect();
        entries.sort_by_key(|(label, _)| *label);
        entries.into_iter().map(|(_, area)| area).collect()
    }
}

/// The area tag (resref) of an area record.
fn tag_of(area: &Record) -> Option<&str> {
    match area.get(AREA_TAG) {
        Some(Value::String(tag)) => Some(tag),
        _ => None,
    }
}

/// Whether two `TEMPLATE` fields name one blueprint (`same_template`), or are both absent.
fn same_template_field(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(Value::String(a)), Some(Value::String(b))) => same_template(a, b),
        (a, b) => a == b,
    }
}

/// The loaded record of the object `fresh` is (a placeable or a creature of an area): the object its saved id names, with
/// the same template (`same_template_field`). The ids are the port's when `saved_of` is given: a restored object maps
/// back to its saved id through it, and an object with no entry (one the session made, or never restored) has no loaded
/// record. None means the record's ids are the save's own (an area the session did not enter, `saved_keyed_areas`), so
/// the id is the saved id as it is. Mapping those through `saved_of` is the mis-pairing: the saved ids and the port's
/// overlap in the low numbers (the Slot_14 royal palace's creatures 778 to 928 are port ids in the city gates).
fn loaded_object<'a>(
    loaded: &'a [Value],
    fresh: &Record,
    saved_of: Option<&std::collections::HashMap<u32, u32>>,
) -> Option<&'a Record> {
    let id = fresh.get(OBJECT_ID).and_then(int_of)?;
    let saved = match saved_of {
        None => id,
        Some(map) => i64::from(*map.get(&(id as u32))?),
    };
    loaded.iter().find_map(|v| match v {
        Value::Struct(r) if r.get(OBJECT_ID).and_then(int_of) == Some(saved) => {
            same_template_field(r.get(TEMPLATE), fresh.get(TEMPLATE)).then_some(r)
        }
        _ => None,
    })
}

/// A creature's or placeable's locals as the save writes them (pass 479): the object's own (`locals`, the table the port
/// writes), laid over the loaded table by name. A loaded entry the object holds takes the object's value, a loaded entry the
/// object has no value for stays, and a local the loaded table lacks follows. The table is keyed by index, so `over_base`
/// would pair two different names that share an index. A name and a value kind make a local (the engine keeps a record
/// per type, `VariableContainer`): an int and a float of one name are two, as `TS_OVERRIDE_EQUIPMENT` is on the Alienage
/// hurlocks. Paired by name alone, the float took the int's value on the first load and save (pass 703).
fn locals_over_loaded(base: Option<&Record>, locals: &Record) -> Record {
    use crate::save_session::{SCRIPT_VAR_NAME, SCRIPT_VAR_VALUE};

    let name_of = |entry: &Record| match entry.get(SCRIPT_VAR_NAME) {
        Some(Value::String(name)) => Some(name.clone()),
        _ => None,
    };
    let object_locals: Vec<(String, Value)> = locals
        .fields()
        .iter()
        .filter_map(|(_, entry)| match entry {
            Value::Struct(e) | Value::Generic(e) => {
                Some((name_of(e)?, e.get(SCRIPT_VAR_VALUE)?.clone()))
            }
            _ => None,
        })
        .collect();
    let mut loaded: Vec<Value> = match base.and_then(|b| b.get(SCRIPT_VARS)) {
        Some(Value::Generic(table) | Value::Struct(table)) => {
            table.fields().iter().map(|(_, v)| v.clone()).collect()
        }
        _ => Vec::new(),
    };
    // Each loaded entry takes the object's value of its name and kind; one left over takes an unclaimed value of its name
    // (a local that changed type), and an object local no entry claimed follows
    let mut used = vec![false; object_locals.len()];
    let mut paired = vec![false; loaded.len()];
    for same_kind in [true, false] {
        for (k, entry) in loaded.iter_mut().enumerate() {
            let (Value::Struct(e) | Value::Generic(e)) = entry else {
                continue;
            };
            let (Some(name), Some(loaded_value)) = (name_of(e), e.get(SCRIPT_VAR_VALUE).cloned())
            else {
                continue;
            };
            if paired[k] {
                continue;
            }
            let found = object_locals.iter().enumerate().find(|(j, (n, v))| {
                !used[*j]
                    && *n == name
                    && (!same_kind
                        || std::mem::discriminant(v) == std::mem::discriminant(&loaded_value))
            });
            if let Some((j, (_, value))) = found {
                e.set(SCRIPT_VAR_VALUE, value.clone());
                used[j] = true;
                paired[k] = true;
            }
        }
    }
    let mut entries: Vec<Value> = Vec::new();
    for entry in loaded {
        match entry {
            // Untagged, as `untagged_entries`: a value that changed type must not be held to the loaded template
            Value::Struct(e) | Value::Generic(e) => entries.push(Value::Struct(untagged(&e))),
            other => entries.push(other),
        }
    }
    for (j, (name, value)) in object_locals.into_iter().enumerate() {
        if used[j] {
            continue;
        }
        let mut e = Record::new();
        e.set(SCRIPT_VAR_NAME, Value::String(name));
        e.set(SCRIPT_VAR_VALUE, value);
        entries.push(Value::Struct(e));
    }
    let mut table = Record::new();
    for (i, entry) in entries.into_iter().enumerate() {
        table.set(i as u32, entry);
    }
    table
}

/// The labels of a creature the port writes whole: its effects, which the port models (a creature the port has no effect
/// for has none, whatever the save held).
const CREATURE_CLEARED: &[u32] = &[EFFECT_LIST];

/// An area's record with each placeable and creature laid over the loaded object it came from (`loaded_object`). A
/// placeable or creature the loaded record has no match for is the port's own.
fn over_loaded_objects(
    loaded: &Record,
    mut entry: Record,
    saved_of: Option<&std::collections::HashMap<u32, u32>>,
) -> Record {
    for label in [AREA_PLACEABLES, AREA_CREATURES] {
        let cleared: &[u32] = if label == AREA_CREATURES {
            CREATURE_CLEARED
        } else {
            &[]
        };
        let Some(Value::List(kind, items)) = entry.get(label).cloned() else {
            continue;
        };
        let loaded_items: &[Value] = match loaded.get(label) {
            Some(Value::List(_, items)) => items,
            _ => &[],
        };
        let mut items: Vec<(usize, Value)> = items
            .into_iter()
            .map(|item| match &item {
                Value::Struct(fresh) => {
                    let base = loaded_object(loaded_items, fresh, saved_of);
                    // Where the loaded list holds it: the list is written in that order (below)
                    let place = base
                        .and_then(|b| {
                            loaded_items
                                .iter()
                                .position(|v| matches!(v, Value::Struct(r) if std::ptr::eq(r, b)))
                        })
                        .unwrap_or(usize::MAX);
                    // The save's own template string is kept (`genlock_axe.utc`), not the port's name for the object
                    let mut fresh = fresh.clone();
                    if let Some(template) = base.and_then(|base| base.get(TEMPLATE)) {
                        fresh.set(TEMPLATE, template.clone());
                    }
                    if label == AREA_PLACEABLES {
                        if let Some(original) =
                            base.filter(|r| !crate::save_session::legacy_placeable(r))
                        {
                            // These fields can carry native-only information. The live
                            // team, plot and lock values were restored and may have changed.
                            for key in [CAPACITY, L::SAVEGAME_OBJECT_NAME, 16602] {
                                if original.get(key).is_some() {
                                    fresh.remove(key);
                                }
                            }
                        }
                    }
                    // The locals are merged by name (`locals_over_loaded`), not by the table's index that `over_base` pairs
                    let locals = match fresh.get(SCRIPT_VARS) {
                        Some(Value::Generic(table)) => Some(table.clone()),
                        _ => None,
                    };
                    fresh.remove(SCRIPT_VARS);
                    let mut merged = over_base(base, fresh, cleared);
                    // The port models no area creature's facing: the loaded one is kept, and a creature with none (or the
                    // zeros an earlier port save wrote there, which are no rotation) has the identity, as the original
                    // rewrote it (pass 712: 457 leaves in 6 of the 14 saves; the real saves hold 3,256 identities)
                    if label == AREA_CREATURES
                        && !matches!(
                            merged.get(L::ORIENTATION),
                            Some(Value::Quaternionf(q)) if q.iter().any(|&c| c != 0.0)
                        )
                    {
                        merged.set(L::ORIENTATION, Value::Quaternionf([0.0, 0.0, 0.0, 1.0]));
                    }
                    if let Some(locals) = locals {
                        merged.set(
                            SCRIPT_VARS,
                            Value::Generic(locals_over_loaded(base, &locals)),
                        );
                    }
                    (place, Value::Struct(merged))
                }
                _ => (usize::MAX, item),
            })
            .collect();
        // The objects keep the loaded list's order, as the original writes them back (identical creatures are told apart
        // by their place in the list: 28 of Slot_14's city gates swapped their death times, ability lists and locals,
        // pass 794). One the loaded list lacks follows, in the port's order (the sort is stable).
        items.sort_by_key(|(place, _)| *place);
        let items = items.into_iter().map(|(_, item)| item).collect();
        entry.set(label, Value::List(kind, items));
    }
    entry
}

/// The followed quest and the story-so-far text are independent journal fields.
pub(crate) const JOURNAL_ACTIVE_PLOT: u32 = 16510;
pub(crate) const JOURNAL_STORY_TEXT: u32 = 16511;

pub(crate) fn saved_journal(tree: &Record) -> Option<&Record> {
    let campaign = match tree.get(L::SAVEGAME_CAMPAIGN)? {
        Value::Struct(r) | Value::Generic(r) => r,
        _ => return None,
    };
    match campaign.get(L::SAVEGAME_JOURNAL)? {
        Value::Struct(r) => Some(r),
        _ => None,
    }
}

pub(crate) fn journal_name(row: &Record, label: u32) -> &str {
    match row.get(label) {
        Some(Value::String(value)) => value,
        _ => "",
    }
}

pub(crate) fn journal_rows(journal: &Record, list: u32) -> impl Iterator<Item = &Record> {
    let rows = match journal.get(list) {
        Some(Value::List(_, rows)) => rows.as_slice(),
        _ => &[],
    };
    rows.iter().filter_map(|row| match row {
        Value::Struct(row) => Some(row),
        _ => None,
    })
}

fn journal_descends_from<'a>(
    hierarchy: &[(&'a str, &'a str)],
    mut parent: &'a str,
    ancestor: &str,
) -> bool {
    // Bound the walk for saves with cyclic or missing parent records.
    for _ in 0..=hierarchy.len() {
        if parent.is_empty() {
            return false;
        }
        if parent == ancestor {
            return true;
        }
        let Some(&(_, next)) = hierarchy.iter().find(|(quest, _)| *quest == parent) else {
            return false;
        };
        parent = next;
    }
    false
}

fn apply_journal_closure(journal: &mut Record, closure: &crate::game_state::JournalClosure) {
    let Some(Value::List(_, rows)) = journal.get_mut(16505) else {
        return;
    };
    let Some(index) = rows.iter().position(
        |row| matches!(row, Value::Struct(row) if journal_name(row, 16510) == closure.resref),
    ) else {
        return;
    };
    let Value::Struct(row) = &mut rows[index] else {
        return;
    };
    if closure.mark_complete {
        row.set(16523, Value::Uint8(1));
    }
    if closure.archive {
        row.set(16540, Value::Uint8(255));
        let entry = rows.remove(index);
        if let Some(Value::List(_, completed)) = journal.get_mut(16506) {
            completed.push(entry);
        }
    }
}

/// The journal record (`SAVEGAME_JOURNAL`) with the quests of `changes` entered as the exe's add enters them (0x6f5040, read in
/// pass 703; the layout is the real saves'): a started quest is appended to the active list (16505) with `Completed` 0 and
/// `QuestUpdated` 1. A completed child keeps its place in the active parent's list, with `Completed` 1. When a top-level
/// quest closes, its live descendant rows move with it to list 16506 with `QuestUpdated` 255. A top-level quest names its
/// plot group (`QuestGroup`), a child its parent quest (`ParentPlot`). The area tag (16512) is the shown step's flag area
/// (`area_location_tag`, checked against the real lists in `the_real_saves_journal_lists_against_the_derived_journal`); the offer id (16541) is empty
/// in every real entry. The order of the complete list is the order of completion (checked across the 21 saves: a later
/// save's new entries all follow the earlier save's list).
pub(crate) fn journal_with_changes(
    journal: &Record,
    changes: &[&crate::plot::JournalQuest],
) -> Record {
    const ACTIVE: u32 = 16505;
    const COMPLETE: u32 = 16506;
    const TITLE: u32 = 16507;
    const TEXT: u32 = 16508;
    const PARENT: u32 = 16509;
    const RESREF: u32 = 16510;
    const QUEST_COMPLETED: u32 = 16523;
    const GROUP: u32 = 16524;
    const UPDATED: u32 = 16540;
    let mut out = journal.clone();
    let list = |label: u32| match out.get(label) {
        Some(Value::List(kind, items)) => (*kind, items.clone()),
        _ => (aurora::gff4::FieldType::Struct, Vec::new()),
    };
    let (active_kind, mut active) = list(ACTIVE);
    let (complete_kind, mut complete) = list(COMPLETE);
    let template = active
        .first()
        .or(complete.first())
        .and_then(|v| match v {
            Value::Struct(r) => Some(r.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let resref_of = |v: &Value| match v {
        Value::Struct(r) => match r.get(RESREF) {
            Some(Value::String(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    let mut archived_roots = Vec::new();
    for q in changes {
        if complete.iter().any(|e| resref_of(e) == q.resref) {
            continue;
        }
        let position = active.iter().position(|e| resref_of(e) == q.resref);
        let old = position.map(|i| active.remove(i));
        let mut e = match old {
            Some(Value::Struct(r)) => r,
            _ => {
                let mut fresh = template.clone();
                fresh.set(16541, Value::String(String::new()));
                fresh
            }
        };
        e.set(16512, Value::String(q.area_tag.clone()));
        let (parent, group) = if q.parent.ends_with("_plot_group") {
            (String::new(), q.parent.clone())
        } else {
            (q.parent.clone(), String::new())
        };
        let under_current_parent = !parent.is_empty()
            && !complete.iter().any(|row| resref_of(row) == parent)
            && (active.iter().any(|row| resref_of(row) == parent)
                || changes.iter().any(|quest| quest.resref == parent));
        let archive = q.completed && !under_current_parent;
        if archive {
            archived_roots.push(q.resref.as_str());
        }
        e.set(TITLE, Value::TlkString(q.name_strref, String::new()));
        e.set(TEXT, Value::TlkString(q.description_strref, String::new()));
        e.set(PARENT, Value::String(parent));
        e.set(RESREF, Value::String(q.resref.clone()));
        e.set(QUEST_COMPLETED, Value::Uint8(u8::from(q.completed)));
        e.set(GROUP, Value::String(group));
        e.set(UPDATED, Value::Uint8(if archive { 255 } else { 1 }));
        if archive {
            complete.push(Value::Struct(e));
        } else {
            active.insert(position.unwrap_or(active.len()), Value::Struct(e));
        }
    }
    if !archived_roots.is_empty() {
        let hierarchy: Vec<_> = active
            .iter()
            .filter_map(|entry| match entry {
                Value::Struct(row) => Some((journal_name(row, RESREF), journal_name(row, PARENT))),
                _ => None,
            })
            .collect();
        let archive: Vec<_> = active
            .iter()
            .map(|entry| match entry {
                Value::Struct(row) => archived_roots
                    .iter()
                    .any(|root| journal_descends_from(&hierarchy, journal_name(row, PARENT), root)),
                _ => false,
            })
            .collect();
        let mut retained = Vec::with_capacity(active.len());
        for (mut entry, archive) in active.into_iter().zip(archive) {
            if archive {
                if let Value::Struct(row) = &mut entry {
                    row.set(UPDATED, Value::Uint8(255));
                }
                complete.push(entry);
            } else {
                retained.push(entry);
            }
        }
        active = retained;
    }
    out.set(ACTIVE, Value::List(active_kind, active));
    out.set(COMPLETE, Value::List(complete_kind, complete));
    out
}

/// The area record the port writes for the area `tag`, laid over the loaded record of that area: its objects over the
/// loaded ones (`over_loaded_objects`), and every field the port has no model of kept. An area the save did not hold is
/// the port's record.
fn over_loaded_area(
    loaded: &[Record],
    tag: &str,
    entry: Record,
    saved_of: Option<&std::collections::HashMap<u32, u32>>,
    modeled_zones: &std::collections::HashSet<u32>,
) -> Record {
    let Some(base) = loaded.iter().find(|r| tag_of(r) == Some(tag)) else {
        // An area the save did not hold takes the template every real save writes its areas with ([`AREA_TEMPLATE_TAG`]).
        // Without a name the writer gave it the schema template holding the most of its fields, which was the trigger
        // record's, and the original read the port's new areas as tagless trigger records and dropped their creatures
        // and placeables (pass 726: 15 of 15 areas of a Fade save, its re-save held 1 area; the re-saves of passes 712
        // to 716 held 1 to 8 such areas each: 902 903 904 905 907 952 953 1906 1912 2902). The loaded areas' own tag was
        // taken before, which is no help when the loaded save has none (an older port save: tag 0 in every one of its
        // areas, so a chain of port saves kept the trigger template).
        let mut entry = entry;
        entry.set_tag(AREA_TEMPLATE_TAG);
        tag_new_triggers(&mut entry);
        return entry;
    };
    // The loaded area's sound records hold the exe's own ids and states: they stay
    let mut entry = entry;
    if base.get(crate::save_area_sounds::AREA_SOUNDS).is_some() {
        entry.remove(crate::save_area_sounds::AREA_SOUNDS);
    }
    let entry = over_loaded_objects(base, entry, saved_of);
    let entry = aligned_waypoints(base, entry);
    let mut entry = aligned_triggers(base, entry);
    tag_new_triggers(&mut entry);
    let entry = with_area_aoes(base, entry, modeled_zones);
    let mut entry = over_base(Some(base), entry, &[crate::save_aoe::AREA_AOES]);
    entry.set_tag(AREA_TEMPLATE_TAG);
    entry
}

/// The template tag every area record of the real saves has (`ARE1`: 61 of 61 areas of Slot_5, and every area of all 21
/// saves and of the original's re-saves, which also hold the trigger-shaped records `TRGR` it made of the port's tagless
/// ones).
const AREA_TEMPLATE_TAG: u32 = 0x4152_4531;

/// The template tag of a trigger record (`TRGR`: the commonest of the four trigger templates of the real saves, `TRAM`, `TRAR`,
/// `TRAV` and `TRGR`, 385 of 927 trigger records in Slot_5; the tag the original's re-saves name the trigger-shaped records it
/// made of the port's tagless ones).
const TRIGGER_TEMPLATE_TAG: u32 = 0x5452_4752;

/// A trigger record the port writes new (an area the save did not hold, a trigger its loaded record lacks) has no template;
/// the writer then gave it the schema template holding the most of its fields, a store's (`SavegameStore*` and the object
/// fields), and the original's re-save of Redcliffe's village held those triggers with the store fields and none of its
/// own (pass 726: `arl170ar_general_store`, `arl190ar_windmill`; the saves written after the fix hold the trigger fields,
/// and none of the store ones, in the original's re-save of 9531). It is written with [`TRIGGER_TEMPLATE_TAG`].
fn tag_new_triggers(entry: &mut Record) {
    use crate::save_session::AREA_TRIGGERS;
    let Some(Value::Struct(table)) = entry.get(AREA_TRIGGERS).cloned() else {
        return;
    };
    let mut out = Record::new();
    for (label, value) in table.fields() {
        out.set(
            *label,
            match value {
                Value::Struct(t) if t.tag() == 0 => {
                    let mut t = t.clone();
                    t.set_tag(TRIGGER_TEMPLATE_TAG);
                    Value::Struct(t)
                }
                other => other.clone(),
            },
        );
    }
    entry.set(AREA_TRIGGERS, Value::Struct(out));
}

/// The area's waypoints in the loaded record's order. The original keeps the order its own area object holds them in, which
/// is neither the area file's nor the port's id order (Slot_2's Ostagar camp by night: 211 waypoints of the same tags and
/// places, 280 position leaves differing by their place in the list, pass 794). Each loaded waypoint takes the unused port
/// waypoint of its tag nearest to it; a port waypoint no loaded one claims follows.
fn aligned_waypoints(base: &Record, mut entry: Record) -> Record {
    use crate::save_session::AREA_WAYPOINTS;
    let (Some(Value::List(kind, loaded)), Some(Value::List(_, fresh))) =
        (base.get(AREA_WAYPOINTS), entry.get(AREA_WAYPOINTS))
    else {
        return entry;
    };
    let key = |v: &Value| match v {
        Value::Struct(r) => Some((
            match r.get(crate::save_session::PLACEABLE_TAG) {
                Some(Value::String(t)) => t.clone(),
                _ => String::new(),
            },
            match r.get(crate::das::label::POSITION) {
                Some(Value::Vector3f(p)) => *p,
                _ => [0.0; 3],
            },
        )),
        _ => None,
    };
    let mut fresh: Vec<Option<Value>> = fresh.iter().cloned().map(Some).collect();
    let mut out = Vec::with_capacity(fresh.len());
    for old in loaded {
        let Some((tag, at)) = key(old) else {
            continue;
        };
        let distance = |v: &Value| {
            key(v)
                .filter(|(t, _)| *t == tag)
                .map(|(_, p)| (0..3).map(|i| (p[i] - at[i]).powi(2)).sum::<f32>())
        };
        let best = fresh
            .iter()
            .enumerate()
            .filter_map(|(i, v)| Some((i, distance(v.as_ref()?)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, _)) = best {
            out.extend(fresh[i].take());
        }
    }
    out.extend(fresh.into_iter().flatten());
    let kind = *kind;
    entry.set(AREA_WAYPOINTS, Value::List(kind, out));
    entry
}

/// The area's triggers keyed as the loaded record keys them: each written trigger takes the index of the loaded trigger
/// of its template and place, so `over_base` lays it over its own record (its geometry and sounds, which the port does not
/// write). Keyed in the port's order, Slot_7's lair put each trigger over another's record: their geometry and sound
/// lists moved to other triggers. A trigger the loaded record does not hold comes after the loaded ones.
fn aligned_triggers(base: &Record, mut entry: Record) -> Record {
    use crate::save_session::{match_records, trigger_list, AREA_TRIGGERS, TRIGGER_MATCH_METRES};
    let loaded = trigger_list(base);
    let records: Vec<Value> = match entry.get(AREA_TRIGGERS) {
        Some(Value::Struct(table)) if !loaded.is_empty() => {
            table.fields().iter().map(|(_, v)| v.clone()).collect()
        }
        _ => return entry,
    };
    let written = trigger_list(&entry);
    let port: Vec<(&str, [f32; 3])> = written
        .iter()
        .map(|t| (t.template.as_str(), t.position))
        .collect();
    let saved: Vec<(&str, [f32; 3])> = loaded
        .iter()
        .map(|t| (t.template.as_str(), t.position))
        .collect();
    let matching = match_records(&port, &saved, TRIGGER_MATCH_METRES);
    // The loaded trigger records, in the order `trigger_list` reads them
    let raw: Vec<&Record> = match base.get(AREA_TRIGGERS) {
        Some(Value::Struct(table) | Value::Generic(table)) => table
            .fields()
            .iter()
            .filter_map(|(_, v)| match v {
                Value::Struct(t) | Value::Generic(t) => Some(t),
                _ => None,
            })
            .collect(),
        Some(Value::List(_, items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::Struct(t) | Value::Generic(t) => Some(t),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut table = Record::new();
    for &(i, j) in &matching.pairs {
        let mut record = records[i].clone();
        // The locals are laid over the loaded ones by name and kind, as an area creature's are (`locals_over_loaded`):
        // `over_base` pairs a table by index, and the port leaves out a local still at its declared default, so a
        // trigger's locals came back shifted (pass 703: `lot100tr_gen_ambient` lost its AMBIENT_ANIM_FREQ_OVERRIDE and
        // wrote AMBIENT_TARGET_FILTER twice, in 10 census saves)
        if let (Value::Struct(t), Some(old)) = (&mut record, raw.get(j)) {
            if let Some(Value::Generic(locals)) = t.get(SCRIPT_VARS).cloned() {
                t.set(
                    SCRIPT_VARS,
                    Value::Generic(locals_over_loaded(Some(old), &locals)),
                );
            }
        }
        table.set(j as u32, record);
    }
    for (k, &i) in matching.objects_left.iter().enumerate() {
        table.set((loaded.len() + k) as u32, records[i].clone());
    }
    entry.set(AREA_TRIGGERS, Value::Struct(table));
    entry
}

/// Replace restored zones in their original slots, preserving the order of native
/// heartbeat targets. Expired zones disappear, and newly created zones follow.
fn with_area_aoes(
    base: &Record,
    mut entry: Record,
    modeled: &std::collections::HashSet<u32>,
) -> Record {
    use crate::save_aoe::{is_port_zone, records, AREA_AOES};
    let id = |r: &Record| {
        r.get(crate::save_session::OBJECT_ID)
            .and_then(int_of)
            .map(|id| id as u32)
    };
    let mut live = entry.get(AREA_AOES).map(records).unwrap_or_default();
    let mut items = Vec::new();
    if let Some(loaded) = base.get(AREA_AOES) {
        for old in records(loaded) {
            let old_id = id(old);
            if let Some(i) =
                old_id.and_then(|wanted| live.iter().position(|zone| id(zone) == Some(wanted)))
            {
                items.push(Value::Struct(live.remove(i).clone()));
            } else if !is_port_zone(old) && !old_id.is_some_and(|id| modeled.contains(&id)) {
                items.push(Value::Struct(old.clone()));
            }
        }
    }
    items.extend(live.into_iter().cloned().map(Value::Struct));
    entry.remove(crate::save_aoe::AREA_AOES);
    if !items.is_empty() {
        entry.set(
            crate::save_aoe::AREA_AOES,
            Value::List(aurora::gff4::FieldType::Struct, items),
        );
    }
    entry
}

/// The labels a character's record holds only when it has the field (the port writes them when there is one): a field the
/// loaded record had and the port does not is removed. The stat sheet's ability lists are in the stat sheet (16209, and
/// `over_base` looks at its fields too).
const CHARACTER_CLEARED: &[u32] = &[
    L::SAVEGAME_SPELLS,
    L::SAVEGAME_ABILITIES,
    L::SAVEGAME_SKILLS,
    EFFECT_LIST,
    PORT_CARRIED,
    TACTICS,
];
/// The fields every party record of the 21 real saves holds with one value (147 records): the body bag (none), the
/// level-up flag (-1), can change equipment, controllable, trackable, interactive, items scaled, rank (100), max items and
/// money (-1), the looping animation (1), has a tactics table, the team (-1), not a ghost, not a statue.
const NEW_CHARACTER_CONSTANTS: &[u32] = &[
    16458, 16600, 16456, 16463, 16459, 16474, 16612, 16226, 16212, 16256, 16821, 16453,
];
/// The values of `NEW_CHARACTER_CONSTANTS` in the real saves' types (read from Slot_5's pool members in pass 712, the 161
/// pool records of the 21 saves agree except the equipment flags, 0 for 12 of them): controllable, body bag (none), level-up
/// flag (-1), can change equipment, trackable, interactive, items scaled, rank 100, max items and money (-1), the looping
/// animation (1), has a tactics table, the team (-1).
const NEW_CHARACTER_DEFAULTS: [(u32, Value); 12] = [
    (16458, Value::Uint8(1)),
    (16600, Value::Uint32(u32::MAX)),
    (16456, Value::Sint8(-1)),
    (16463, Value::Uint8(1)),
    (16459, Value::Uint8(1)),
    (16474, Value::Uint8(1)),
    (16612, Value::Uint32(100)),
    (16226, Value::Sint32(-1)),
    (16212, Value::Sint32(-1)),
    (16256, Value::Uint32(1)),
    (16821, Value::Uint8(1)),
    (16453, Value::Sint32(-1)),
];
const HEARTBEAT_INTERVAL: u32 = 16475;
const OBJECT_EVENT_SCRIPT: u32 = 16221;
const APPEARANCE_TYPE: u32 = 16321;
const IMMORTAL: u32 = 16220;
const APPEARANCE_ORIGINAL_TYPE: u32 = 16327;

/// `n` in the kind of number `like` is (the file's type for the field).
fn same_kind(like: &Value, n: f64) -> Value {
    match like {
        Value::Uint8(_) => Value::Uint8(n as u8),
        Value::Sint8(_) => Value::Sint8(n as i8),
        Value::Uint16(_) => Value::Uint16(n as u16),
        Value::Sint16(_) => Value::Sint16(n as i16),
        Value::Uint32(_) => Value::Uint32(n as u32),
        Value::Sint32(_) => Value::Sint32(n as i32),
        Value::Uint64(_) => Value::Uint64(n as u64),
        Value::Sint64(_) => Value::Sint64(n as i64),
        Value::Float32(_) => Value::Float32(n as f32),
        Value::Float64(_) => Value::Float64(n),
        other => other.clone(),
    }
}

/// How far (m) a character can move while still keeping its unmodeled native queue records.
const QUEUE_KEPT_METRES: f32 = 0.05;
/// The active flag (`SAVEGAME_OBJECT_ACTIVE`, 16201). An available companion can be inactive.
const OBJECT_ACTIVE: u32 = 16201;
/// The campaign's creature time before decay (16499), and its plot actions (16840) with the enabled switch (16841).
const CREATURE_TIME_BEFORE_DECAY: u32 = 16499;
const PLOT_ACTIONS: u32 = 16840;
/// The party's leader and selected character (object ids, 16278 and 16270), and the plot list (16401, by plot GUID).
const PARTY_LEADER: u32 = 16278;
const SELECTED_CHARACTER: u32 = 16270;
const PLOT_LIST: u32 = 16401;
const PLOT_GUID: u32 = 16402;
/// The party's fields the port writes only when there is a leader.
/// `SAVEGAME_RUN_IN_DRIVE_MODE` (16294) of the party.
const RUN_IN_DRIVE_MODE: u32 = 16294;
/// The party's item storage list (16288) and the campaign's pending ambient dialog list (16530).
const PARTY_ITEM_STORAGE: u32 = 16288;
use crate::save_story_so_far::AMBIENT_DIALOGS;
const PARTY_CLEARED: &[u32] = &[PARTY_LEADER];

impl World {
    /// Merge the real active and complete records with quests changed by plot flags or by script on this visit.
    fn current_journal_lists(&self) -> Option<Record> {
        let (plots, _) = self.journal_at_load.as_ref()?;
        let now = self.readable_journal_quests(plots);
        self.journal_lists_for(&now)
    }

    fn journal_base(&self) -> Option<&Record> {
        self.game
            .journal
            .loading_records
            .as_ref()
            .or_else(|| self.loaded.tree.as_ref().and_then(saved_journal))
    }

    fn journal_lists_for(&self, quests: &[crate::plot::JournalQuest]) -> Option<Record> {
        let (_, at_load) = self.journal_at_load.as_ref()?;
        let changes = crate::plot::journal_changes(at_load, quests);
        let base = self.journal_base();
        if base.is_some()
            && changes.is_empty()
            && self.game.active_plot.is_empty()
            && self.game.journal.story_text.is_none()
            && self.game.journal.groups.is_empty()
            && self.game.journal.closures.is_empty()
        {
            return None;
        }
        let mut journal = match base {
            Some(base) => journal_with_changes(base, &changes),
            None => {
                let mut blank = Record::new();
                blank.set(JOURNAL_ACTIVE_PLOT, Value::String(String::new()));
                journal_with_changes(&blank, &changes)
            }
        };
        for closure in &self.game.journal.closures {
            apply_journal_closure(&mut journal, closure);
        }
        Some(journal)
    }

    pub(crate) fn place_journal_quests(&self, quests: &mut [crate::plot::JournalQuest]) {
        let live = self.journal_lists_for(quests);
        let Some(journal) = live.as_ref().or_else(|| self.journal_base()) else {
            return;
        };
        let tabs: std::collections::HashMap<_, _> = [(16505, false), (16506, true)]
            .into_iter()
            .flat_map(|(label, archived)| {
                journal_rows(journal, label).map(move |row| (journal_name(row, 16510), archived))
            })
            .collect();
        for quest in quests {
            quest.archived = tabs.get(quest.resref.as_str()).copied();
        }
    }

    /// Handler 846 searches a registered group or a single active quest. A top-level completion archives
    /// its active descendants; an individually completed child stays in the active list until its parent closes.
    pub(crate) fn close_journal_quests(&mut self, name: &str) {
        self.ensure_journal_baseline();
        let Some(mut journal) = self.current_journal_lists() else {
            return;
        };
        let group = self.game.journal.groups.iter().any(|g| g.resref == name);
        let targets: Vec<String> = journal_rows(&journal, 16505)
            .filter(|row| journal_name(row, if group { 16524 } else { 16510 }) == name)
            .map(|row| journal_name(row, 16510).to_owned())
            .collect();
        for target in targets {
            let current: Vec<_> = journal_rows(&journal, 16505)
                .map(|r| (journal_name(r, 16510), journal_name(r, 16509)))
                .collect();
            let Some(&(_, parent)) = current.iter().find(|(resref, _)| *resref == target) else {
                continue;
            };
            let archive = parent.is_empty();
            let mut closures = Vec::new();
            for &(resref, ancestor) in &current {
                let matched = resref == target;
                if !matched && !(archive && journal_descends_from(&current, ancestor, &target)) {
                    continue;
                }
                closures.push(crate::game_state::JournalClosure {
                    resref: resref.to_owned(),
                    mark_complete: matched,
                    archive,
                });
            }
            let followed =
                if self.game.active_plot.is_empty() && !self.game.journal.cleared_followed_quest {
                    journal_name(&journal, JOURNAL_ACTIVE_PLOT)
                } else {
                    &self.game.active_plot
                };
            if archive && followed == target {
                self.game.active_plot.clear();
                self.game.journal.cleared_followed_quest = true;
            }
            for closure in closures {
                apply_journal_closure(&mut journal, &closure);
                self.game.journal.closures.push(closure);
            }
        }
    }

    /// The name the save gives as the area list of `area`: the install's `.lst` that holds it, else `area` itself.
    pub(crate) fn area_list_of(&self, area: &str) -> String {
        self.area_lists.for_area(&self.resources, area)
    }

    /// The session as a save tree. `clock` is what the frontend keeps (time played). Fails when the
    /// module has no hero (no game is running).
    pub fn snapshot(&self, clock: Clock) -> Result<Record> {
        // The ids the save writes: each object a save gave the port under the save's id (see `write_ids`)
        let ids = self.write_ids();
        let hero = self
            .hero()
            .ok_or_else(|| aurora::Error::NotFound("save: no hero in the session".into()))?;
        let hero_object = self
            .object(hero)
            .ok_or_else(|| aurora::Error::NotFound("save: the hero is missing".into()))?;
        let area = self
            .current_area()
            .and_then(|a| self.object(a))
            .map(|o| o.resref.clone())
            .unwrap_or_default();

        let mut campaign = Record::new();
        campaign.set(
            L::SAVEGAME_CAMPAIGN_RESOURCE,
            Value::String(self.campaign_resource.clone()),
        );
        campaign.set(CIF_AREA, Value::String(area.clone()));
        // The area list is the area's own (a save with no current area keeps the loaded one: `over_base`)
        if !area.is_empty() {
            campaign.set(CIF_AREA_LIST, Value::String(self.area_list_of(&area)));
        }
        // The entry place is the controlled character's (Slot_7, Morrigan controlled: the input and the original's
        // re-save both hold her position, the port wrote the hero's)
        let entry = self
            .party_leader()
            .and_then(|lead| self.object(lead))
            .unwrap_or(hero_object);
        campaign.set(CIF_POSITION, Value::Vector3f(entry.position));
        // The entry facing is a direction (a 3-vector in the game's files: the character's local +Y in the world, as all
        // 21 real saves hold it beside its quaternion)
        let [x, y, z, w] = entry.orientation;
        campaign.set(
            CIF_ORIENTATION,
            Value::Vector3f([
                2.0 * (x * y - w * z),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z + w * x),
            ]),
        );
        // The module's script variables (the campaign's VarTable, 17000): the siege's counters and flags are
        // module locals as well as the area's (the restore reads them back, see `restore_plots_and_variables`).
        if let Some(module) = self.module().and_then(|m| self.object(m)) {
            let vars = crate::save_session::script_variables_of(&module.saved_vars());
            campaign.set(
                crate::save_session::SCRIPT_VARS,
                Value::Generic(remap_record(
                    &crate::save_session::script_variables_table(&vars),
                    &ids,
                )),
            );
        }

        // The max time before a creature decays (SetCreaturesGlobalMaxTimeBeforeDecay) and the plot actions' switch
        // (SetPlotActionsEnabled), as the scripts set them. A value the session set none of keeps the loaded one.
        if let Some(decay) = self.script.ui.creatures_max_decay {
            campaign.set(CREATURE_TIME_BEFORE_DECAY, Value::Sint32(decay));
        }
        let loaded_actions =
            self.loaded
                .part(L::SAVEGAME_CAMPAIGN)
                .and_then(|c| match c.get(PLOT_ACTIONS)? {
                    Value::Struct(r) | Value::Generic(r) => Some(r),
                    _ => None,
                });
        if let Some(actions) = self.plot_actions_record(loaded_actions) {
            campaign.set(PLOT_ACTIONS, Value::Struct(actions));
        }

        // The pending ambient dialog (16530: owner, speaker, dialog, line): all 21 saves hold the list, one of them one entry.
        // The conversations the play layer runs (pass 799); the list is empty with none
        campaign.set(AMBIENT_DIALOGS, self.ambient_dialog_list(&ids));

        let hero_char = remap_record(&self.character_record(hero, true), &ids);
        let mut player = Record::new();
        self.area_map_view.write(&mut player);
        player.set(
            L::SAVEGAME_PLAYER_TIME_PLAYED,
            Value::Sint32(clock.seconds as i32),
        );

        let mut party = Record::new();
        party.set(L::SAVEGAME_MONEY, Value::Sint32(self.party_gold()));
        // The active companions (status 1), the ones left in camp (status 2) and the pool members that are in neither
        // (status 3, see `character_record`): a camp companion is in no area and not in the party, and a pool member
        // (one who left the party) is in no party either, so the party's list alone would drop them from the save.
        let mut members = self.followers();
        for id in self
            .pool_members()
            .into_iter()
            .chain(self.in_camp_followers())
        {
            if !members.contains(&id) {
                members.push(id);
            }
        }
        // The party manager persists the ordered approval entries, even for followers outside the active party.
        let approvals = self
            .approvals
            .iter()
            .map(|approval| {
                let mut entry = Record::new();
                entry.set(APPROVAL_OBJECT, Value::Sint32(approval.id as i32));
                entry.set(APPROVAL_VALUE, Value::Sint32(approval.approval));
                entry.set(
                    APPROVAL_TEXT,
                    Value::TlkString(approval.description.unwrap_or(0), String::new()),
                );
                Value::Struct(entry)
            })
            .collect();
        party.set(PARTY_APPROVAL_LIST, list(approvals));
        // The `Visibility` 2 lines said so far (16503), in the order they were said
        party.set(
            PARTY_SEEN_LINES,
            Value::List(
                aurora::gff4::FieldType::Uint32,
                self.plot_flags()
                    .heard_lines()
                    .iter()
                    .map(|&strref| Value::Uint32(strref))
                    .collect(),
            ),
        );
        // The learned recipes (16227): when the party knows none the loaded list stays (`over_base`)
        let recipes = self.known_recipe_ids();
        if !recipes.is_empty() {
            party.set(
                PARTY_RECIPES,
                Value::List(
                    aurora::gff4::FieldType::Uint32,
                    recipes
                        .into_iter()
                        .map(|id| Value::Uint32(id as u32))
                        .collect(),
                ),
            );
        }
        // The party's new items (16290), by the item's object id (16289): a load marks the backpack items with those ids
        let new_items: Vec<Value> = self
            .new_items()
            .iter()
            .filter(|&&id| self.contains(id) && !self.is_default_ammunition(id))
            .map(|&id| {
                let mut entry = Record::new();
                entry.set(NEW_ITEM_ID, Value::Sint32(id.0 as i32));
                Value::Struct(entry)
            })
            .collect();
        party.set(PARTY_NEW_ITEM_LIST, list(new_items));
        let pool: Vec<Value> = members
            .into_iter()
            .map(|id| Value::Struct(self.character_record(id, false)))
            .collect();
        party.set(L::SAVEGAME_PARTYPOOLMEMBERS, list(pool));
        // The leader cell (SetPartyLeader), as the object's id; the real saves hold it as a Uint32 here.
        if let Some(leader) = self.script.party_leader.filter(|&id| self.contains(id)) {
            party.set(L::SAVEGAME_PARTY_LEADER, Value::Uint32(leader.0));
        }
        // The plot items (blueprint `Plot`) are a list of their own (16211) in the real saves, not part of the backpack
        // (16210): a load maps the party's new items (16290) to them through that list.
        let (plot, backpack): (Vec<ObjectId>, Vec<ObjectId>) = self
            .backpack()
            .all()
            .partition(|&item| crate::script::funcs_query::is_plot_of(self, item));
        for (label, items) in [
            (L::SAVEGAME_BACKPACK, backpack),
            (L::SAVEGAME_PLOTITEMS, plot),
        ] {
            party.set(label, self.party_item_records(label, items));
        }
        party.set(L::SAVEGAME_PLOT_MANAGER, Value::Struct(self.plot_store()));
        // The backpack's capacity (the leader's MaxInventory), over the loaded party record, so the rest of it stays.
        party.set(
            CAPACITY,
            Value::Sint32(self.party_capacity(self.loaded.party.as_ref())),
        );
        // Run in drive mode (16294): 1 in all 21 real saves, 0 in a port save (the original then walked the party instead of
        // running it); a loaded save's value is kept (`over_base`)
        if self
            .loaded
            .party
            .as_ref()
            .is_none_or(|loaded| loaded.get(RUN_IN_DRIVE_MODE).is_none())
        {
            party.set(RUN_IN_DRIVE_MODE, Value::Sint32(1));
        }
        // The party's item storage (16288: item, owner, slot, weapon set; 16284 to 16287): the list is in all 21 saves and empty
        // in all of them, so the port writes it empty (GUESSED: the original's use of it, items parked away from a member, is
        // not seen in any save); a loaded list is kept
        if self
            .loaded
            .party
            .as_ref()
            .is_none_or(|loaded| loaded.get(PARTY_ITEM_STORAGE).is_none())
        {
            party.set(
                PARTY_ITEM_STORAGE,
                Value::List(aurora::gff4::FieldType::Struct, Vec::new()),
            );
        }
        // The party UI flags every real save holds: the picker's GUI status (Uint32), the quickbar lock and the backpack
        // sort (Uint8); the live values (`UiState`) go over the loaded ones.
        let ui = &self.script.ui;
        party.set(
            crate::save_session::PARTY_PICKER_STATUS,
            Value::Uint32(ui.party_picker_status.max(0) as u32),
        );
        party.set(
            crate::save_session::QUICKBAR_LOCKED,
            Value::Uint8(u8::from(ui.quickbar_locked)),
        );
        party.set(
            crate::save_session::BACKPACK_SORT,
            Value::Uint8(ui.backpack_sort),
        );
        let party = remap_record(&party, &ids);
        let mut party = over_base(self.loaded.party.as_ref(), party, PARTY_CLEARED);
        // The selected character is the one the player controls now (the load selected the saved one)
        if let Some(lead) = self.party_leader() {
            party.set(SELECTED_CHARACTER, Value::Uint32(write_id(&ids, lead.0)));
        }

        let mut port = Record::new();
        port.set(PORT_VERSION, Value::Uint32(PORT_LAYOUT));
        // The world timer: the saved queue's times are on it (see `saved_queue`), as is the game state's timer below
        let timer = self.world_timer_ms();
        port.set(PORT_CLOCK, Value::Sint64(timer));

        // The hostile pairs of groups (SetGroupHostility): set by the area's first entry, which a load does not run
        // again, so the campaign's group list holds them (the engine's layout; see `save_session::group_list`).
        let mut pairs: Vec<(i32, i32)> = self
            .script
            .factions
            .iter()
            .filter(|(_, &hostile)| hostile == 1)
            .map(|(&pair, _)| pair)
            .collect();
        pairs.sort_unstable();
        campaign.set(
            crate::save_session::GROUP_LIST,
            crate::save_session::group_list(
                &pairs,
                &self
                    .loaded
                    .part(L::SAVEGAME_CAMPAIGN)
                    .map(crate::save_session::group_ids_of)
                    .unwrap_or_default(),
            ),
        );

        // The world map's pin states (the Wide Open World's) are a field of the campaign record, as the real saves lay it
        // out (`save_session::world_map_states` reads them there). The load restores them over the file's, so a pin the
        // scripts activated is still active after a save (gaps/playthrough-blockers.md, pass 176).
        let pins = self.script.ui.world_map.wide_open_pin_states();
        let alt = self.script.ui.world_map.alt_pin_states();
        if !pins.is_empty()
            || alt.is_some()
            || !self.script.ui.world_map.player_locations.is_empty()
        {
            campaign.set(
                L::SAVEGAME_WORLDMAP,
                Value::Struct(remap_record(
                    &world_map_record(
                        &pins,
                        alt,
                        &self.script.ui.world_map.save_extras(),
                        self.loaded.part(L::SAVEGAME_CAMPAIGN),
                    ),
                    &ids,
                )),
            );
        }

        // The save tree is the loaded one: every field the port does not write is kept as the save had it (the areas the
        // session did not enter, the journal, the story so far, the world database), and the port's records are laid over
        // the parts it models (`over_base`).
        let mut root = self.loaded.tree.clone().unwrap_or_default();
        if self.game.int_set(GLOBAL, "CheatUsed") == Some(1) {
            if root.get(L::SAVEGAME_VERSION).is_none() {
                root.set(
                    L::SAVEGAME_VERSION,
                    Value::Struct(crate::das::savegame_version()),
                );
            }
            if let Some(Value::Struct(version)) = root.get_mut(L::SAVEGAME_VERSION) {
                if let Some(flag @ Value::Uint8(_)) = version.get_mut(L::SAVEGAME_VERSION_FLAGS) {
                    *flag = Value::Uint8(1);
                }
            }
        }
        // The quests started and completed since the load go into the loaded journal's lists
        if let Some(mut written) = self.current_journal_lists() {
            if !self.game.active_plot.is_empty() || self.game.journal.cleared_followed_quest {
                written.set(
                    JOURNAL_ACTIVE_PLOT,
                    Value::String(self.game.active_plot.clone()),
                );
            }
            if let Some(text) = &self.game.journal.story_text {
                written.set(
                    JOURNAL_STORY_TEXT,
                    Value::TlkString(text.strref, text.text.clone()),
                );
            }
            if !self.game.journal.groups.is_empty() {
                let groups = self
                    .game
                    .journal
                    .groups
                    .iter()
                    .map(|group| {
                        let mut row = Record::new();
                        row.set(16526, Value::String(group.resref.clone()));
                        row.set(16527, Value::Uint8(u8::from(group.expanded_current)));
                        row.set(16528, Value::Uint8(u8::from(group.expanded_completed)));
                        row.set(16529, Value::Uint16(group.priority));
                        Value::Struct(row)
                    })
                    .collect();
                written.set(16525, Value::List(aurora::gff4::FieldType::Struct, groups));
            }
            campaign.set(L::SAVEGAME_JOURNAL, Value::Struct(written));
        }
        // A new campaign has no followed quest until a quest is registered or the player selects one.
        if campaign.get(L::SAVEGAME_JOURNAL).is_none()
            && self
                .loaded
                .part(L::SAVEGAME_CAMPAIGN)
                .is_none_or(|c| c.get(L::SAVEGAME_JOURNAL).is_none())
        {
            let mut journal = Record::new();
            journal.set(JOURNAL_ACTIVE_PLOT, Value::String(String::new()));
            campaign.set(L::SAVEGAME_JOURNAL, Value::Struct(journal));
        }
        // The journal's destinations and conversation log: the loaded ones, then what this session added
        let destinations = &self.game.journal.destinations;
        let conversations = &self.script.ui.conversations;
        if !destinations.is_empty() || !conversations.is_empty() {
            let mut journal = match campaign.get(L::SAVEGAME_JOURNAL) {
                Some(Value::Struct(j)) => j.clone(),
                _ => self
                    .loaded
                    .tree
                    .as_ref()
                    .and_then(saved_journal)
                    .cloned()
                    .unwrap_or_default(),
            };
            if !destinations.is_empty() {
                journal.set(
                    crate::save_journal_tables::DESTINATIONS,
                    crate::save_journal_tables::destinations_value(destinations),
                );
            }
            if !conversations.is_empty() {
                journal.set(
                    crate::save_journal_tables::CONVERSATIONS,
                    crate::save_journal_tables::conversations_value(conversations),
                );
            }
            campaign.set(L::SAVEGAME_JOURNAL, Value::Struct(journal));
        }
        let mut campaign = over_base(self.loaded.part(L::SAVEGAME_CAMPAIGN), campaign, &[]);
        if let Some((map, pin)) = &self.script.ui.world_map.selected_pin {
            if let Some(Value::Struct(world_map) | Value::Generic(world_map)) =
                campaign.get_mut(L::SAVEGAME_WORLDMAP)
            {
                align_selected_pin(world_map, map, pin);
            }
        }
        root.set(L::SAVEGAME_CAMPAIGN, Value::Struct(campaign));
        // The area list holds one record per visited area: the current one from the world (see
        // `area_save_objects`), each other one from the cache `leave_area` kept. The load matches the current
        // area's objects to its record, and an area with no record keeps its spawned objects. Each written area is laid
        // over the loaded record of the same resref; the areas the save held and the port writes no record of are kept.
        // The labels are 0..n.
        let loaded_areas = self.loaded.areas();
        let restored_audio_areas: Vec<_> = loaded_areas
            .iter()
            .filter_map(tag_of)
            .filter(|name| self.saved_area_audio(name).is_some())
            .map(|name| Value::String(name.to_owned()))
            .collect();
        if !restored_audio_areas.is_empty() {
            port.set(
                crate::save_area_sounds::PORT_RESTORED_AUDIO_AREAS,
                Value::List(aurora::gff4::FieldType::String, restored_audio_areas),
            );
        }
        let mut entries: Vec<Record> = Vec::new();
        let no_ids: std::collections::HashMap<u32, u32> = Default::default();
        let mut written: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (name, (placeables, creatures)) in &self.visited_areas {
            if *name != area {
                let mut record = area_record(name, placeables, creatures);
                let original_class = || {
                    crate::save_session::current_area_entry(self.loaded.tree.as_ref()?, name)?
                        .get(crate::save_session::AREA_MIN_CREATURE_IMPORTANCE)
                        .and_then(int_of)
                };
                if let Some(class) = self
                    .visited_detail_classes
                    .get(name)
                    .copied()
                    .or_else(|| original_class().map(|v| v as i32))
                {
                    record.set(
                        crate::save_session::AREA_MIN_CREATURE_IMPORTANCE,
                        Value::Sint32(class),
                    );
                }
                if let Some(stores) = self.visited_stores.get(name) {
                    record.set(
                        AREA_STORES,
                        list(stores.iter().cloned().map(Value::Struct).collect()),
                    );
                }
                if let Some(triggers) = self.visited_triggers.get(name) {
                    crate::save_session::set_area_triggers(&mut record, triggers);
                }
                if let Some(waypoints) = self.visited_waypoints.get(name) {
                    if !waypoints.is_empty() {
                        record.set(
                            crate::save_session::AREA_WAYPOINTS,
                            list(waypoints.iter().cloned().map(Value::Struct).collect()),
                        );
                    }
                }
                if let Some(sounds) = self.area_sounds_value(name, false) {
                    record.set(crate::save_area_sounds::AREA_SOUNDS, sounds);
                }
                // The area's own variables (its VarTable), as the current area's record writes them below.
                if let Some(vars) = self.visited_area_vars.get(name) {
                    let mut container = nwscript::VariableContainer::default();
                    for (var, value) in vars {
                        container.set(var.clone(), value.clone());
                    }
                    let vars = crate::save_session::script_variables_of(&container);
                    record.set(
                        crate::save_session::SCRIPT_VARS,
                        Value::Generic(crate::save_session::script_variables_table(&vars)),
                    );
                }
                // An area the session did not enter keeps the save's ids (`saved_keyed_areas`). An area it left maps its port
                // ids through the translation made when it was left (`visited_saved_ids`), not the ids the objects have now.
                let ids = if self.saved_keyed_areas.contains(name) {
                    None
                } else {
                    Some(self.visited_saved_ids.get(name).unwrap_or(&no_ids))
                };
                self.write_exploration_map(&mut record, name);
                entries.push(over_loaded_area(
                    &loaded_areas,
                    name,
                    record,
                    ids,
                    &self.loaded.modeled_zones,
                ));
                written.insert(name.clone());
            }
        }
        if !area.is_empty() {
            let (placeables, creatures) = self.area_save_objects();
            let mut record = area_record(&area, &placeables, &creatures);
            if let Some(class) = self
                .current_area()
                .and_then(|id| self.game.int_set(id, "LoadedCreatureDetail"))
            {
                record.set(
                    crate::save_session::AREA_MIN_CREATURE_IMPORTANCE,
                    Value::Sint32(class),
                );
            }
            crate::save_session::set_area_triggers(&mut record, &self.area_save_triggers());
            if let Some(sounds) = self.area_sounds_value(&area, true) {
                record.set(crate::save_area_sounds::AREA_SOUNDS, sounds);
            }
            // The live persistent AOEs of the area (`save_aoe`); the loaded area's own AOEs are kept by `over_loaded_area`
            if let Some(id) = self.current_area {
                let zones: Vec<Value> = self
                    .zone_saves(id)
                    .iter()
                    .map(|zone| Value::Struct(crate::save_aoe::zone_record(zone)))
                    .collect();
                if !zones.is_empty() {
                    record.set(
                        crate::save_aoe::AREA_AOES,
                        Value::List(aurora::gff4::FieldType::Struct, zones),
                    );
                }
            }
            // The area's own script variables (its VarTable, 17000): AREA_COUNTER_1 to 3 and the do-once flags.
            if let Some(object) = self.current_area.and_then(|id| self.object(id)) {
                let vars = crate::save_session::script_variables_of(&object.saved_vars());
                record.set(
                    crate::save_session::SCRIPT_VARS,
                    Value::Generic(crate::save_session::script_variables_table(&vars)),
                );
            }
            record.set(
                AREA_STORES,
                list(
                    self.store_records()
                        .into_iter()
                        .map(Value::Struct)
                        .collect(),
                ),
            );
            // The waypoints (16015) with their map notes. A list the area file gives no waypoint to is not written, so a
            // loaded record of it stays.
            let waypoints = self.waypoint_records();
            if !waypoints.is_empty() {
                record.set(
                    crate::save_session::AREA_WAYPOINTS,
                    list(waypoints.into_iter().map(Value::Struct).collect()),
                );
            }
            // The area object's own id (label 23): the save's queue names the area as a target (the
            // army's 50009 loop), and the load maps that id to the restored area object.
            if let Some(id) = self.current_area {
                record.set(crate::save_session::OBJECT_ID, Value::Sint32(id.0 as i32));
            }
            self.write_exploration_map(&mut record, &area);
            entries.push(over_loaded_area(
                &loaded_areas,
                &area,
                remap_record(&record, &ids),
                None,
                &self.loaded.modeled_zones,
            ));
            written.insert(area.clone());
        }
        // The areas the save held that the port wrote no record of (the ones the session did not enter): as loaded.
        for base in loaded_areas {
            if !tag_of(&base).is_some_and(|tag| written.contains(tag)) {
                entries.push(base);
            }
        }
        let mut areas = Record::new();
        for (label, entry) in entries.into_iter().enumerate() {
            areas.set(label as u32, Value::Struct(entry));
        }
        // The area list is a generic of records (the file's form), so each area keeps its own template
        root.set(L::SAVEGAME_AREALIST, Value::Generic(areas));
        let mut player = over_base(self.loaded.player.as_ref(), player, &[]);
        // The hero record already incorporates the loaded fields. Merging it again
        // would restore intentionally removed state, such as an expired action.
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero_char));
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        root.set(L::SAVEGAME_PARTYLIST, Value::Struct(party));
        root.set(PORT_STATE, Value::Struct(port));
        // The game state as the save had it, with the queue the port holds (`with_queue` replaces the loaded queue)
        let mut game = self
            .loaded
            .part(save_events::GAME_STATE)
            .cloned()
            .unwrap_or_else(Record::new);
        // The world timer runs on from the loaded one (it was written back as loaded, so the clock stood still)
        let mut world_timer = Record::new();
        world_timer.set(
            L::SAVEGAME_WORLD_TIMER_DAY,
            Value::Uint32((timer as u64 / DAY_MS) as u32),
        );
        world_timer.set(
            L::SAVEGAME_WORLD_TIMER_TIME,
            Value::Uint32((timer as u64 % DAY_MS) as u32),
        );
        game.set(L::SAVEGAME_WORLD_TIMER, Value::Struct(world_timer));
        root.set(
            save_events::GAME_STATE,
            Value::Struct(save_events::with_queue(
                game,
                &remap_events(self.saved_queue(), &ids),
            )),
        );
        self.write_item_flags(&mut root, &ids);
        self.write_missing_port_waypoints(&mut root);
        self.write_story_so_far(&mut root);
        Ok(root)
    }

    /// Older port saves omitted WPT1 when the area had been left. The original then loads the
    /// destination's remembered area but cannot resolve its entry tag. Recover those authored rows.
    fn write_missing_port_waypoints(&self, root: &mut Record) {
        use crate::save_session::AREA_WAYPOINTS;
        let old_port = match self.loaded.part(PORT_STATE) {
            Some(port) => port.get(PORT_VERSION).and_then(int_of).unwrap_or(0),
            None => return,
        };
        if old_port >= i64::from(PORT_VISITED_WAYPOINTS) {
            return;
        }
        let mut used = std::collections::HashSet::new();
        collect_object_ids(root, &mut used);
        // The writer compacts these into ordinary native object IDs with the rest of the save.
        let mut ids = (0x5000_0000..ObjectId::INVALID.0).filter(|id| !used.contains(id));
        let Some(Value::Generic(areas)) = root.get_mut(L::SAVEGAME_AREALIST) else {
            return;
        };
        for index in 0..areas.fields().len() as u32 {
            let Some(Value::Struct(area)) = areas.get_mut(index) else {
                continue;
            };
            if matches!(area.get(AREA_WAYPOINTS), Some(Value::List(_, rows)) if !rows.is_empty()) {
                continue;
            }
            let Some(name) = tag_of(area) else {
                continue;
            };
            let Ok(waypoints) = crate::area::authored_waypoints(&self.resources, name) else {
                continue;
            };
            let rows: Vec<_> = waypoints
                .into_iter()
                .zip(&mut ids)
                .map(|(waypoint, id)| {
                    Value::Struct(waypoint.note().save_record(
                        id,
                        &waypoint.tag,
                        waypoint.position,
                        waypoint.orientation,
                        waypoint.map_note_enabled,
                    ))
                })
                .collect();
            if !rows.is_empty() {
                area.set(AREA_WAYPOINTS, list(rows));
            }
        }
    }

    /// The original saves modifiers supplied solely by gear, effects or passive abilities too.
    /// An Ostagar raid soldier's armour, for example, has no assigned base or script modifier.
    fn saved_stat_ids(&self, id: ObjectId) -> BTreeSet<i32> {
        let Some(creature) = self.rules.creatures.get(&id) else {
            return BTreeSet::new();
        };
        let mut ids: BTreeSet<_> = creature
            .bases
            .keys()
            .chain(creature.current.keys())
            .chain(creature.modifier_offset.keys())
            .copied()
            .collect();
        // A new character's class supplies these bases in memory. The native loader reads them
        // from stat rows; without those rows a reloaded character loses its attack and defense.
        for stat in [crate::rules::tables::ATTACK, crate::rules::tables::DEFENSE] {
            if self.rules.base(id, stat) != 0.0 {
                ids.insert(stat);
            }
        }
        for property in self.rules.tables().properties.values() {
            if matches!(
                property.kind,
                PropertyKind::Attribute | PropertyKind::Depletable
            ) && !ids.contains(&property.id)
                && self.rules.modifier_for_save(id, property.id) != 0.0
            {
                ids.insert(property.id);
            }
        }
        ids
    }

    /// The native Attribute writer (0x79ca00) includes its raw modifier even when it is zero;
    /// replacing a saved nonzero modifier must clear that field when merging with the loaded record.
    fn saved_modifier(&self, id: ObjectId, stat: i32) -> Option<f32> {
        let modifier = self.rules.modifier_for_save(id, stat);
        let has_modifier = self.rules.tables().property(stat).is_some_and(|def| {
            matches!(def.kind, PropertyKind::Attribute | PropertyKind::Depletable)
        });
        (has_modifier || modifier != 0.0).then_some(modifier)
    }

    /// Defaults supplied from the instance and its UTP on first entry. An
    /// existing native record retains its own values in `over_loaded_objects`.
    fn initial_placeable_fields(&self, id: ObjectId, object: &crate::world::Object) -> Record {
        use crate::script::funcs_query::{blueprint_int, is_plot_of};
        let mut fields = Record::new();
        if let Some(maximum) = self.placeable_max_health(id) {
            fields.set(
                crate::save_session::OBJECT_MAX_HEALTH,
                Value::Sint32(maximum),
            );
        }
        fields.set(CAPACITY, Value::Sint32(96));
        fields.set(
            crate::save_session::TEAM_ID,
            Value::Sint32(object.team.unwrap_or(-1)),
        );
        fields.set(16250, Value::Uint8(u8::from(is_plot_of(self, id))));
        let lock = object
            .overrides
            .placeable_fields
            .pick_lock
            .unwrap_or_else(|| blueprint_int(self, id, "PickLock"));
        fields.set(16258, Value::Sint32(lock));
        let name = if object.name.is_empty() {
            Value::TlkString(
                object.loc_name.str_ref,
                object
                    .loc_name
                    .strings
                    .first()
                    .map(|(_, text)| text.clone())
                    .unwrap_or_default(),
            )
        } else {
            Value::TlkString(u32::MAX, object.name.clone())
        };
        fields.set(L::SAVEGAME_OBJECT_NAME, name);
        // Body bags name a dead creature. Ordinary placeables have no loot source.
        if object.resref != crate::save_session::BODY_BAG {
            fields.set(16602, Value::Uint32(u32::MAX));
        }
        fields
    }

    /// The current area's placeables and creatures as the save records them. The hero and the party are saved as
    /// party members, not here; a creature that is down is not listed (its body bag is, as a placeable).
    pub(crate) fn area_save_objects(&self) -> (Vec<PlaceableSave>, Vec<CreatureSave>) {
        let kinds = self.ability_types();
        let party = self.party();
        // The companions the camp left are saved as pool members (`snapshot`), not as the area's creatures
        let camp = self.in_camp_followers();
        let hero = self.hero();
        let mut placeables = Vec::new();
        let mut creatures = Vec::new();
        for id in self.area_instances() {
            let Some(object) = self.object(id) else {
                continue;
            };
            if object.object_type & crate::world::object_type::PLACEABLE != 0 {
                let items = self
                    .inventory_of(id)
                    .map(|inventory| {
                        inventory
                            .carried
                            .iter()
                            .filter(|&&item| !self.is_default_ammunition(item))
                            .filter_map(|&item| {
                                let template = self.object(item)?.resref.clone();
                                let stack =
                                    self.creation.items.get(&item).map_or(1, |info| info.stack);
                                Some((template, stack, i32::from(self.droppable_flag(item))))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                placeables.push(PlaceableSave {
                    id: id.0,
                    tag: object.tag.clone(),
                    template: object.resref.clone(),
                    state: i64::from(object.overrides.placeable_state.unwrap_or(0)),
                    useable: i64::from(object.usable),
                    active: i64::from(object.active),
                    health: self.placeable_health(id).map(i64::from),
                    orientation: Some(if object.orientation == [0.0; 4] {
                        [0.0, 0.0, 0.0, 1.0]
                    } else {
                        object.orientation
                    }),
                    initial_fields: self.initial_placeable_fields(id, object),
                    trap_detected: self.trap_detected(id),
                    position: object.position,
                    items,
                    variables: crate::save_session::script_variables_of(&object.saved_vars()),
                });
            } else if object.object_type & crate::world::object_type::CREATURE != 0
                && !party.contains(&id)
                && !camp.contains(&id)
                && Some(id) != hero
                // A creature that is down and left a body bag is the bag (not a record). A corpse a save held, and a body
                // with no bag (nothing to loot, `World::spawn_body_bag`), are kept as records with their death effect, as
                // the engine's saves keep them (Slot_3: Ostagar's ten dead ridge soldiers, no bag).
                && (!self.is_down(id)
                    || self.is_restored_corpse(id)
                    || !self.creation.body_bags.contains_key(&id))
            {
                // Only a health that was set is written: an untouched creature has none (its blueprint's, full)
                // (a corpse the save held keeps its own: the loaded record's sheet is laid under the port's, and an authored
                // corpse has a null one)
                let current_health = self
                    .rules
                    .creatures
                    .get(&id)
                    .and_then(|c| c.current.get(&HEALTH).copied())
                    .filter(|_| !self.is_restored_corpse(id));
                let creature = self.rules.creatures.get(&id);
                let stat_ids = self.saved_stat_ids(id);
                let stats = stat_ids
                    .iter()
                    .copied()
                    .filter(|stat| {
                        self.rules.is_depletable(*stat)
                            || creature.is_some_and(|c| {
                                c.bases.contains_key(stat) || c.modifier_offset.contains_key(stat)
                            })
                    })
                    .map(|stat| (stat, self.rules.base(id, stat)))
                    .collect();
                let modifiers = stat_ids
                    .iter()
                    .filter_map(|&stat| self.saved_modifier(id, stat).map(|value| (stat, value)))
                    .collect();
                let currents = stat_ids
                    .iter()
                    .copied()
                    .filter(|&stat| stat != HEALTH && self.rules.is_depletable(stat))
                    .map(|stat| {
                        let stored = creature.is_some_and(|c| c.current.contains_key(&stat));
                        (stat, self.rules.script_current(id, stat), !stored)
                    })
                    .collect();
                // The gear the creature holds now (pass 459): its worn items, the other weapon set's weapons and the set in
                // use, in the layout `area_record` writes. The loaded items the port's match is laid over (`merge_items`).
                let active = self.active_weapon_set_of(id);
                let (worn, other) = self.saved_gear_slots(id);
                let equipped: Vec<(u32, String, i32)> = worn
                    .iter()
                    .copied()
                    .map(|(slot, item)| {
                        let template = self
                            .rules
                            .items
                            .get(&item)
                            .map(|record| record.resref.clone())
                            .unwrap_or_default();
                        (slot, template, i32::from(self.droppable_flag(item)))
                    })
                    .collect();
                let other_set: Vec<(u32, String, i32, i32)> = other
                    .iter()
                    .map(|&(slot, item)| {
                        let template = self
                            .rules
                            .items
                            .get(&item)
                            .map(|record| record.resref.clone())
                            .unwrap_or_default();
                        let stack = self.creation.items.get(&item).map_or(1, |info| info.stack);
                        (slot, template, stack, i32::from(self.droppable_flag(item)))
                    })
                    .collect();
                let gear_ids: Vec<(u32, i32, u32)> = worn
                    .iter()
                    .copied()
                    .map(|(slot, item)| (slot, active, item.0))
                    .chain(other.iter().map(|&(slot, item)| (slot, 1 - active, item.0)))
                    .collect();
                // Still the blueprint's gear a load gave a record with none: the loaded (empty) list stays
                let as_loaded = self.blueprint_gear.get(&id) == Some(&self.gear_templates(id));
                let (weapon_set, equipped, gear_ids) = if as_loaded {
                    (None, Vec::new(), Vec::new())
                } else {
                    (Some(active), equipped, gear_ids)
                };
                // What the worn items hold beyond their templates (`SavedItem`): the stack, and the current VFX property: the
                // one a load kept (`ItemCurrentVFX`), else the item's on-hit property (`ItemOnHitProperty`), none for an item
                // without one
                let item_state: Vec<SavedItem> = if as_loaded {
                    Vec::new()
                } else {
                    worn.iter()
                        .copied()
                        .map(|(slot, item)| SavedItem {
                            slot,
                            stack: self.creation.items.get(&item).map_or(1, |info| info.stack),
                            vfx: self.game.int_or(
                                item,
                                "ItemCurrentVFX",
                                self.game
                                    .int_or(item, "ItemOnHitProperty", NO_ITEM_PROPERTY),
                            ),
                            ..Default::default()
                        })
                        .collect()
                };
                let record = self.rules.creatures.get(&id);
                let mut abilities =
                    split_abilities(&kinds, record.map_or(&[], |c| c.abilities.as_slice()));
                abilities.listed = record.map_or_else(Vec::new, |c| c.blueprint_abilities.clone());
                creatures.push(CreatureSave {
                    flags: self.creature_flags(id),
                    id: id.0,
                    template: object.resref.clone(),
                    tag: object.tag.clone(),
                    importance: object.importance,
                    active: i64::from(object.active),
                    // The creature's rank as it plays (the area file's or a script's, else its blueprint's: `creature_rank`)
                    // and the race its blueprint gives (`CreatureRules`); none when the port has no record
                    rank: record.map(|_| i64::from(self.creature_rank(id))),
                    race: record.map(|c| i64::from(c.race)),
                    currents,
                    current_health,
                    stats,
                    modifiers,
                    position: object.position,
                    orientation: Some(object.orientation),
                    // The group the creature has: a cached one (a script set it, or a lookup read it), else its
                    // blueprint's. Never "no group": a list of records is written with one template, and an
                    // absent label reads back as 0 (gff4_write), which the restore would keep as this creature's group.
                    group: Some(self.script.state.cached_group(id).unwrap_or_else(|| {
                        crate::script::funcs_group::blueprint_group_of(self, id)
                    })),
                    team: Some(object.team.unwrap_or(-1)),
                    looping_animation: if self.is_dead(id) {
                        object.looping_animation.or_else(|| {
                            (!self.is_restored_corpse(id))
                                .then_some(crate::save_session::DEAD_LOOPING_ANIMATION)
                        })
                    } else {
                        object.looping_animation
                    },
                    are_index: Some(object.are_index.map_or(SPAWNED_INDEX, |index| index as u32)),
                    effects: {
                        let mut effects = self.kept_effects(id);
                        if self.is_dead(id)
                            && !crate::save_effects::killed_before_the_save(&effects)
                        {
                            let mut death = crate::save_effects::kept_death_effect();
                            if let Some((animation, killer)) = object.synchronized_death {
                                death.payload.animation = Some(animation.reaction);
                                death.creator = killer;
                                death.integers = vec![animation.row, 1];
                            }
                            effects.push(death);
                        }
                        effects
                    },
                    item_effects: self.worn_bonus_effects(id),
                    weapon_set,
                    equipped,
                    other_set,
                    gear_ids,
                    item_state,
                    appearance: self.appearance_override(id),
                    // The script a `SetEventScript` gave it, as the saves spell it (no extension)
                    script: object
                        .script
                        .as_deref()
                        .filter(|_| object.script_set)
                        .map(|s| s.strip_suffix(".ncs").unwrap_or(s).to_string()),
                    abilities,
                    variables: crate::save_session::script_variables_of(&object.saved_vars()),
                });
            }
        }
        (placeables, creatures)
    }

    /// The original repository writer (0x761d10) rejects default ammunition before counting
    /// its records. Both weapon sets use the same writer.
    fn saved_gear_slots(&self, owner: ObjectId) -> (GearSlots, GearSlots) {
        let eligible = |items: Vec<(u32, ObjectId)>| {
            items
                .into_iter()
                .filter(|&(_, item)| !self.is_default_ammunition(item))
                .collect()
        };
        (
            eligible(self.equipped_of(owner)),
            eligible(self.other_set_of(owner)),
        )
    }

    /// A creature's persistent gear as (slot, template): the worn items, then the other weapon set's.
    pub(crate) fn gear_templates(&self, id: ObjectId) -> crate::world::GearTemplates {
        let (worn, other) = self.saved_gear_slots(id);
        let templates = |items: Vec<(u32, ObjectId)>| {
            items
                .into_iter()
                .map(|(slot, item)| {
                    let template = self
                        .rules
                        .items
                        .get(&item)
                        .map(|record| record.resref.clone())
                        .unwrap_or_default();
                    (slot, template)
                })
                .collect()
        };
        (templates(worn), templates(other))
    }

    /// The current area's triggers as the save records them: each one's template, place, `Active` state and locals.
    pub(crate) fn area_save_triggers(&self) -> Vec<crate::save_session::TriggerSave> {
        self.area_instances()
            .into_iter()
            .filter_map(|id| {
                let object = self.object(id)?;
                (object.object_type == crate::world::object_type::TRIGGER).then(|| {
                    crate::save_session::TriggerSave {
                        template: object.resref.clone(),
                        tag: object.tag.clone(),
                        position: object.position,
                        orientation: object.orientation,
                        geometry: self.triggers.geometry(id).to_vec(),
                        active: i64::from(object.active),
                        // The trigger's blueprint and instance values are seeds (`World::insert`): the save holds those a
                        // script or a restore set (pass 476)
                        variables: crate::save_session::script_variables_of(&object.saved_vars()),
                    }
                })
            })
            .collect()
    }

    /// Scripts and subsequent saves retain the loaded spelling, including a summon's .utc extension.
    pub(crate) fn saved_resource_name(&self, id: ObjectId) -> &str {
        let Some(object) = self.object(id) else {
            return "";
        };
        match self
            .loaded
            .characters
            .get(&id)
            .and_then(|row| row.get(L::TEMPLATERESREF))
        {
            Some(Value::String(loaded))
                if crate::save_session::same_template(loaded, &object.resref) =>
            {
                loaded
            }
            _ => &object.resref,
        }
    }

    /// One character record: the hero (`hero`) or a companion. The template, the place and the stat
    /// bases (`16209`/`16350`, by stat id) and the worn items (`16219`) are written.
    pub(crate) fn character_record(&self, id: ObjectId, is_hero: bool) -> Record {
        let object = self.object(id);
        let mut r = Record::new();
        r.set(crate::save_session::OBJECT_ID, Value::Sint32(id.0 as i32));
        r.set(
            L::TEMPLATERESREF,
            Value::String(self.saved_resource_name(id).to_owned()),
        );
        r.set(
            L::POSITION,
            Value::Vector3f(object.map(|o| o.position).unwrap_or_default()),
        );
        r.set(
            L::ORIENTATION,
            // An object the area file gave no facing holds [0; 4], not a rotation: the saves hold the identity there
            // (3256 of the real saves' area creatures; the original rewrote the zeros to it, pass 712)
            Value::Quaternionf(
                object
                    .map(|o| o.orientation)
                    .filter(|q| q.iter().any(|&c| c != 0.0))
                    .unwrap_or([0.0, 0.0, 0.0, 1.0]),
            ),
        );
        if let Some(object) = object {
            if !object.name.is_empty() || object.loc_name.str_ref != u32::MAX {
                // Fresh companions keep their blueprint name even before SetName supplies text.
                r.set(
                    L::SAVEGAME_OBJECT_NAME,
                    Value::TlkString(object.loc_name.str_ref, object.name.clone()),
                );
            }
        }
        // Travelling companions keep their active state (1 or 7). Camp and the remaining pool use 2 and 3.
        let status = match self.game.int(id, "FollowerState") {
            crate::party::FOLLOWER_IN_CAMP => 2,
            crate::party::FOLLOWER_LOCKED_ACTIVE => 7,
            _ if self.party_members().contains(&id) => 1,
            _ => 3,
        };
        r.set(PARTY_MEMBERS, Value::Sint8(status));
        r.set(
            crate::save_session::PARTY_MEMBER_SUBSTATE,
            Value::Sint32(self.game.int(id, "FollowerSubState")),
        );
        r.set(
            crate::save_session::PARTY_MEMBER_LOCKED,
            Value::Uint8(u8::from(self.game.int(id, "FollowerLocked") != 0)),
        );
        r.set(
            crate::save_session::PARTY_MEMBER_FOLLOW,
            Value::Uint8(u8::from(self.game.int_or(id, "FollowPartyLeader", 1) != 0)),
        );
        // The hero's look, as the save held it (only the decoded fields: see `HeroLook`)
        if is_hero {
            // The voice (`SetSoundSet`, the character creation's voice screen): the real saves hold the sound set resref in
            // both `PlayerSoundSet` (16951) and `DefaultSoundSet` (16952), all 21 of them
            if let Some(nwscript::Variable::String(set)) = self
                .game()
                .value(id, crate::script::funcs_sound::SOUND_SET_KEY)
            {
                if !set.is_empty() {
                    r.set(16951, Value::String(set.clone()));
                    r.set(16952, Value::String(set.clone()));
                }
            }
            let look = &self.hero_look;
            if !look.head_morph.is_empty() {
                let bytes = look.head_morph.iter().map(|&b| Value::Uint8(b)).collect();
                r.set(
                    L::SAVEGAME_HEAD_MORPH,
                    Value::List(aurora::gff4::FieldType::Uint8, bytes),
                );
            }
            // The save's gender, else the blueprint's (a new game's hero holds no look: its gender was written as 0, which
            // the original read as 1, pass 712; the real saves hold 1 and 2)
            if let Some(gender) = look
                .gender
                .map(|g| g as i32)
                .or_else(|| self.creature_gender(id))
            {
                let mut appearance = Record::new();
                appearance.set(L::SAVEGAME_APPEARANCE_GENDER, Value::Uint8(gender as u8));
                // A new game's hero holds no record to keep the appearance type from: written 0, where the blueprint has the
                // race's (2 for the Dalish elf, the real saves' dwarf 3; pass 735). A loaded hero keeps its own.
                if !self.loaded.characters.contains_key(&id) {
                    let kind = self.appearance_type(id).max(0) as u16;
                    appearance.set(APPEARANCE_TYPE, Value::Uint16(kind));
                    appearance.set(APPEARANCE_ORIGINAL_TYPE, Value::Uint16(kind));
                }
                r.set(L::SAVEGAME_APPEARANCE, Value::Struct(appearance));
            }
            // The save's race, else the hero's record (pass 724): a new game's hero holds no look, and its race was not written, so a
            // reload gave the record `Race` 0 and `GetCreatureRacialType` answered 0 (the Joining's `pre100pt_ritual` picks the
            // cutscene `pre100cs_joining_ritual_{dm,em,ef,hm,hf}` by it and played none for an elf)
            if let Some(race) = look
                .race
                .or_else(|| self.rules.creatures.get(&id).map(|c| c.race as u32))
            {
                r.set(L::CREATURE_RACE, Value::Uint32(race));
            }
        }
        let mut stats = Record::new();
        let creature = self.rules.creatures.get(&id);
        let entries: Vec<Value> = self
            .saved_stat_ids(id)
            .into_iter()
            .map(|stat| {
                // The retail reader uses field 16300 even for a property whose base the port derives.
                let base = self.rules.base(id, stat);
                let mut flags = 0u8;
                let mut e = Record::new();
                e.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(base));
                e.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(stat as u16));
                if let Some(modifier) = self.saved_modifier(id, stat) {
                    e.set(L::SAVEGAME_STATPROPERTY_MODIFIER, Value::Float32(modifier));
                }
                // A depletable stat (health, mana or stamina) keeps its current value beside its base (16302): its
                // effective one. Another stat has the current it stored, if any. A stat with none has the flag, since the
                // list's entries share one template (`STAT_FLAGS`).
                let current = if self.rules.is_depletable(stat) {
                    Some(self.rules.script_current(id, stat))
                } else {
                    creature.and_then(|c| c.current.get(&stat).copied())
                };
                match current {
                    Some(current) => {
                        e.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(current))
                    }
                    None => flags |= STAT_NO_CURRENT,
                }
                e.set(STAT_FLAGS, Value::Uint8(flags));
                Value::Struct(e)
            })
            .collect();
        stats.set(L::SAVEGAME_STATLIST, list(entries));
        // Preserve loaded trophy entries: the original's score scale differs from the port's.
        let empty = [0.0; crate::heroic::HERO_ROWS];
        let personal = self.game.heroic.per.get(&id).unwrap_or(&empty);
        stats.set(
            L::SAVEGAME_HEROIC_STATS,
            heroic_totals(
                personal,
                &[crate::heroic::POWERFUL_FOE, crate::heroic::POWERFUL_RATING],
            ),
        );
        stats.set(
            L::SAVEGAME_HEROIC_PARTY_STATS,
            heroic_totals(
                &self.game.heroic.party,
                &[
                    crate::heroic::PARTY_POWERFUL_FOE,
                    crate::heroic::PARTY_POWERFUL_RATING,
                ],
            ),
        );
        // The granted abilities (the stat sheet's lists, read back by `save_session::ability_list`) and the tactics
        // block: a save without them loses the companions' abilities and tactics on load. Each ability goes to the
        // list its AbilityType names, as the real saves hold them: spells (2) in 16305, skills (3) in 16307, the
        // rest (talents, 1) in 16306. A caster's spells in the talent list would be lost in the real game.
        let kinds = self.ability_types();
        let granted: &[i32] = self
            .rules
            .creatures
            .get(&id)
            .map_or(&[], |c| c.abilities.as_slice());
        let SavedAbilities {
            talents,
            spells,
            skills,
            listed: _,
        } = split_abilities(&kinds, granted);
        for (label, ids) in [
            (L::SAVEGAME_ABILITIES, talents),
            (L::SAVEGAME_SPELLS, spells),
            (L::SAVEGAME_SKILLS, skills),
        ] {
            if !ids.is_empty() {
                let values = ids.into_iter().map(|a| Value::Uint32(a as u32)).collect();
                stats.set(label, Value::List(aurora::gff4::FieldType::Uint32, values));
            }
        }
        // The quickbar the port holds for the character (pass 447); a character with none keeps the loaded list
        if let Some(quick) = self.saved_quickbar(id) {
            stats.set(L::SAVEGAME_QUICKSLOTS, quick);
        }
        r.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(stats));
        // The worn items, for the hero and every companion (party, camp and pool), in the real layout: POSITION is
        // (slot, weapon set, 0), and the set the creature uses is on its record (16218). The records of a list share one
        // template, so both labels are written on every character record: an empty list and 0 for none.
        let active = creature.and_then(|c| c.weapon_set).unwrap_or(0);
        // Each worn item carries its object id (label 23, as the real saves' equipment records hold it): a load maps the
        // party's new items to the items the hero or companion wears (`saved_ids`)
        let (worn_ids, other_set) = self.saved_gear_slots(id);
        let mut worn: Vec<Value> = worn_ids
            .into_iter()
            .map(|(slot, object)| {
                let mut e = Record::new();
                e.set(
                    L::POSITION,
                    Value::Vector3f([slot as f32, active as f32, 0.0]),
                );
                e.set(OBJECT_ID, Value::Sint32(object.0 as i32));
                e.set(ITEM_DROPPABLE, Value::Uint8(self.droppable_flag(object)));
                e.set(
                    ITEM_STACK,
                    Value::Sint32(self.item_stack_of(object).unwrap_or(1)),
                );
                let template = self
                    .rules
                    .items
                    .get(&object)
                    .map(|item| item.resref.clone())
                    .unwrap_or_default();
                e.set(L::TEMPLATERESREF, Value::String(template));
                Value::Struct(e)
            })
            .collect();
        let other = 1 - active;
        for (slot, item) in other_set {
            let mut e = Record::new();
            e.set(OBJECT_ID, Value::Sint32(item.0 as i32));
            e.set(
                L::POSITION,
                Value::Vector3f([slot as f32, other as f32, 0.0]),
            );
            let template = self
                .rules
                .items
                .get(&item)
                .map(|record| record.resref.clone())
                .unwrap_or_default();
            e.set(L::TEMPLATERESREF, Value::String(template));
            let stack = self.creation.items.get(&item).map_or(1, |info| info.stack);
            e.set(ITEM_STACK, Value::Sint32(stack));
            e.set(ITEM_DROPPABLE, Value::Uint8(self.droppable_flag(item)));
            worn.push(Value::Struct(e));
        }
        r.set(EQUIPMENT_ITEMS, list(worn));
        // A Uint32 in the real saves (Slot_12's hero and companions)
        r.set(EQUIPMENT_ACTIVE_SET, Value::Uint32(active as u32));
        // The carried items (not worn) are written with their holder, so a load gives them back to it (see
        // `PORT_CARRIED`). A character with none has no list.
        let carried: Vec<ObjectId> = self
            .inventory_of(id)
            .map(|inventory| inventory.carried.clone())
            .unwrap_or_default();
        if !carried.is_empty() {
            r.set(PORT_CARRIED, self.item_records(carried.into_iter()));
        }
        // The active effects (`EFFECT_LIST`) and the appearance row of a shape change (`PORT_APPEARANCE`): a load puts
        // them back (`restore_effects`). A character with no effect has no list.
        let effects = self.saved_effects(id);
        if !effects.is_empty() {
            r.set(EFFECT_LIST, effect_list(&effects));
        }
        // Always written, 0 for none: the characters' records share one template (`saved_appearance`)
        r.set(
            PORT_APPEARANCE,
            Value::Sint32(self.appearance_override(id).unwrap_or(0)),
        );
        let mut out = self.carried_character(id, r);
        self.perception_flags(id).write(&mut out);
        // A companion's locals (its approval and banter flags, its plot flags) are the ones its object holds now. The loaded
        // record's table is the save's last copy: it is replaced, not merged, so a local the object no longer holds is not
        // kept from it (pass 476). The hero keeps the loaded table as before.
        if !is_hero {
            if let Some(object) = self.object(id) {
                out.remove(SCRIPT_VARS);
                let vars = crate::save_session::script_variables_of(&object.saved_vars());
                if !vars.is_empty() {
                    out.set(
                        SCRIPT_VARS,
                        Value::Generic(crate::save_session::script_variables_table(&vars)),
                    );
                }
            }
        }
        out
    }

    /// The `Quickslots` list (16308) the save writes for a character (pass 447): the port's bar, each filled slot with its
    /// ability (`SAVEGAME_QUICKSLOT_NUMBER`), and for an item slot (pass 448) the item's template in the item tag. An entry
    /// the loaded record has for the same slot, ability and template keeps its other fields. A loaded item entry in a slot
    /// the bar leaves empty is kept as loaded. None when the port holds no bar for the character: the loaded list is kept.
    fn saved_quickbar(&self, id: ObjectId) -> Option<Value> {
        let held: BTreeMap<i32, i32> = (0..crate::quickbar::QUICK_SLOTS)
            .filter_map(|slot| self.game.quickslots.get(&(id, slot)).map(|&a| (slot, a)))
            .collect();
        if held.is_empty() {
            return None;
        }
        let loaded: Vec<&Record> = match self.loaded.characters.get(&id).and_then(|base| match base
            .get(L::SAVEGAME_CREATURE_STATS)
        {
            Some(Value::Struct(sheet)) => sheet.get(L::SAVEGAME_QUICKSLOTS),
            _ => None,
        }) {
            Some(Value::List(_, items)) => items
                .iter()
                .filter_map(|item| match item {
                    Value::Struct(entry) => Some(entry),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let slot_of = |entry: &Record| {
            entry
                .get(L::SAVEGAME_QUICKSLOT_NUMBER)
                .and_then(int_of)
                .map(|s| s as i32)
        };
        let ability_of = |entry: &Record| {
            entry
                .get(L::SAVEGAME_QUICKSLOT_ABILITY)
                .and_then(int_of)
                .map(|a| a as i32)
        };
        let is_item = |entry: &Record| {
            matches!(
                entry.get(L::SAVEGAME_QUICKSLOT_ITEM_TAG),
                Some(Value::String(tag)) if !tag.is_empty()
            )
        };
        // The template an entry names (empty for an ability), as the item tag holds it
        fn item_tag(entry: &Record) -> &str {
            match entry.get(L::SAVEGAME_QUICKSLOT_ITEM_TAG) {
                Some(Value::String(tag)) => tag.as_str(),
                _ => "",
            }
        }
        let mut entries: Vec<(i32, Value)> = Vec::new();
        for (&slot, &ability) in held.iter() {
            // A slot holding an item (pass 448) is written with the item's template, whatever its ability
            let item = self.game.quick_items.get(&(id, slot));
            if item.is_none() && ability <= 0 {
                continue;
            }
            let tag = item.map_or("", |i| i.resref.as_str());
            let kept = loaded.iter().find(|entry| {
                slot_of(entry) == Some(slot)
                    && ability_of(entry) == Some(ability)
                    && item_tag(entry) == tag
            });
            let entry = match kept {
                Some(entry) => (*entry).clone(),
                None => {
                    let mut e = Record::new();
                    e.set(L::SAVEGAME_QUICKSLOT_ABILITY, Value::Sint32(ability));
                    e.set(
                        L::SAVEGAME_QUICKSLOT_ITEM_TAG,
                        Value::String(tag.to_string()),
                    );
                    e.set(L::SAVEGAME_QUICKSLOT_NUMBER, Value::Uint32(slot as u32));
                    e
                }
            };
            entries.push((slot, Value::Struct(entry)));
        }
        for entry in loaded {
            let Some(slot) = slot_of(entry) else {
                continue;
            };
            let taken = held.get(&slot).is_some_and(|&a| a > 0)
                || self.game.quick_items.contains_key(&(id, slot));
            if is_item(entry) && !taken {
                entries.push((slot, Value::Struct(entry.clone())));
            }
        }
        entries.sort_by_key(|&(slot, _)| slot);
        Some(list(entries.into_iter().map(|(_, v)| v).collect()))
    }

    /// A character's record over the one its loaded save held (`over_base`): the fields the port models are its own; the
    /// rest (the active flag, the tag, the morph names, the portrait's values) are kept as loaded. Tactics the
    /// port has not changed are kept as loaded too. A character with no loaded record (a new companion) is the port's, and
    /// active, as every party and pool member of the real saves is.
    fn carried_character(&self, id: ObjectId, mut fresh: Record) -> Record {
        let base = self.loaded.characters.get(&id);
        if base.is_none() {
            self.new_character_fields(id, &mut fresh);
        }
        if let Some(nwscript::Variable::Int(rank)) = self.game.value(id, "Rank") {
            let label = crate::save_session::CREATURE_RANK;
            let value = match base.and_then(|b| b.get(label)).or_else(|| fresh.get(label)) {
                Some(Value::Sint32(_)) => Value::Sint32(*rank),
                _ => Value::Uint32(*rank as u32),
            };
            fresh.set(label, value);
        }
        let mut cleared = CHARACTER_CLEARED.to_vec();
        let tactics = self.ai.tactics(id);
        let presets = self.ai.presets.get(&id);
        if base.is_some_and(|b| {
            tactics_of(b).as_slice() == tactics
                && crate::save_session::tactic_presets_of(b).as_ref() == presets
        }) {
            fresh.remove(TACTICS);
            cleared.retain(|&label| label != TACTICS);
        } else if !tactics.is_empty() || presets.is_some() {
            let previous = base.and_then(|b| match b.get(TACTICS) {
                Some(Value::Struct(r)) => Some(r),
                _ => None,
            });
            fresh.set(
                TACTICS,
                Value::Struct(crate::save_session::tactics_block(
                    tactics, presets, previous,
                )),
            );
        }
        // Keep the reference supplied by the loaded game when the displayed name is unchanged.
        let same_name = match (
            base.and_then(|b| b.get(L::SAVEGAME_OBJECT_NAME)),
            fresh.get(L::SAVEGAME_OBJECT_NAME),
        ) {
            (Some(Value::TlkString(_, old)), Some(Value::TlkString(_, new))) => old == new,
            _ => false,
        };
        if same_name {
            fresh.remove(L::SAVEGAME_OBJECT_NAME);
        }
        let unmoved = match (
            base.and_then(|b| b.get(L::POSITION)),
            fresh.get(L::POSITION),
        ) {
            (Some(Value::Vector3f(a)), Some(Value::Vector3f(b))) => {
                a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum::<f32>()
                    <= QUEUE_KEPT_METRES * QUEUE_KEPT_METRES
            }
            _ => false,
        };
        let mut out = over_base(base, fresh, &cleared);
        let movement = self.loaded.movements.get(&id);
        if let Some(handle) = movement {
            if let Some(actor) = self.object(id) {
                crate::saved_movement::write_progress(&mut out, handle, actor.position);
            }
        } else if unmoved {
            if let Some((_, loaded_at)) = self.world_timer_base {
                let elapsed = self.now().saturating_sub(loaded_at).as_millis();
                crate::saved_movement::age_carried_cast(&mut out, elapsed);
            }
        } else {
            out.remove(crate::saved_movement::QUEUE);
        }
        let waiting = self.loaded.waiting_abilities.get(&id).map(Vec::as_slice);
        crate::saved_movement::write_waiting_progress(
            &mut out,
            waiting,
            movement.is_some() || unmoved,
        );
        if let Some(actor) = self.object(id) {
            out.set(OBJECT_ACTIVE, Value::Sint32(i32::from(actor.active)));
        }
        out
    }

    /// The fields of a character the save held no record of (a companion who joined in the session) that the port does not
    /// model otherwise. With no loaded record to lay over, the list's shared template wrote them as 0: appearance type 0
    /// (the original showed no portrait for Morrigan and the dog, who joined between Ostagar and Lothering), gender 0, race 0,
    /// no event script, not controllable, not following. Across the 147 party records of the 21 real saves the ones below
    /// are the same for every member (`NEW_CHARACTER_CONSTANTS`) and are copied from a loaded party record, which gives
    /// them the file's types; the rest follow the member's state: an active member has `player_core`, a heartbeat of 3 s
    /// and is not immortal, a member in camp has no heartbeat and is immortal.
    fn new_character_fields(&self, id: ObjectId, fresh: &mut Record) {
        // A party member's record, never the hero's: the hero's appearance block holds a head morph name a companion's
        // does not, and copied into a companion's it reached every record of the list (one template), where the original
        // read it as a morph that does not exist and refused the file ("Unable to open file").
        // The lowest-id donor: `loaded.characters` is a std `HashMap` (its order changes from process to process), so the
        // first record it yields would give a different donor from run to run.
        let hero = self.hero();
        let Some((_, donor)) = self
            .loaded
            .characters
            .iter()
            .filter(|&(&owner, record)| {
                Some(owner) != hero && record.get(NEW_CHARACTER_CONSTANTS[0]).is_some()
            })
            .min_by_key(|&(&owner, _)| owner.0)
        else {
            // A new game has no loaded party record to copy from: the constants as the real saves hold them, in the file's
            // types. Left out, the list's template wrote them as 0 and the original read a character that cannot level up,
            // cannot change its equipment, is not interactive and has no tactics table (pass 712, the origin chains).
            for (label, value) in NEW_CHARACTER_DEFAULTS {
                fresh.set(label, value);
            }
            // The look of a companion: its appearance type (the portrait's) and its gender, as with a donor
            if self.hero() != Some(id) {
                let appearance = self.appearance_type(id).max(0) as u16;
                let mut look = Record::new();
                look.set(APPEARANCE_TYPE, Value::Uint16(appearance));
                look.set(APPEARANCE_ORIGINAL_TYPE, Value::Uint16(appearance));
                if let Some(gender) = self.creature_gender(id) {
                    look.set(L::SAVEGAME_APPEARANCE_GENDER, Value::Uint8(gender as u8));
                }
                fresh.set(L::SAVEGAME_APPEARANCE, Value::Struct(look));
            }
            return;
        };
        for &label in NEW_CHARACTER_CONSTANTS {
            if let Some(value) = donor.get(label) {
                fresh.set(label, value.clone());
            }
        }
        let active = Some(id) == self.hero() || self.followers().contains(&id);
        let typed = |label: u32, n: f64| donor.get(label).map(|v| same_kind(v, n));
        // The script's name as the saves hold it, without the extension SetEventScript was given (`player_core.ncs`)
        let script = self
            .object(id)
            .and_then(|o| o.script.clone())
            .unwrap_or_default();
        let script = match script.len().checked_sub(4) {
            Some(cut) if script[cut..].eq_ignore_ascii_case(".ncs") => script[..cut].to_string(),
            _ => script,
        };
        fresh.set(OBJECT_EVENT_SCRIPT, Value::String(script));
        for (label, value) in [
            (HEARTBEAT_INTERVAL, if active { 3.0 } else { 0.0 }),
            (IMMORTAL, if active { 0.0 } else { 1.0 }),
            (
                L::CREATURE_RACE,
                f64::from(self.rules.creatures.get(&id).map_or(0, |c| c.race)),
            ),
        ] {
            if let Some(v) = typed(label, value) {
                fresh.set(label, v);
            }
        }
        if let Some(Value::Struct(look)) = donor.get(L::SAVEGAME_APPEARANCE) {
            let mut look = look.clone();
            let appearance = f64::from(self.appearance_type(id).max(0));
            for (label, n) in [
                (APPEARANCE_TYPE, appearance),
                (APPEARANCE_ORIGINAL_TYPE, appearance),
                (
                    L::SAVEGAME_APPEARANCE_GENDER,
                    f64::from(self.creature_gender(id).unwrap_or(0)),
                ),
            ] {
                if let Some(v) = look.get(label).map(|v| same_kind(v, n)) {
                    look.set(label, v);
                }
            }
            fresh.set(L::SAVEGAME_APPEARANCE, Value::Struct(look));
        }
    }

    /// The backpack's capacity the save writes (16226 under the party): the party leader's MaxInventory when the scripts or a
    /// load set one, else the loaded save's, else the default backpack (the one the backpack UI uses).
    fn party_capacity(&self, loaded: Option<&Record>) -> i32 {
        let set = self
            .party_leader()
            .map_or(0, |id| self.game.int_or(id, "MaxInventory", 0));
        if set > 0 {
            return set;
        }
        loaded
            .and_then(|party| int_of(party.get(CAPACITY)?))
            .filter(|&capacity| capacity > 0)
            .map_or(
                crate::screens_backend::inventory::DEFAULT_BACKPACK_MAX,
                |c| c as i32,
            )
    }

    /// The `AbilityType` of each row of `abi_base`, by ability id. Empty when the install's table is not there (the
    /// writer then puts every ability in the talent list, as before).
    fn ability_types(&self) -> std::collections::HashMap<i32, i32> {
        let Some(table) = self.script.twodas.merged_read(self.resources(), "abi_base") else {
            return std::collections::HashMap::new();
        };
        (0..table.row_count())
            .filter_map(|i| table.row(i))
            .map(|row| (row.int("ID"), row.int("AbilityType")))
            .collect()
    }

    /// The droppable flag an item's save record holds (16224, a Uint8 of 0 or 1 in the real saves: the body bags take the
    /// droppable items), from `ItemDroppable`, 1 when unset.
    fn droppable_flag(&self, item: ObjectId) -> u8 {
        u8::from(self.game.int_or(item, "ItemDroppable", 1) != 0)
    }

    /// Item records for `items`: each item's blueprint and stack size, as a container's items are written.
    fn item_records(&self, items: impl Iterator<Item = ObjectId>) -> Value {
        list(
            items
                .filter(|&item| !self.is_default_ammunition(item))
                .map(|item| {
                    let mut r = self
                        .store_templates
                        .get(&item)
                        .cloned()
                        .unwrap_or_else(Record::new);
                    let template = self
                        .object(item)
                        .map(|o| o.resref.clone())
                        .unwrap_or_default();
                    let stack = self.creation.items.get(&item).map_or(1, |info| info.stack);
                    r.set(ITEM_TEMPLATE, Value::String(template));
                    r.set(ITEM_STACK, Value::Sint32(stack));
                    let ability = self.game.int_or(item, "ItemAbility", 0);
                    r.set(
                        ITEM_ABILITY,
                        Value::Uint32(if ability > 0 {
                            ability
                        } else {
                            NO_ITEM_PROPERTY
                        } as u32),
                    );
                    if r.get(ITEM_VFX_PROPERTY).is_none() {
                        r.set(
                            ITEM_VFX_PROPERTY,
                            Value::Sint32(self.game.int_or(
                                item,
                                "ItemCurrentVFX",
                                NO_ITEM_PROPERTY,
                            )),
                        );
                    }
                    if self
                        .owner_of(item)
                        .is_some_and(|owner| self.store_def(owner).is_some())
                        || r.get(16232).is_some()
                    {
                        r.set(16232, Value::Uint8(u8::from(self.infinite_stock(item))));
                    }
                    r.set(ITEM_DROPPABLE, Value::Uint8(self.droppable_flag(item)));
                    // The object id (label 23, as the real saves' item records hold it): a load maps the party's new items
                    r.set(OBJECT_ID, Value::Sint32(item.0 as i32));
                    Value::Struct(r)
                })
                .collect(),
        )
    }

    /// The party's two inventory lists have separate positions. The first
    /// coordinate is the list index, the second survives reordering. New items
    /// follow the last acquisition number in that list.
    fn party_item_records(&self, label: u32, items: Vec<ObjectId>) -> Value {
        let mut records = self.item_records(items.into_iter());
        let Value::List(_, rows) = &mut records else {
            return records;
        };
        let mut positions = std::collections::HashMap::new();
        let mut latest = 0.0_f32;
        if let Some(Value::List(_, old)) = self
            .loaded
            .party
            .as_ref()
            .and_then(|party| party.get(label))
        {
            for (index, value) in old.iter().enumerate() {
                let Value::Struct(row) = value else { continue };
                let Some(Value::Vector3f(at)) = row.get(L::POSITION) else {
                    continue;
                };
                latest = latest.max(at[1]);
                if let Some(id) = row
                    .get(OBJECT_ID)
                    .and_then(int_of)
                    .and_then(|id| self.saved_ids.get(&(id as u32)))
                {
                    positions.insert(*id, (index, *at));
                }
            }
        }
        for (index, value) in rows.iter_mut().enumerate() {
            let Value::Struct(row) = value else { continue };
            let Some(id) = row.get(OBJECT_ID).and_then(int_of) else {
                continue;
            };
            let at = if let Some(&(old_index, mut at)) = positions.get(&ObjectId(id as u32)) {
                if old_index != index {
                    at[0] = index as f32;
                }
                at
            } else {
                latest += 1.0;
                [index as f32, latest, 0.0]
            };
            row.set(L::POSITION, Value::Vector3f(at));
        }
        records
    }

    /// Current-area merchants and stock, preserving retail fields by object identity when quantities change.
    fn store_records(&self) -> Vec<Record> {
        let mut merchants: Vec<_> = self
            .rules
            .stores
            .iter()
            .filter(|(id, def)| !def.resref.is_empty() && self.inventory_of(**id).is_some())
            .collect();
        merchants.sort_by_key(|(id, _)| self.object(**id).map(|o| o.creation_seq()));
        merchants
            .into_iter()
            .map(|(&id, def)| {
                let mut r = self.store_templates.get(&id).cloned().unwrap_or_else(|| {
                    let mut r = Record::new();
                    r.set_tag(0x5354_4f31); // STO1
                    r.set(STORE_GOLD, Value::Sint32(-1));
                    r.set(STORE_MAX_BUY, Value::Sint32(-1));
                    r.set(STORE_NO_BUY_A, list(vec![]));
                    r.set(STORE_NO_BUY_B, list(vec![]));
                    r
                });
                r.set(TEMPLATE, Value::String(def.resref.clone()));
                r.set(OBJECT_ID, Value::Sint32(id.0 as i32));
                if let Some(object) = self.object(id) {
                    // Retail stores with no instance override keep the tag empty
                    // in the DAS while their blueprint supplies the live script tag.
                    let inherited = object.tag == def.default_tag()
                        && self.store_templates.contains_key(&id)
                        && match r.get(crate::save_session::PLACEABLE_TAG) {
                            Some(Value::String(tag)) => tag.is_empty(),
                            None => true,
                            _ => false,
                        };
                    if !inherited {
                        r.set(
                            crate::save_session::PLACEABLE_TAG,
                            Value::String(object.tag.clone()),
                        );
                    }
                    r.set(L::POSITION, Value::Vector3f(object.position));
                }
                r.set(
                    STORE_MARK_DOWN,
                    Value::Sint32(self.game.int_or(id, "StoreMarkDown", def.mark_down)),
                );
                r.set(
                    STORE_MARK_UP,
                    Value::Sint32(self.game.int_or(id, "StoreMarkUp", def.mark_up)),
                );
                r.set(STORE_GOLD, Value::Sint32(self.store_gold(id)));
                r.set(STORE_MAX_BUY, Value::Sint32(self.store_max_buy(id)));
                let stock = self.inventory_of(id).unwrap().all();
                r.set(STORE_ITEMS, self.item_records(stock));
                r
            })
            .collect()
    }

    pub(crate) fn stores_on_leaving(&self) -> Vec<Record> {
        let records = self.store_records();
        if records.is_empty() {
            return records;
        }
        let ids = self.write_ids();
        records.iter().map(|r| remap_record(r, &ids)).collect()
    }

    /// The plot store (16400): one record per plot with a flag set, by GUID and four flag words.
    fn plot_store(&self) -> Record {
        let mut words: BTreeMap<String, [u32; 4]> = self
            .plot_flags()
            .initialized_plots()
            .map(|guid| (guid.clone(), [0; 4]))
            .collect();
        for (guid, bit) in self.plot_flags().set_flags_by_guid() {
            if !(0..128).contains(&bit) {
                continue;
            }
            let entry = words.entry(guid).or_insert([0; 4]);
            entry[(bit / 32) as usize] |= 1 << (bit % 32);
        }
        let plots: Vec<Value> = words
            .into_iter()
            .map(|(guid, w)| {
                let mut p = Record::new();
                p.set(16402, Value::String(guid));
                for (i, word) in w.into_iter().enumerate() {
                    p.set(16403 + i as u32, Value::Uint32(word));
                }
                Value::Struct(p)
            })
            .collect();
        let mut manager = Record::new();
        manager.set(16401, list(plots));
        // The unread codex entries (16521): the codex's "new" markers
        manager.set(
            crate::save_session::PLOT_UNREAD,
            Value::List(
                aurora::gff4::FieldType::String,
                self.game
                    .unread_plots
                    .iter()
                    .filter(|resref| crate::plot::is_codex(resref))
                    .map(|resref| Value::String(resref.clone()))
                    .collect(),
            ),
        );
        manager
    }

    /// Localized story line for the slot metadata, from the same plot flag as journal 16511.
    pub fn story_text(&self) -> String {
        let Some(text) = &self.game.journal.story_text else {
            return String::new();
        };
        if text.text.is_empty() {
            crate::hud_backend::talk_text(&self.resources, text.strref).unwrap_or_default()
        } else {
            text.text.clone()
        }
    }

    /// The followed quest's title, for the `.met` 16808 (empty when none is followed). GUESSED (pass 783): in the 21 real
    /// saves 16808 is not the area (16800) but a title that fits the followed quest (slot 4 "Alistair's Family" in the
    /// Denerim market, slot 5 "the Circle Tower" at the lake docks).
    pub fn followed_quest_name(&mut self) -> String {
        let active = self.game.active_plot.clone();
        if active.is_empty() {
            return String::new();
        }
        let strref = self
            .journal_quests()
            .iter()
            .find(|q| q.resref == active)
            .map_or(u32::MAX, |q| q.name_strref);
        crate::hud_backend::talk_text(&self.resources, strref).unwrap_or_default()
    }

    /// Metadata displayed in the save browser, using the live character and followed quest.
    pub fn slot_metadata(&mut self, area_name: &str, hero_name: &str, clock: Clock) -> Record {
        // The load screen already presents the story text. Keep party context outside
        // the simulation journal and the save schema, including for vanilla readers.
        let mut summary = self.story_text();
        let companions = self
            .party()
            .into_iter()
            .filter_map(|id| self.object(id))
            .map(|o| o.display_name())
            .filter(|n| !n.is_empty() && *n != hero_name)
            .collect::<Vec<_>>()
            .join(", ");
        if !companions.is_empty() {
            if !summary.is_empty() {
                summary.push('\n');
            }
            summary.push_str(&companions);
        }
        let mut met = met_record(
            area_name,
            clock.seconds,
            self.hero_level(),
            hero_name,
            self.met_hero(),
            &summary,
        );
        let quest = self.followed_quest_name();
        if !quest.is_empty() {
            met.set(16808, Value::String(quest));
        }
        met
    }

    /// The hero's class, gender and race for the `.met` (16803 to 16805).
    pub fn met_hero(&self) -> MetHero {
        let fallback = MetHero::default();
        let Some(hero) = self.hero() else {
            return fallback;
        };
        let creature = self.rules.creatures.get(&hero);
        MetHero {
            class: creature.map_or(fallback.class, |c| {
                c.bases
                    .get(&crate::rules::tables::CURRENT_CLASS)
                    .map_or(fallback.class, |&v| v as i32)
            }),
            gender: self.creature_gender(hero).unwrap_or(fallback.gender),
            race: creature.map_or(fallback.race, |c| c.race),
            background: creature
                .and_then(|c| c.bases.get(&crate::rules::tables::BACKGROUND))
                .map_or(fallback.background, |&v| v as i32),
        }
    }

    /// The hero's level, from the stat bases (stat 15).
    pub fn hero_level(&self) -> u32 {
        self.hero()
            .and_then(|h| self.rules.creatures.get(&h))
            .and_then(|c| c.bases.get(&LEVEL).copied())
            .map_or(1, |l| l.max(1.0) as u32)
    }
}

/// Every list the snapshot writes holds records.
fn list(items: Vec<Value>) -> Value {
    Value::List(aurora::gff4::FieldType::Struct, items)
}

fn heroic_totals(counters: &[f32], retain_loaded: &[usize]) -> Value {
    list(
        counters
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(row, _)| !retain_loaded.contains(row))
            .map(|(row, &total)| {
                let mut entry = Record::new();
                entry.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(row as u16));
                entry.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(total));
                Value::Struct(entry)
            })
            .collect(),
    )
}

/// The record a save writes for a struct the port models: `fresh` laid over `base`, the struct as the loaded save held it
/// (`fresh` alone when there is none). A field `fresh` sets replaces the base's; a struct of both is laid over the same
/// way, and a list goes through `merge_list`. A label of `cleared` that `fresh` lacks is removed. Every other field of
/// `base` is kept as the save had it: the fields the port has no model of.
pub fn over_base(base: Option<&Record>, fresh: Record, cleared: &[u32]) -> Record {
    let Some(base) = base else {
        return fresh;
    };
    let mut out = base.clone();
    for &label in cleared {
        // A list the loaded record holds empty is the same as none (a list with no items is a null pointer in the file)
        let loaded_empty =
            matches!(base.get(label), Some(Value::List(_, items)) if items.is_empty());
        if fresh.get(label).is_none() && !loaded_empty {
            out.remove(label);
        }
    }
    for (label, value) in fresh.into_fields() {
        // Runtime strings cannot distinguish an absent string from an explicitly empty one.
        // Preserve the original pointer when the modeled text is unchanged.
        if matches!(&value, Value::String(s) if s.is_empty()) && base.is_null(label) {
            continue;
        }
        let merged = match (base.get(label), value) {
            (Some(Value::Struct(old)), Value::Struct(new)) => {
                Value::Struct(over_base(Some(old), new, cleared))
            }
            // A table the file holds as a generic keeps its form (each entry its own type, as the file has it)
            (Some(Value::Generic(old)), Value::Struct(new) | Value::Generic(new)) => {
                let table = over_base(Some(old), new, cleared);
                Value::Generic(if label == SCRIPT_VARS {
                    untagged_entries(table)
                } else {
                    table
                })
            }
            (Some(Value::List(_, old)), Value::List(kind, new)) => {
                Value::List(kind, merge_list(label, old, new))
            }
            // Keep the loaded table form when updating stat entries.
            (Some(table @ (Value::Generic(old) | Value::Struct(old))), Value::List(_, new))
                if matches!(table, Value::Generic(_))
                    || matches!(
                        label,
                        L::SAVEGAME_HEROIC_STATS | L::SAVEGAME_HEROIC_PARTY_STATS
                    ) =>
            {
                let entries: Vec<Value> = old.fields().iter().map(|(_, v)| v.clone()).collect();
                let merged = if label == L::SAVEGAME_STATLIST {
                    merge_stats(&entries, new, true)
                } else {
                    merge_list(label, &entries, new)
                };
                let mut entries = Record::new();
                for (i, entry) in merged.into_iter().enumerate() {
                    entries.set(i as u32, entry);
                }
                if matches!(table, Value::Generic(_)) {
                    Value::Generic(entries)
                } else {
                    Value::Struct(entries)
                }
            }
            // A number the loaded record holds with the same value keeps its type (the file's width for the field)
            (Some(old), new) if int_of(old).is_some() && int_of(old) == int_of(&new) => old.clone(),
            (_, value) => value,
        };
        out.set(label, merged);
    }
    out
}

/// A stat entry as a generic holds it: each entry has its own fields, so a value the entry has none of is left out, as
/// the real saves leave it (an area creature's stat 39 has no current), and the port's flags (`STAT_FLAGS`, which stand
/// in for an absent value in a list of one template) are not written. The loader reads an absent value as none.
fn unpadded_stat(entry: Value) -> Value {
    let Value::Struct(mut e) = entry else {
        return entry;
    };
    let flags = e.get(STAT_FLAGS).and_then(int_of).unwrap_or(0);
    if flags & i64::from(STAT_NO_CURRENT | STAT_DERIVED) != 0 {
        e.remove(L::SAVEGAME_STATPROPERTY_CURRENT);
    }
    if flags & i64::from(STAT_NO_BASE) != 0 {
        e.remove(L::SAVEGAME_STATPROPERTY_BASE);
    }
    e.remove(STAT_FLAGS);
    Value::Struct(e)
}

/// The object-id fields of the records the port writes (labels): `ObjectID`, the party's selected character, approval
/// ids, leader, storage owner and new items, an AOE's and an effect's creator, an event's caller and target, an event's
/// object values, a script event's creator and target, a tactic's target object, and a creature's body bag.
const ID_LABELS: [u32; 17] = [
    crate::save_session::OBJECT_ID,
    16270,
    16276,
    16278,
    16285,
    16289,
    16608,
    16621,
    16625,
    90043, // port-authored AOE occupants
    16633,
    16634,
    16644,
    16671,
    16672,
    16818,
    16600,
];

/// The first id the original never writes: the real saves' ids are all below it (29,931 in Slot_17, the largest
/// 0x2584C). The port's own ids are above (0x3F000000 up); the original crashed on them in a fight (`0x69ec40`, an
/// object of the wrong kind at its id), so a save writes them below.
const FIRST_PORT_ID: u32 = 0x0100_0000;

/// Every object id of `record` at or above [`FIRST_PORT_ID`] (the invalid object aside) renumbered after the largest id
/// below it, the same id to the same number everywhere (an area the session did not enter, a variable, the queue). The
/// save file gets it; the snapshot keeps the port's ids, which a load in the same session maps. The world database's
/// `LastID` is then raised to the largest id the file holds ([`raise_world_db_last_id`]).
pub fn compact_ids(record: &Record) -> Record {
    fn walk(label: u32, value: &Value, ids: &mut std::collections::BTreeSet<u32>) {
        match value {
            Value::Uint32(v)
                if ID_LABELS.contains(&label) || label == crate::save_session::SCRIPT_VAR_VALUE =>
            {
                ids.insert(*v);
            }
            Value::Sint32(v) if ID_LABELS.contains(&label) => {
                ids.insert(*v as u32);
            }
            Value::List(_, items) => items.iter().for_each(|item| walk(label, item, ids)),
            Value::Struct(r) | Value::Generic(r) => {
                r.fields().iter().for_each(|(l, v)| walk(*l, v, ids))
            }
            _ => {}
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for (label, value) in record.fields() {
        walk(*label, value, &mut ids);
    }
    let invalid = nwscript::ObjectId::INVALID.0;
    let next = ids
        .range(..FIRST_PORT_ID)
        .next_back()
        .map_or(1, |id| id + 1);
    let map: std::collections::HashMap<u32, u32> = ids
        .range(FIRST_PORT_ID..invalid)
        .zip(next..)
        .map(|(&from, to)| (from, to))
        .collect();
    let mut out = if map.is_empty() {
        record.clone()
    } else {
        remap_record(record, &map)
    };
    raise_world_db_last_id(&mut out);
    number_unnumbered_effects(&mut out);
    raise_effect_starting_id(&mut out);
    out
}

/// Every `ObjectID` (label 23) a record holds, at any depth.
fn collect_object_ids(record: &Record, out: &mut std::collections::HashSet<u32>) {
    for (label, value) in record.fields() {
        match value {
            Value::Uint32(v) if *label == crate::save_session::OBJECT_ID => {
                out.insert(*v);
            }
            Value::Sint32(v) if *label == crate::save_session::OBJECT_ID => {
                out.insert(*v as u32);
            }
            Value::Struct(r) | Value::Generic(r) => collect_object_ids(r, out),
            Value::List(_, items) => {
                for item in items {
                    if let Value::Struct(r) | Value::Generic(r) = item {
                        collect_object_ids(r, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The world database's group 0 `LastID` (16502 in the record of group 16501 = 0, under 16500) is the last object id the
/// original handed out. The loaded value is the donor save's (Slot_8: 67252), and the port writes ids above it (a creature's
/// worn items made at the load take the port's own ids, which `compact_ids` numbers after the largest id: 338 of them in
/// 934, 68843 to 69180). Then the original faulted in its party walk `FUN_006a00d0` (page fault at 0x69EC47, pass 720).
/// Verified by variants loaded in `DAOrigins.exe`: 934's re-write crashes; the raw save and the re-write with the raw ids
/// load; the raw save with only the renumbered ids crashes (the first 85 of them together, either half of those loads);
/// each crashing variant loads with the value raised to 70000; the re-writes of 927, 933, 934, 935 and 936 with this fix
/// load. All 21 real saves hold a `LastID` at or above their highest object id (by 0 to 400), the original's quicksaves of
/// the fixed re-writes 4 to 14 above. Guessed: the original hands out the ids after `LastID` at the load and an id it
/// already holds is given twice. So the value is raised to the highest id the tree holds (ids below `1 << 30`, the
/// group's range).
fn raise_world_db_last_id(root: &mut Record) {
    fn number(v: &Value) -> Option<u64> {
        match v {
            Value::Uint32(v) => Some(u64::from(*v)),
            Value::Sint32(v) => Some(*v as u32 as u64),
            Value::Uint8(v) => Some(u64::from(*v)),
            _ => None,
        }
    }
    fn raise(record: &mut Record, max: u32) {
        let group = record.get(WORLD_DB_GROUP).and_then(number);
        match (group, record.get(WORLD_DB_LAST_ID).cloned()) {
            (Some(0), Some(last)) if number(&last).is_some_and(|l| l < u64::from(max)) => {
                record.set(
                    WORLD_DB_LAST_ID,
                    match last {
                        Value::Sint32(_) => Value::Sint32(max as i32),
                        _ => Value::Uint32(max),
                    },
                );
            }
            _ => {}
        }
    }
    let mut ids = std::collections::HashSet::new();
    collect_object_ids(root, &mut ids);
    let Some(max) = ids.into_iter().filter(|&id| id < 1 << 30).max() else {
        return;
    };
    let Some(db) = root.get(crate::das::label::SAVEGAME_WORLDDATABASE).cloned() else {
        return;
    };
    let db = match db {
        Value::List(kind, mut items) => {
            for item in &mut items {
                if let Value::Struct(r) = item {
                    raise(r, max);
                }
            }
            Value::List(kind, items)
        }
        other => other,
    };
    root.set(crate::das::label::SAVEGAME_WORLDDATABASE, db);
}

/// Give every effect record of an `EFFECT_LIST` that has no id (0: the effects the port derives from a worn item's
/// properties and its death effect have none of their own) the next id above the highest the tree holds, so the ids of a
/// port save are unique as the real saves' are (all 21 hold none twice); [`raise_effect_starting_id`] then puts the counter
/// above them. The original's own numbering order is unknown: ids run in the tree's order (GUESSED).
fn number_unnumbered_effects(root: &mut Record) {
    fn highest(record: &Record, max: &mut i64) {
        for (label, value) in record.fields() {
            match value {
                Value::Sint32(v) if *label == crate::save_effects::EFFECT_ID => {
                    *max = (*max).max(i64::from(*v));
                }
                Value::Uint32(v) if *label == crate::save_effects::EFFECT_ID => {
                    *max = (*max).max(i64::from(*v));
                }
                Value::Struct(r) | Value::Generic(r) => highest(r, max),
                Value::List(_, items) => {
                    for item in items {
                        if let Value::Struct(r) | Value::Generic(r) = item {
                            highest(r, max);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    /// Number the unnumbered effects below `record`; true when anything changed.
    fn number(record: &mut Record, next: &mut i32) -> bool {
        let mut any = false;
        let fields: Vec<(u32, Value)> = record.fields().to_vec();
        for (label, mut value) in fields {
            let mut changed = false;
            match &mut value {
                Value::Struct(r) | Value::Generic(r) => changed |= number(r, next),
                Value::List(_, items) => {
                    for item in items.iter_mut() {
                        if let Value::Struct(r) | Value::Generic(r) = item {
                            if label == crate::save_effects::EFFECT_LIST
                                && matches!(
                                    r.get(crate::save_effects::EFFECT_ID),
                                    Some(Value::Sint32(0) | Value::Uint32(0))
                                )
                            {
                                let id = match r.get(crate::save_effects::EFFECT_ID) {
                                    Some(Value::Uint32(_)) => Value::Uint32(*next as u32),
                                    _ => Value::Sint32(*next),
                                };
                                r.set(crate::save_effects::EFFECT_ID, id);
                                *next += 1;
                                changed = true;
                            }
                            changed |= number(r, next);
                        }
                    }
                }
                _ => {}
            }
            if changed {
                record.set(label, value);
                any = true;
            }
        }
        any
    }
    let mut max = 0;
    highest(root, &mut max);
    let mut next = (max + 1) as i32;
    number(root, &mut next);
}

/// `SavegameEffectStartingID` (16626 in the game state record, 16005): the next effect id the original hands out. All 21
/// real saves hold it 1 to 514 above their highest `SavegameEffectID` (16613); the port keeps the donor's value (55161 in
/// 927, 934, 935) under effect ids it writes above it (27 of the 39 port saves of passes 712 to 720, by 1 to 252; the
/// original's own quicksaves of some of them keep the lower value too). Not a load fault: 26 of those saves, and the
/// 933 and 936 re-writes (81 and 210 under), load in `DAOrigins.exe`. Raised all the same to one above the highest effect
/// id, the shape every real save has (pass 726).
fn raise_effect_starting_id(root: &mut Record) {
    fn max_effect_id(record: &Record, max: &mut i64) {
        for (label, value) in record.fields() {
            match value {
                Value::Sint32(v) if *label == crate::save_effects::EFFECT_ID => {
                    *max = (*max).max(i64::from(*v));
                }
                Value::Uint32(v) if *label == crate::save_effects::EFFECT_ID => {
                    *max = (*max).max(i64::from(*v));
                }
                Value::Struct(r) | Value::Generic(r) => max_effect_id(r, max),
                Value::List(_, items) => {
                    for item in items {
                        if let Value::Struct(r) | Value::Generic(r) = item {
                            max_effect_id(r, max);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut max = -1;
    max_effect_id(root, &mut max);
    let Some(Value::Struct(mut game)) = root.get(crate::save_events::GAME_STATE).cloned() else {
        return;
    };
    let low = match game.get(EFFECT_STARTING_ID) {
        Some(Value::Sint32(v)) => i64::from(*v) <= max,
        Some(Value::Uint32(v)) => i64::from(*v) <= max,
        _ => false,
    };
    if low {
        let next = (max + 1) as i32;
        let value = match game.get(EFFECT_STARTING_ID) {
            Some(Value::Uint32(_)) => Value::Uint32(next as u32),
            _ => Value::Sint32(next),
        };
        game.set(EFFECT_STARTING_ID, value);
        root.set(crate::save_events::GAME_STATE, Value::Struct(game));
    }
}

/// `SavegameEffectStartingID`.
const EFFECT_STARTING_ID: u32 = 16626;

/// The world database's group (16501) and last id (16502) labels.
const WORLD_DB_GROUP: u32 = 16501;
const WORLD_DB_LAST_ID: u32 = 16502;

/// `id` as the save writes it (see [`World::write_ids`]): the id the save gave the object, else its own.
fn write_id(ids: &std::collections::HashMap<u32, u32>, id: u32) -> u32 {
    ids.get(&id).copied().unwrap_or(id)
}

/// A value with its object ids written as the save writes them: the fields of [`ID_LABELS`] and an object-valued script
/// variable (a `Uint32` value, 17003; an integer variable is a `Sint32`).
fn remap_value(label: u32, value: &Value, ids: &std::collections::HashMap<u32, u32>) -> Value {
    let id_field = ID_LABELS.contains(&label) || label == crate::save_session::SCRIPT_VAR_VALUE;
    match value {
        Value::Uint32(v) if id_field => Value::Uint32(write_id(ids, *v)),
        Value::Sint32(v) if ID_LABELS.contains(&label) => {
            Value::Sint32(write_id(ids, *v as u32) as i32)
        }
        Value::List(kind, items) => Value::List(
            *kind,
            items
                .iter()
                .map(|item| remap_value(label, item, ids))
                .collect(),
        ),
        Value::Struct(r) => Value::Struct(remap_record(r, ids)),
        Value::Generic(r) => Value::Generic(remap_record(r, ids)),
        other => other.clone(),
    }
}

/// A record the port built, with its object ids written as the save writes them (see [`World::write_ids`]).
fn remap_record(record: &Record, ids: &std::collections::HashMap<u32, u32>) -> Record {
    if ids.is_empty() {
        return record.clone();
    }
    record.map_fields(|label, value| remap_value(label, value, ids))
}

/// An object an event names as the save writes it: the port's OBJECT_INVALID (0x7F000000) is the save's 0xFFFFFFFF
/// (the real saves' empty target, Pass 507), any other id is `write_id`'s.
fn write_event_id(ids: &std::collections::HashMap<u32, u32>, id: u32) -> u32 {
    if id == nwscript::ObjectId::INVALID.0 {
        u32::MAX
    } else {
        write_id(ids, id)
    }
}

/// The queue's object ids written as the save writes them.
fn remap_events(
    mut events: Vec<crate::save_events::SavedEvent>,
    ids: &std::collections::HashMap<u32, u32>,
) -> Vec<crate::save_events::SavedEvent> {
    for e in &mut events {
        for id in [
            &mut e.caller,
            &mut e.recipient,
            &mut e.creator,
            &mut e.target,
        ] {
            *id = write_event_id(ids, *id);
        }
        for id in &mut e.objects {
            *id = write_event_id(ids, *id);
        }
    }
    events
}

/// A list the port writes over the loaded one: the stat sheet keeps each entry the loaded one had when its values are
/// unchanged, an item list keeps the other fields of the loaded item it matches, the plot list keeps the loaded plot
/// records the port's flags did not change. Any other list is the port's.
fn merge_list(label: u32, base: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    match label {
        L::SAVEGAME_STATLIST => merge_stats(base, fresh, false),
        L::SAVEGAME_HEROIC_STATS | L::SAVEGAME_HEROIC_PARTY_STATS => {
            merge_keeping(base, fresh, |r| {
                r.get(L::SAVEGAME_STATPROPERTY_INDEX)
                    .and_then(int_of)
                    .map(Value::Sint64)
            })
        }
        EQUIPMENT_ITEMS => merge_items(base, fresh),
        L::SAVEGAME_BACKPACK | L::SAVEGAME_PLOTITEMS | CONTAINER_ITEMS => {
            merge_backpack(base, fresh)
        }
        EFFECT_LIST => merge_items_by(base, fresh, effect_key),
        // An effect's values by index: the port's where it has one, the loaded save's beyond (an item's bonus is written
        // with its first value only, and the save holds a second)
        PARAM_INTS | PARAM_FLOATS => merge_by_index(base, fresh),
        PLOT_LIST => merge_plots(base, fresh),
        // The world map's maps and pins: the ones the port writes are laid over the loaded ones, the others are kept
        L::SAVEGAME_WORLDMAP_MAPS => merge_keeping(base, fresh, |r| {
            r.get(L::SAVEGAME_WORLDMAP_MAP_NAME).cloned()
        }),
        L::SAVEGAME_WORLDMAP_PINS => merge_keeping(base, fresh, |r| {
            r.get(L::SAVEGAME_WORLDMAP_PIN_TAG).cloned()
        }),
        L::SAVEGAME_ABILITIES | L::SAVEGAME_SPELLS | L::SAVEGAME_SKILLS => {
            // The port keeps each ability list as a set: the loaded order is kept when the ids are the same
            let mut loaded: Vec<i64> = base.iter().filter_map(int_of).collect();
            let mut port: Vec<i64> = fresh.iter().filter_map(int_of).collect();
            loaded.sort_unstable();
            port.sort_unstable();
            if loaded == port {
                base.to_vec()
            } else {
                fresh
            }
        }
        _ => fresh,
    }
}

/// A stat entry's values: its index, its base, its modifier (0 when none is written) and its current value.
type StatKey = (Option<Value>, Option<f32>, f32, Option<f32>);

fn float_of(value: Option<&Value>) -> Option<f32> {
    match value {
        Some(Value::Float32(f)) => Some(*f),
        _ => None,
    }
}

fn stat_key(r: &Record) -> StatKey {
    (
        r.get(L::SAVEGAME_STATPROPERTY_INDEX).cloned(),
        float_of(r.get(L::SAVEGAME_STATPROPERTY_BASE)),
        float_of(r.get(L::SAVEGAME_STATPROPERTY_MODIFIER)).unwrap_or(0.0),
        float_of(r.get(L::SAVEGAME_STATPROPERTY_CURRENT)),
    )
}

/// The stat entries in the loaded order (the engine's own, not by id): each loaded entry of a stat the port still has
/// stays as it was when the port did not change its values, else the port's entry. A stat the port has no more is
/// dropped; a stat the save did not list follows, in the port's order.
fn merge_stats(base: &[Value], fresh: Vec<Value>, generic: bool) -> Vec<Value> {
    let index_of = |v: &Value| match v {
        Value::Struct(r) => r.get(L::SAVEGAME_STATPROPERTY_INDEX).cloned(),
        _ => None,
    };
    let mut fresh: Vec<Option<Value>> = fresh.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(fresh.len());
    for old in base {
        let Value::Struct(o) = old else {
            continue;
        };
        let wanted = o.get(L::SAVEGAME_STATPROPERTY_INDEX).cloned();
        let Some(i) = fresh
            .iter()
            .position(|e| e.as_ref().and_then(index_of) == wanted)
        else {
            continue;
        };
        let Some(new) = fresh[i].take() else {
            continue;
        };
        // A current the port has none of (derived, or not kept: `STAT_DERIVED`, `STAT_NO_CURRENT`) is the loaded save's
        // when the save holds one; the entry then has the current, and no flag says otherwise
        let new = match new {
            Value::Struct(mut n) => {
                let flags = n.get(STAT_FLAGS).and_then(int_of).unwrap_or(0);
                let unknown = i64::from(STAT_DERIVED | STAT_NO_CURRENT);
                // ... but not the 0 a port-written entry pads in when it flags none (`STAT_NO_CURRENT`): the entry stays
                // without a current, as the first save wrote it (pass 703: 90,000 stat entries of the census saves
                // came back from one load and save with a stored current of 0)
                let padded = o.get(STAT_FLAGS).and_then(int_of).unwrap_or(0)
                    & i64::from(STAT_NO_CURRENT)
                    != 0;
                if flags & unknown != 0 && !padded {
                    if let Some(current) = o.get(L::SAVEGAME_STATPROPERTY_CURRENT) {
                        n.set(L::SAVEGAME_STATPROPERTY_CURRENT, current.clone());
                        n.set(STAT_FLAGS, Value::Uint8((flags & !unknown) as u8));
                    }
                }
                Value::Struct(n)
            }
            other => other,
        };
        // A changed entry is the port's values over the loaded entry (its regeneration, say, is the file's)
        let unchanged = matches!(&new, Value::Struct(n) if stat_key(n) == stat_key(o));
        let merged = match new {
            _ if unchanged => old.clone(),
            Value::Struct(n) => Value::Struct(over_base(Some(o), n, &[])),
            other => other,
        };
        // Older Rust saves can store a padded stat template inside a generic.
        // Its presence flags must travel with it, or its placeholder 0 becomes a real current.
        out.push(if generic && o.get(STAT_FLAGS).is_none() {
            unpadded_stat(merged)
        } else {
            merged
        });
    }
    out.extend(fresh.into_iter().flatten().map(
        |entry| {
            if generic {
                unpadded_stat(entry)
            } else {
                entry
            }
        },
    ));
    out
}

/// An item's place: its template and its position (the worn items' slot and weapon set; 0 0 for a carried one).
type ItemKey = (String, i64, i64);

fn item_key(r: &Record) -> ItemKey {
    let (x, y) = match r.get(L::POSITION) {
        Some(Value::Vector3f(v)) => (v[0] as i64, v[1] as i64),
        _ => (0, 0),
    };
    (template_of(r), x, y)
}

/// A carried item's key: its template. The port keeps no place for a backpack item, so the loaded place stays.
fn backpack_key(r: &Record) -> ItemKey {
    (template_of(r), 0, 0)
}

fn template_of(r: &Record) -> String {
    match r.get(L::TEMPLATERESREF) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// The items of the port, each over the loaded item of the same template and place (the first one not yet matched): the
/// loaded item's other fields (its cost and its properties) are kept, the port's fields (its id, its stack) are the port's.
fn merge_items(base: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    merge_items_by(base, fresh, item_key)
}

fn merge_backpack(base: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    merge_items_by(base, fresh, backpack_key)
}

/// A creature's abilities split by the list of their `AbilityType` (`kinds`, by ability id): spells (2), skills (3), and the
/// rest (talents, 1) as the real saves hold them. An id the sheet does not know goes in the talents.
fn split_abilities(kinds: &std::collections::HashMap<i32, i32>, granted: &[i32]) -> SavedAbilities {
    let mut out = SavedAbilities::default();
    for &a in granted {
        match kinds.get(&a) {
            Some(2) => out.spells.push(a),
            Some(3) => out.skills.push(a),
            _ => out.talents.push(a),
        }
    }
    out
}

/// An effect's place in the list: its type, its ability and its first int (the property a property effect modifies),
/// so the effects of one kind and ability that differ are matched to their own loaded entries.
fn effect_key(r: &Record) -> ItemKey {
    let kind = r.get(EFFECT_TYPE).and_then(int_of).unwrap_or(0);
    let ability = r.get(EFFECT_ABILITY).and_then(int_of).unwrap_or(0);
    let first = match r.get(EFFECT_PARAMS) {
        Some(Value::Struct(params)) => match params.get(PARAM_INTS) {
            Some(Value::List(_, items)) => items.first().and_then(int_of),
            _ => None,
        },
        _ => None,
    };
    (
        first.map_or(String::new(), |v| v.to_string()),
        kind,
        ability,
    )
}

/// The entries of the port matched to the loaded entries by `key` (in order, each loaded entry matched once): a matched
/// entry keeps the loaded entry's other fields, and the port's fields are the port's.
fn merge_items_by(base: &[Value], fresh: Vec<Value>, key: fn(&Record) -> ItemKey) -> Vec<Value> {
    // A stack or effect may share a key with another row. Reversing the index
    // makes each pop consume the first remaining row in the original save.
    let mut by_key = std::collections::HashMap::<_, Vec<&Record>>::with_capacity(base.len());
    for entry in base.iter().rev() {
        if let Value::Struct(record) = entry {
            by_key.entry(key(record)).or_default().push(record);
        }
    }
    let mut out = Vec::with_capacity(fresh.len());
    for entry in fresh {
        let Value::Struct(record) = entry else {
            out.push(entry);
            continue;
        };
        let merged = match by_key.get_mut(&key(&record)).and_then(Vec::pop) {
            Some(old) => over_base(Some(old), record, &[]),
            None => record,
        };
        out.push(Value::Struct(merged));
    }
    out
}

/// The plot words of a plot record (16403 to 16406, the flags of plot ids 32 * word + bit).
fn plot_words(r: &Record) -> [u32; 4] {
    let mut words = [0; 4];
    for (i, word) in words.iter_mut().enumerate() {
        if let Some(Value::Uint32(v)) = r.get(16403 + i as u32) {
            *word = *v;
        }
    }
    words
}

/// A list of values by index: the port's values, and the loaded ones beyond them (a value the port has none for).
fn merge_by_index(base: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    let mut out = fresh;
    out.extend(base.iter().skip(out.len()).cloned());
    out
}

/// A copy of a record with no template tag: the writer then takes the schema template that fits its values.
fn untagged(record: &Record) -> Record {
    let mut bare = Record::new();
    for (label, value) in record.fields() {
        bare.set(*label, value.clone());
    }
    bare
}

/// A script variable table with its entries written without their loaded tags. A variable's value may change its type
/// (an int for a float, say), and the writer would hold the value to the file's template for the entry. (Other records
/// keep their tags: the writer's template for an untagged record may type a vector list differently.)
fn untagged_entries(mut table: Record) -> Record {
    let entries: Vec<(u32, Value)> = table
        .fields()
        .iter()
        .map(|(label, entry)| {
            let entry = match entry {
                Value::Struct(e) | Value::Generic(e) => Value::Struct(untagged(e)),
                other => other.clone(),
            };
            (*label, entry)
        })
        .collect();
    for (label, entry) in entries {
        table.set(label, entry);
    }
    table
}

/// A list the port writes over the loaded one where the loaded entries the port writes no entry for are kept, as the
/// other maps and pins of the world map are: each loaded entry whose `key` the port has is laid over by the port's entry
/// (`over_base`), the others stay; the port's entries the load did not hold follow.
fn merge_keeping(
    base: &[Value],
    fresh: Vec<Value>,
    key: fn(&Record) -> Option<Value>,
) -> Vec<Value> {
    let mut fresh: Vec<Option<Value>> = fresh.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(base.len() + fresh.len());
    for old in base {
        let Value::Struct(o) = old else {
            out.push(old.clone());
            continue;
        };
        let hit = fresh
            .iter()
            .position(|f| matches!(f, Some(Value::Struct(n)) if key(n) == key(o)));
        match hit.and_then(|i| fresh[i].take()) {
            Some(Value::Struct(n)) => out.push(Value::Struct(over_base(Some(o), n, &[]))),
            _ => out.push(old.clone()),
        }
    }
    out.extend(fresh.into_iter().flatten());
    out
}

/// The plot list (one record per plot, by its GUID). A plot whose words the port did not change keeps its loaded record;
/// a loaded plot the port holds no flags for is written with zero words (the real saves list every plot, 898 in each); a
/// plot the save did not list is the port's.
fn merge_plots(base: &[Value], fresh: Vec<Value>) -> Vec<Value> {
    fn guid(record: &Record) -> Option<&str> {
        match record.get(PLOT_GUID) {
            Some(Value::String(id)) => Some(id),
            _ => None,
        }
    }
    // Each shipped save lists hundreds of plots, even before its first quest.
    // Keep the first fresh record for lookup, and use the list itself for output order.
    let mut by_guid = std::collections::HashMap::with_capacity(fresh.len());
    for value in &fresh {
        if let Value::Struct(record) = value {
            if let Some(id) = guid(record) {
                by_guid.entry(id).or_insert(record);
            }
        }
    }
    let mut out = Vec::with_capacity(base.len());
    let mut listed = std::collections::HashSet::with_capacity(base.len());
    for old in base {
        let Value::Struct(record) = old else {
            out.push(old.clone());
            continue;
        };
        let Some(id) = guid(record) else {
            out.push(old.clone());
            continue;
        };
        listed.insert(id);
        let words = plot_words(record);
        match by_guid.get(id).copied() {
            Some(new) if plot_words(new) != words => out.push(Value::Struct(new.clone())),
            None if words != [0; 4] => {
                let mut zero = record.clone();
                for i in 0..4 {
                    zero.set(16403 + i, Value::Uint32(0));
                }
                out.push(Value::Struct(zero));
            }
            _ => out.push(old.clone()),
        }
    }
    for new in fresh {
        if let Value::Struct(record) = new {
            if !guid(&record).is_some_and(|id| listed.contains(id)) {
                out.push(Value::Struct(record));
            }
        }
    }
    out
}

/// The movie selects a mounted pin by index. The save retains the original
/// order, including pins from packages that may have changed since it was made.
fn align_selected_pin(world_map: &mut Record, map: &str, pin: &str) {
    fn tagged(row: &Value, field: u32, tag: &str) -> bool {
        matches!(row, Value::Struct(r) | Value::Generic(r)
            if matches!(r.get(field), Some(Value::String(s)) if s.eq_ignore_ascii_case(tag)))
    }
    let Some(Value::List(_, maps)) = world_map.get(L::SAVEGAME_WORLDMAP_MAPS) else {
        return;
    };
    let Some(Value::Struct(record) | Value::Generic(record)) = maps
        .iter()
        .find(|row| tagged(row, L::SAVEGAME_WORLDMAP_MAP_NAME, map))
    else {
        return;
    };
    let Some(Value::List(_, pins)) = record.get(L::SAVEGAME_WORLDMAP_PINS) else {
        return;
    };
    if let Some(index) = pins
        .iter()
        .position(|row| tagged(row, L::SAVEGAME_WORLDMAP_PIN_TAG, pin))
    {
        world_map.set(L::SAVEGAME_WORLDMAP_LAST_PIN, Value::Uint32(index as u32));
    }
}

fn loaded_map_names(campaign: Option<&Record>) -> BTreeSet<&str> {
    let world_map = campaign.and_then(|record| record.get(L::SAVEGAME_WORLDMAP));
    let Some(Value::Struct(world_map) | Value::Generic(world_map)) = world_map else {
        return BTreeSet::new();
    };
    let Some(Value::List(_, maps)) = world_map.get(L::SAVEGAME_WORLDMAP_MAPS) else {
        return BTreeSet::new();
    };
    maps.iter()
        .filter_map(|entry| {
            let (Value::Struct(map) | Value::Generic(map)) = entry else {
                return None;
            };
            let Some(Value::String(name)) = map.get(L::SAVEGAME_WORLDMAP_MAP_NAME) else {
                return None;
            };
            Some(name.as_str())
        })
        .collect()
}

/// Write pin changes on the active maps and the last player location on each map.
/// Native travel paths belong to the individual maps and survive ordinary loads.
fn world_map_record(
    pins: &[(String, i32)],
    alt: Option<(&str, Vec<(String, i32)>)>,
    extras: &crate::world_map::SaveExtras,
    loaded_campaign: Option<&Record>,
) -> Record {
    let imported = loaded_map_names(loaded_campaign);
    let write_path = |map: &mut Record, name: &str| {
        // Original arrays survive a pin/location change without a journey.
        if !extras.paths.contains_key(name) && imported.contains(name) {
            return;
        }
        let path = extras.paths.get(name);
        let (before, after) = path.map_or((&[][..], &[][..]), |p| p.points.split_at(p.before));
        for (label, points) in [
            (L::SAVEGAME_WORLDMAP_TRAVEL_PATH, before),
            (L::SAVEGAME_WORLDMAP_POINTS, after),
        ] {
            let records = points
                .iter()
                .map(|&(x, y)| {
                    let mut point = Record::new();
                    point.set(L::SAVEGAME_WORLDMAP_POINT_X, Value::Float32(x as f32));
                    point.set(L::SAVEGAME_WORLDMAP_POINT_Y, Value::Float32(y as f32));
                    Value::Struct(point)
                })
                .collect();
            map.set(label, list(records));
        }
    };
    let map = |name: &str, pins: &[(String, i32)]| {
        let pins = pins
            .iter()
            .map(|(tag, state)| {
                let mut pin = Record::new();
                if let Some(id) = extras.object_ids.get(tag) {
                    pin.set(OBJECT_ID, Value::Uint32(id.0));
                }
                pin.set(L::SAVEGAME_WORLDMAP_PIN_TAG, Value::String(tag.clone()));
                pin.set(L::SAVEGAME_WORLDMAP_PIN_STATE, Value::Sint32(*state));
                let recent = extras.recent.contains(&tag.to_lowercase());
                pin.set(
                    L::SAVEGAME_WORLDMAP_PIN_RECENT,
                    Value::Sint32(i32::from(recent)),
                );
                let history = extras.history.get(&tag.to_ascii_lowercase());
                pin.set(
                    L::SAVEGAME_WORLDMAP_PIN_SEEN,
                    Value::Sint32(i32::from(history.is_some_and(|h| h.activated))),
                );
                pin.set(
                    L::SAVEGAME_WORLDMAP_PIN_LAST_STATE,
                    Value::Sint32(history.map_or(*state, |h| h.last_state)),
                );
                if let Some(&strref) = extras.names.get(tag) {
                    pin.set(
                        L::SAVEGAME_WORLDMAP_PIN_NAME,
                        Value::TlkString(strref, String::new()),
                    );
                }
                Value::Struct(pin)
            })
            .collect();
        let mut map = Record::new();
        if let Some(id) = extras.object_ids.get(name) {
            map.set(OBJECT_ID, Value::Uint32(id.0));
        }
        map.set(L::SAVEGAME_WORLDMAP_MAP_NAME, Value::String(name.into()));
        let area = extras.player_locations.get(name).map(String::as_str);
        map.set(
            L::SAVEGAME_WORLDMAP_MAP_AREA,
            Value::String(area.unwrap_or("").into()),
        );
        map.set(L::SAVEGAME_WORLDMAP_PINS, list(pins));
        write_path(&mut map, name);
        Value::Struct(map)
    };
    let active_map = alt.as_ref().map_or("wide_open_world", |(tag, _)| *tag);
    let primary = extras.selected_primary.as_deref().unwrap_or(active_map);
    let mut world_map = Record::new();
    let maps = if !extras.initial_maps.is_empty() && imported.is_empty() {
        world_map.set(
            L::SAVEGAME_WORLDMAP_LAST_PIN,
            Value::Uint32(extras.last_pin.unwrap_or(0)),
        );
        extras
            .initial_maps
            .iter()
            .map(|(tag, pins)| map(tag, pins))
            .collect()
    } else {
        let mut maps = vec![map("wide_open_world", pins)];
        if let Some((name, alt_pins)) = alt {
            maps.push(map(name, &alt_pins));
        }
        let other_maps: BTreeSet<_> = extras
            .player_locations
            .keys()
            .chain(extras.changed_map_pins.keys())
            .chain(extras.paths.keys())
            .collect();
        for name in other_maps {
            if name == "wide_open_world" || name == active_map {
                continue;
            }
            let mut entry = Record::new();
            if let Some(id) = extras.object_ids.get(name) {
                entry.set(OBJECT_ID, Value::Uint32(id.0));
            }
            entry.set(L::SAVEGAME_WORLDMAP_MAP_NAME, Value::String(name.clone()));
            if let Some(area) = extras.player_locations.get(name) {
                entry.set(L::SAVEGAME_WORLDMAP_MAP_AREA, Value::String(area.clone()));
            }
            if let Some(changes) = extras.changed_map_pins.get(name) {
                let pins = changes
                    .iter()
                    .map(|(tag, state)| {
                        let mut pin = Record::new();
                        if let Some(id) = extras.object_ids.get(tag) {
                            pin.set(OBJECT_ID, Value::Uint32(id.0));
                        }
                        pin.set(L::SAVEGAME_WORLDMAP_PIN_TAG, Value::String(tag.clone()));
                        pin.set(L::SAVEGAME_WORLDMAP_PIN_STATE, Value::Sint32(*state));
                        let tag = tag.to_ascii_lowercase();
                        if let Some(history) = extras.history.get(&tag) {
                            pin.set(
                                L::SAVEGAME_WORLDMAP_PIN_LAST_STATE,
                                Value::Sint32(history.last_state),
                            );
                            pin.set(
                                L::SAVEGAME_WORLDMAP_PIN_SEEN,
                                Value::Sint32(i32::from(history.activated)),
                            );
                            pin.set(
                                L::SAVEGAME_WORLDMAP_PIN_RECENT,
                                Value::Sint32(i32::from(extras.recent.contains(&tag))),
                            );
                        }
                        Value::Struct(pin)
                    })
                    .collect();
                entry.set(L::SAVEGAME_WORLDMAP_PINS, list(pins));
            }
            write_path(&mut entry, name);
            maps.push(Value::Struct(entry));
        }
        maps
    };
    if let Some(last) = extras.last_pin {
        world_map.set(L::SAVEGAME_WORLDMAP_LAST_PIN, Value::Uint32(last));
    }
    world_map.set(
        L::SAVEGAME_WORLDMAP_GUI_STATUS,
        Value::Uint32(extras.gui_status as u32),
    );
    world_map.set(
        L::SAVEGAME_WORLDMAP_SECONDARY,
        Value::String(extras.secondary.unwrap_or("").into()),
    );
    world_map.set(L::SAVEGAME_WORLDMAP_PRIMARY, Value::String(primary.into()));
    world_map.set(L::SAVEGAME_WORLDMAP_MAPS, list(maps));
    world_map
}

/// The hero's class (stat 27), gender (2 female, as the appearance's gender field) and race (`race_base` row), the `.met`'s
/// 16803 to 16805 (see [`met_record`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetHero {
    pub class: i32,
    pub gender: i32,
    pub race: i32,
    /// Stat 37 in the save metadata (16806), also used in the background table row ID.
    pub background: i32,
}

impl Default for MetHero {
    /// The one hero of the 21 real saves.
    fn default() -> Self {
        MetHero {
            class: 3,
            gender: 2,
            race: 1,
            background: 5,
        }
    }
}

/// The `.das.met` of a save: the display fields the load screen shows (`16800` area, `16801` time
/// played, `16802` level, `16807` the hero's name). The values follow the real `.met`
/// (gaps/saves.md section 6); the layout is confirmed on the real files only for these labels.
pub fn met_record(
    area: &str,
    seconds: i64,
    level: u32,
    hero: &str,
    identity: MetHero,
    story: &str,
) -> Record {
    let mut r = Record::new();
    // 16511 is the load screen's story-so-far line: the followed quest's current step (GUESSED from the one real text
    // read, a 370-byte string of the hero's language; see `World::story_text`)
    r.set(16511, Value::String(story.into()));
    r.set(16800, Value::String(area.into()));
    r.set(16801, Value::Sint32(seconds as i32));
    r.set(16802, Value::Sint32(level as i32));
    // 16803..16806: the load list's class icon reads them. The exe fills them from the hero (0x648110): stat 27 (the
    // class), a byte of the creature, the race (0x6a7d90) and stat 37. All 21 real saves are one hero (3, 2, 1, 5), so
    r.set(16803, Value::Sint32(identity.class));
    r.set(16804, Value::Sint32(identity.gender));
    r.set(16805, Value::Sint32(identity.race));
    r.set(16806, Value::Sint32(identity.background));
    r.set(16807, Value::String(hero.into()));
    r.set(16808, Value::String(area.into()));
    r
}

/// The time played of the save at `das` (a `savegame.das` path): the `16801` of the `.met` next to it. None when the
/// `.met` is missing, unreadable or has no time.
pub fn played_seconds_of(das: &Path) -> Option<i64> {
    let met = std::fs::read(das.with_added_extension("met")).ok()?;
    let record = das::parse_met(&met).ok()?;
    match record.get(16801)? {
        Value::Sint32(v) => Some(i64::from(*v)),
        Value::Uint32(v) => Some(i64::from(*v)),
        _ => None,
    }
}

/// Write a slot: `Slot_<number>` under `saves` (the `Saves` folder), with `savegame.das` and
/// `savegame.das.met`, and a screenshot when supplied. Returns the published folder.
pub fn write_slot(
    saves: &Path,
    number: u32,
    root: &Record,
    met: &Record,
    screen: Option<&[u8]>,
) -> Result<PathBuf> {
    write_save(saves, &format!("Slot_{number}"), root, met, screen)
}

/// The quick save's folder. The exe names a save folder by its kind and number (0x642c70: `Slot_`, `AutoSave_`,
/// `QuickSave_`, `PostCampaign_`) and gives the quick save one number only (0x6d0a50: the kind's limit is 2, so
/// numbers run from 1 to 1), so each quick save writes over the last.
pub const QUICK_SAVE: &str = "QuickSave_1";
static QUICK_HISTORY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub fn latest_backup(saves: &Path) -> Option<std::path::PathBuf> {
    let _guard = crate::save_files::read_guard(saves).ok()?;
    std::fs::read_dir(saves.join(".opendao-history"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let i = e
                .file_name()
                .to_str()?
                .strip_prefix("QuickSave_")?
                .parse::<u64>()
                .ok()?;
            let p = e.path().join("savegame.das");
            (e.file_type().ok()?.is_dir() && p.is_file()).then_some((i, p))
        })
        .max_by_key(|&(i, _)| i)
        .map(|(_, p)| p)
}

pub fn set_quick_history(count: usize) {
    QUICK_HISTORY.store(count.min(20), std::sync::atomic::Ordering::Relaxed);
}
pub(crate) fn history_count() -> usize {
    QUICK_HISTORY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Write a save into the folder `name` under `saves` (see [`write_slot`]).
pub fn write_save(
    saves: &Path,
    name: &str,
    root: &Record,
    met: &Record,
    screen: Option<&[u8]>,
) -> Result<PathBuf> {
    write_save_with_portrait(saves, name, root, met, screen, None, || None)
}

/// Prepare the portrait in the same generation as the save, metadata, screenshot and retained
/// sidecars. A game loaded from a slot uses its portrait, otherwise the frame supplies a new one
/// only when there is no existing portrait.
pub fn write_save_with_portrait(
    saves: &Path,
    name: &str,
    root: &Record,
    met: &Record,
    screen: Option<&[u8]>,
    loaded: Option<&Path>,
    frame_jpg: impl FnOnce() -> Option<Vec<u8>>,
) -> Result<PathBuf> {
    let das_bytes = das::write(root)?;
    let met_bytes = das::write_met(met)?;
    let folder = crate::save_files::publish(saves, name, |stage| {
        use crate::save_files::write_file;
        write_file(&stage.join("savegame.das"), &das_bytes)?;
        write_file(&stage.join("savegame.das.met"), &met_bytes)?;
        if let Some(dds) = screen {
            write_file(&stage.join("screen.dds"), dds)?;
        }
        if let Some(jpg) = loaded.map(portrait_path).transpose()?.flatten() {
            let bytes = std::fs::read(&jpg)?;
            write_file(&stage.join(jpg.file_name().unwrap()), &bytes)?;
        } else if portrait_path(stage)?.is_none() {
            if let Some(hero) = saves.parent().and_then(Path::file_name) {
                if let Some(jpg) = frame_jpg() {
                    let mut filename = hero.to_os_string();
                    filename.push(".jpg");
                    write_file(&stage.join(filename), &jpg)?;
                }
            }
        }
        Ok(())
    })?;
    // The character-level portrait is shared across slots. Publish a complete, already durable
    // image without replacing any previous character portrait.
    if let (Some(character), Ok(Some(jpg))) = (saves.parent(), portrait_path(&folder)) {
        let _ = std::fs::hard_link(&jpg, character.join(jpg.file_name().unwrap()));
    }
    Ok(folder)
}

fn portrait_path(folder: &Path) -> std::io::Result<Option<PathBuf>> {
    let entries = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
        {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Read the session and its play time from one published generation. A direct load also recovers
/// an interrupted replacement on filesystems without atomic directory exchange.
pub fn read_slot(das: &Path) -> std::io::Result<(Vec<u8>, Option<i64>)> {
    let _guard = das
        .parent()
        .and_then(Path::parent)
        .map(crate::save_files::read_guard)
        .transpose()?;
    Ok((std::fs::read(das)?, played_seconds_of(das)))
}

/// Carry the hero portrait of the save folder `from` into the save folder `to` and the character folder above `to`'s `Saves`
/// folder, as the original's save writer keeps `<hero>.jpg` there (`FUN_00646280`; audit-saves row 5). The port cannot make
/// a JPEG, so only a game loaded from a save has one. A missing portrait, or a failed copy, is no error: a save has no
/// need of it. The character folder's copy is kept if it is there.
pub fn carry_portrait(from: &Path, to: &Path) {
    let Some(jpg) = std::fs::read_dir(from).ok().and_then(|dir| {
        dir.flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg")))
    }) else {
        return;
    };
    let Some(name) = jpg.file_name() else { return };
    if from != to {
        let _ = std::fs::copy(&jpg, to.join(name));
    }
    if let Some(hero_folder) = to.parent().and_then(Path::parent) {
        let dest = hero_folder.join(name);
        if !dest.exists() {
            let _ = std::fs::copy(&jpg, dest);
        }
    }
}

/// Whether the save folder `folder` holds a hero portrait (a `.jpg`).
pub fn has_portrait(folder: &Path) -> bool {
    std::fs::read_dir(folder).is_ok_and(|dir| {
        dir.flatten().any(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("jpg"))
        })
    })
}

/// Write the hero portrait `jpg` into save folder `folder` and, when it has none, the character folder above `Saves`,
/// named for the character folder (`Characters/<hero>/<hero>.jpg`, as the sample saves are laid out; the exe's writer
/// `FUN_00646280` is not read, so the name is GUESSED). A failed write is no error: the save does not need it.
pub fn write_portrait(folder: &Path, jpg: &[u8]) {
    let Some(hero_folder) = folder.parent().and_then(Path::parent) else {
        return;
    };
    let Some(hero) = hero_folder.file_name() else {
        return;
    };
    let name = format!("{}.jpg", hero.to_string_lossy());
    let _ = std::fs::write(folder.join(&name), jpg);
    let dest = hero_folder.join(&name);
    if !dest.exists() {
        let _ = std::fs::write(dest, jpg);
    }
}

/// The port's game clock in ms, saved under PORT_STATE (labels of the port's own block).
pub(crate) const PORT_CLOCK: u32 = 90002;

/// One day in ms: the saved queue's day and time of day split a due time on the port's clock.
pub(crate) const DAY_MS: u64 = 86_400_000;

/// The entries of `pairs` (index, value) as a list with one slot per index up to the largest. A missing index
/// keeps `fill`, which is what the engine answers for an unset event variable (0, 0.0, "", no object).
fn dense<T: Clone>(pairs: &[(usize, T)], fill: T) -> Vec<T> {
    let len = pairs.iter().map(|(i, _)| i + 1).max().unwrap_or(0);
    let mut out = vec![fill; len];
    for (i, v) in pairs {
        out[*i] = v.clone();
    }
    out
}

impl World {
    /// The ids a save writes for the port's objects: an object a save gave the port (`saved_ids`) is written under that
    /// save's id, so every record the port passes through (an area it did not enter, an effect the hero made there, an
    /// object variable) still names it. The original keeps the ids it reads; with the port's own ids, its load of a port
    /// save lost the hero from the party (Slot_7, pass 484: 245 references to id 121, 6 rewritten). An object new to the
    /// session keeps its port id (above any id the original writes), unless the loaded save already uses that id for
    /// another object (a port save loaded again): then it takes a free id below the port's range.
    pub(crate) fn write_ids(&self) -> std::collections::HashMap<u32, u32> {
        let mut ids: std::collections::HashMap<u32, u32> = self
            .saved_ids
            .iter()
            .map(|(&saved, &id)| (id.0, saved))
            .collect();
        let mut loaded = std::collections::HashSet::new();
        if let Some(tree) = &self.loaded.tree {
            collect_object_ids(tree, &mut loaded);
        }
        let mut fresh = 0x3F00_0000u32;
        for id in self.objects.ids() {
            if ids.contains_key(&id.0) || !loaded.contains(&id.0) {
                continue;
            }
            while loaded.contains(&fresh) {
                fresh += 1;
            }
            ids.insert(id.0, fresh);
            fresh += 1;
        }
        ids
    }

    /// The pending delayed events as the save holds them. A due time is on the world timer (`world_timer_ms`), split into
    /// its day and time of day, as the original writes them (Slot_14: day 450332, due 5792437 to 5798281 ms of that day);
    /// the timer is saved too, so a load keeps the remaining delay. The event's own variables go into ints, floats,
    /// strings and objects by index (`event:<kind>:<index>`).
    pub(crate) fn saved_queue(&self) -> Vec<SavedEvent> {
        // The due time is the timer's ms at the load plus the time from the load to the due, both kept to the nanosecond:
        // two truncated durations (the timer's and the due's) lost 1 ms on every entry (Pass 507)
        let (base_ms, base_at) = self
            .world_timer_base
            .unwrap_or((0, std::time::Duration::ZERO));
        self.queue
            .delayed_entries()
            .into_iter()
            .map(|(due, pending)| {
                let event = &pending.event;
                let mut ints = Vec::new();
                let mut floats = Vec::new();
                let mut strings = Vec::new();
                let mut booleans = Vec::new();
                let mut vectors = Vec::new();
                let mut resources = Vec::new();
                let mut objects = Vec::new();
                for (name, value) in event.variables.entries() {
                    let Some((kind, index)) =
                        name.strip_prefix("event:").unwrap_or(name).split_once(':')
                    else {
                        continue;
                    };
                    let Ok(index) = index.parse::<usize>() else {
                        continue;
                    };
                    if index >= 1 << 20 {
                        continue;
                    }
                    match (kind, value) {
                        ("location", nwscript::Variable::Vector(v)) => vectors.push((index, *v)),
                        ("b", nwscript::Variable::Int(v)) => booleans.push((index, *v as u8)),
                        ("r", nwscript::Variable::String(v)) => resources.push((index, v.clone())),
                        ("i", nwscript::Variable::Int(v)) => ints.push((index, *v)),
                        ("f", nwscript::Variable::Float(v)) => floats.push((index, *v)),
                        ("s", nwscript::Variable::String(v)) => strings.push((index, v.clone())),
                        ("o", nwscript::Variable::Object(v)) => objects.push((index, v.0)),
                        _ => {}
                    }
                }
                let due_ms = base_ms
                    + (due.as_nanos() as i64 - base_at.as_nanos() as i64).div_euclid(1_000_000);
                SavedEvent {
                    day: due_ms.div_euclid(DAY_MS as i64),
                    time: due_ms.rem_euclid(DAY_MS as i64),
                    priority: i64::from(event.queue_class),
                    caller: event.caller.0,
                    recipient: event.recipient().0,
                    event_type: i64::from(event.event_type.0),
                    creator: event.creator.0,
                    target: event.target.0,
                    ints: dense(&ints, 0),
                    floats: dense(&floats, 0.0),
                    booleans: dense(&booleans, 0),
                    vectors: dense(&vectors, [0.0; 3]),
                    orientations: event.orientations.clone(),
                    resources: dense(&resources, String::new()),
                    strings: dense(&strings, String::new()),
                    objects: dense(&objects, ObjectId::INVALID.0),
                    script: pending.script.clone().unwrap_or_default(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{object_type, Object};

    /// A port-written save has what the game's loader checks first (`das::tests::passes_the_games_loader_checks`,
    /// mirrored from `FUN_006454d0` and `FUN_00645510`): the 16004 `SAVEGAME_VERSION` struct with a build of at
    /// least 8183. Its `.met` has the fields the real ones all have (16803 to 16806).
    #[test]
    fn a_snapshot_passes_the_games_loader_checks() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        assert_eq!(das::tests::passes_the_games_loader_checks(&bytes), Ok(()));
        let met = das::parse_met(
            &das::write_met(&met_record("tomb", 90, 7, "Hero", MetHero::default(), "")).unwrap(),
        )
        .unwrap();
        for label in 16803..=16806 {
            assert!(met.get(label).is_some(), "the .met lacks {label}");
        }
    }

    /// The entry facing (17103) is the hero's local +Y: Slot_1 holds the quaternion (0, 0, -0.9165425, 0.39993742) and
    /// the facing (0.7331193, -0.6801, 0). The writer wrote +X, a quarter turn off, in all 21 load-and-resave pairs.
    #[test]
    fn the_entry_facing_is_the_heros_forward_axis() {
        use crate::world::test_world;

        let mut world = test_world();
        let mut hero = Object::new(object_type::CREATURE, "hero");
        hero.orientation = [0.0, 0.0, -0.916_542_5, 0.399_937_42];
        let hero = world.insert(hero);
        world.set_hero_for_tests(hero);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        let Some(Value::Vector3f(v)) = campaign.get(CIF_ORIENTATION) else {
            panic!("no entry facing");
        };
        assert!(
            (v[0] - 0.733_119_3).abs() < 1e-4 && (v[1] + 0.6801).abs() < 1e-4,
            "{v:?}"
        );
    }

    /// A stat entry merged into a stat sheet the file holds as a generic leaves out the values the port has none of, and
    /// the port's flags: Slot_7's area creatures hold stat 39 with no current, which the port wrote as 0.0 and a flag.
    #[test]
    fn a_generic_stat_sheet_holds_no_padding() {
        let mut old = Record::new();
        old.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(39));
        old.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(1.0));
        let mut loaded = Record::new();
        loaded.set(0, Value::Struct(old));
        let mut base = Record::new();
        base.set(L::SAVEGAME_STATLIST, Value::Generic(loaded));
        let mut new = Record::new();
        new.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(39));
        new.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(2.0));
        new.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(0.0));
        new.set(STAT_FLAGS, Value::Uint8(STAT_NO_CURRENT));
        let mut fresh = Record::new();
        fresh.set(
            L::SAVEGAME_STATLIST,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(new)]),
        );
        let merged = over_base(Some(&base), fresh, &[]);
        let Some(Value::Generic(list)) = merged.get(L::SAVEGAME_STATLIST) else {
            panic!("the sheet is not a generic");
        };
        let Some(Value::Struct(entry)) = list.get(0) else {
            panic!("no entry");
        };
        assert_eq!(
            entry.get(L::SAVEGAME_STATPROPERTY_BASE),
            Some(&Value::Float32(2.0))
        );
        assert_eq!(entry.get(L::SAVEGAME_STATPROPERTY_CURRENT), None);
        assert_eq!(entry.get(STAT_FLAGS), None);
    }

    /// An entry an earlier save flagged as having no base (`STAT_NO_BASE`, its 0.0 base is padding) that the port now writes
    /// with a base (the derived one) is not flagged by the next load and save: the stale flag made the port read its own
    /// base back as none.
    #[test]
    fn a_base_written_over_a_flagged_no_base_entry_clears_the_flag() {
        use crate::save_session::STAT_NO_BASE;
        let mut old = Record::new();
        old.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(7));
        old.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(0.0));
        old.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(165.0));
        old.set(STAT_FLAGS, Value::Uint8(STAT_NO_BASE));
        let mut new = Record::new();
        new.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(7));
        new.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(100.0));
        new.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(165.0));
        new.set(STAT_FLAGS, Value::Uint8(0));
        let merged = merge_stats(&[Value::Struct(old)], vec![Value::Struct(new)], false);
        let Some(Value::Struct(entry)) = merged.first() else {
            panic!("no entry");
        };
        assert_eq!(
            entry.get(L::SAVEGAME_STATPROPERTY_BASE),
            Some(&Value::Float32(100.0))
        );
        assert_eq!(entry.get(STAT_FLAGS).and_then(int_of).unwrap_or(0), 0);
    }

    /// A stat entry the first save flagged as having no current (`STAT_NO_CURRENT`, the 0.0 beside it is padding) is not
    /// given that 0 as a stored current by the next load and save (pass 703), while a real save's entry (no flags) is.
    #[test]
    fn a_padded_current_is_not_taken_as_a_stored_one_by_the_next_save() {
        let entry = |current: Option<f32>, flags: Option<u8>| {
            let mut e = Record::new();
            e.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(23));
            e.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(2.25));
            e.set(
                L::SAVEGAME_STATPROPERTY_CURRENT,
                Value::Float32(current.unwrap_or(0.0)),
            );
            if let Some(flags) = flags {
                e.set(STAT_FLAGS, Value::Uint8(flags));
            }
            Value::Struct(e)
        };
        let current_and_flags = |merged: Vec<Value>| match &merged[0] {
            Value::Struct(e) => (
                e.get(L::SAVEGAME_STATPROPERTY_CURRENT).cloned(),
                e.get(STAT_FLAGS).cloned(),
            ),
            other => panic!("{other:?}"),
        };
        // Written by the port: padded 0.0 and the flag. The merge keeps the flag and the padding
        let padded = merge_stats(
            &[entry(None, Some(STAT_NO_CURRENT))],
            vec![entry(None, Some(STAT_NO_CURRENT))],
            false,
        );
        assert_eq!(
            current_and_flags(padded),
            (
                Some(Value::Float32(0.0)),
                Some(Value::Uint8(STAT_NO_CURRENT))
            )
        );
        // A real save's entry (no flags) holds a current of its own: it stays, and the entry stays a real save's
        let real = merge_stats(
            &[entry(Some(7.0), None)],
            vec![entry(None, Some(STAT_NO_CURRENT))],
            false,
        );
        assert_eq!(current_and_flags(real), (Some(Value::Float32(7.0)), None));
    }

    #[test]
    fn a_port_id_is_written_below_the_originals_range() {
        use crate::save_session::{OBJECT_ID, SCRIPT_VAR_VALUE};
        // A saved id (300) stays; the port's 0x40000002 becomes 301 in the item and in the variable naming it; the
        // invalid object stays invalid
        let mut item = Record::new();
        item.set(OBJECT_ID, Value::Sint32(0x4000_0002));
        let mut var = Record::new();
        var.set(SCRIPT_VAR_VALUE, Value::Uint32(0x4000_0002));
        let mut none = Record::new();
        none.set(16600, Value::Uint32(nwscript::ObjectId::INVALID.0));
        let mut root = Record::new();
        root.set(OBJECT_ID, Value::Sint32(300));
        root.set(1, list(vec![Value::Struct(item), Value::Struct(none)]));
        root.set(2, Value::Struct(var));
        let out = compact_ids(&root);
        let mut ids = std::collections::HashSet::new();
        collect_object_ids(&out, &mut ids);
        assert_eq!(ids, [300, 301].into());
        let Some(Value::Struct(var)) = out.get(2) else {
            panic!("the variable");
        };
        assert_eq!(var.get(SCRIPT_VAR_VALUE), Some(&Value::Uint32(301)));
        let Some(Value::List(_, items)) = out.get(1) else {
            panic!("the list");
        };
        let Value::Struct(none) = &items[1] else {
            panic!("the bag record");
        };
        assert_eq!(
            none.get(16600),
            Some(&Value::Uint32(nwscript::ObjectId::INVALID.0))
        );
    }

    /// A written trigger is keyed by the index of the loaded trigger of its template and place, so it lays over its own
    /// record (the geometry the port does not write). The port's order (here the reverse) is not the file's.
    #[test]
    fn a_trigger_is_written_over_its_own_loaded_record() {
        use crate::save_session::{set_area_triggers, trigger_list, TriggerSave, AREA_TRIGGERS};
        let trigger = |template: &str, x: f32| TriggerSave {
            template: template.into(),
            tag: String::new(),
            position: [x, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            geometry: Vec::new(),
            active: 1,
            variables: Vec::new(),
        };
        let mut base = Record::new();
        set_area_triggers(
            &mut base,
            &[trigger("gentr_autosave", 1.0), trigger("door_tr", 9.0)],
        );
        if let Some(Value::Struct(table)) = base.get(AREA_TRIGGERS).cloned() {
            let mut table = table;
            if let Some(Value::Struct(first)) = table.get(0).cloned() {
                let mut first = first;
                first.set(16210, Value::Sint32(42));
                table.set(0, Value::Struct(first));
            }
            base.set(AREA_TRIGGERS, Value::Struct(table));
        }
        let mut entry = Record::new();
        let mut off = trigger("gentr_autosave", 1.0);
        off.active = 0;
        set_area_triggers(&mut entry, &[trigger("door_tr", 9.0), off]);
        let merged = over_base(Some(&base), aligned_triggers(&base, entry), &[]);
        let read = trigger_list(&merged);
        assert_eq!(read.len(), 2);
        assert_eq!(
            (read[0].template.as_str(), read[0].active),
            ("gentr_autosave", 0)
        );
        let Some(Value::Struct(table)) = merged.get(AREA_TRIGGERS) else {
            panic!("no triggers");
        };
        let Some(Value::Struct(first)) = table.get(0) else {
            panic!("no trigger 0");
        };
        assert_eq!(
            first.get(16210),
            Some(&Value::Sint32(42)),
            "the autosave keeps its own record"
        );
    }

    /// Pass 703: a trigger's locals are laid over the loaded ones by name, not by index. The loaded table holds a local at
    /// its declared default (AMBIENT_ANIM_FREQ_OVERRIDE 0.0) that the port leaves out; by index the next local took its place
    /// and the last was written twice.
    #[test]
    fn a_triggers_locals_keep_their_names_through_a_save() {
        use crate::save_session::{set_area_triggers, trigger_list, ScriptValue, TriggerSave};
        let trigger = |variables: Vec<(String, ScriptValue)>| TriggerSave {
            template: "gen_ambient".into(),
            tag: String::new(),
            position: [1.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            geometry: Vec::new(),
            active: 1,
            variables,
        };
        let loaded = vec![
            ("FREQ".to_string(), ScriptValue::Float(0.0)),
            ("PATTERN".to_string(), ScriptValue::Int(3)),
            ("FILTER".to_string(), ScriptValue::Str("cr_a".into())),
        ];
        let mut base = Record::new();
        set_area_triggers(&mut base, &[trigger(loaded.clone())]);
        let mut entry = Record::new();
        set_area_triggers(&mut entry, &[trigger(loaded[1..].to_vec())]);
        let merged = over_base(Some(&base), aligned_triggers(&base, entry), &[]);
        assert_eq!(trigger_list(&merged)[0].variables, loaded);
    }

    /// The entry place (17102) is the controlled character's, not the hero's: Slot_7 is saved with Morrigan controlled
    /// and holds her position, in the input and in the original's re-save of it.
    #[test]
    fn the_entry_place_is_the_controlled_characters() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut morrigan = Object::new(object_type::CREATURE, "gen00fl_morrigan");
        morrigan.position = [-187.986_8, 87.580_27, -8.562_346];
        let morrigan = world.insert(morrigan);
        world.join_party(morrigan);
        world.select_members(&[morrigan]);
        assert_eq!(world.party_leader(), Some(morrigan));
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        assert_eq!(
            campaign.get(CIF_POSITION),
            Some(&Value::Vector3f([-187.986_8, 87.580_27, -8.562_346]))
        );
    }

    /// A loaded save's portrait is copied into the new save and the character folder.
    #[test]
    fn a_loaded_saves_portrait_is_carried_into_the_new_save() {
        let dir = std::env::temp_dir().join(format!("origins_engine_portrait_{}", std::process::id()));
        let from = dir.join("Characters/Hero/Saves/Slot_1");
        let to = dir.join("Characters/Hero/Saves/Slot_2");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(from.join("Hero.jpg"), b"jpg").unwrap();
        carry_portrait(&from, &to);
        assert_eq!(std::fs::read(to.join("Hero.jpg")).unwrap(), b"jpg");
        assert_eq!(
            std::fs::read(dir.join("Characters/Hero/Hero.jpg")).unwrap(),
            b"jpg"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selecting_a_destination_keeps_its_identity_in_the_merged_save() {
        let extras = crate::world_map::SaveExtras::default();
        let pins = |tags: &[&str]| {
            tags.iter()
                .map(|tag| (tag.to_string(), 2))
                .collect::<Vec<_>>()
        };
        let old = world_map_record(&pins(&["third_party", "base"]), None, &extras, None);
        let fresh = world_map_record(&pins(&["base", "offer", "village"]), None, &extras, None);
        let mut merged = over_base(Some(&old), fresh, &[]);
        for (tag, expected) in [("base", 1), ("offer", 2), ("village", 3)] {
            align_selected_pin(&mut merged, "wide_open_world", tag);
            assert_eq!(
                merged.get(L::SAVEGAME_WORLDMAP_LAST_PIN),
                Some(&Value::Uint32(expected))
            );
        }
    }

    /// A map record holds each pin's name, last state and new-pin marker, and the player's area and place on the map.
    #[test]
    fn a_world_map_record_holds_the_pin_extras_and_the_players_place() {
        let mut extras = crate::world_map::SaveExtras::default();
        extras.names.insert("wml_wow_docks".into(), 377994);
        extras.recent.insert("wml_wow_docks".into());
        extras
            .player_locations
            .insert("wide_open_world".into(), "cir100ar_docks".into());
        extras.paths.insert(
            "wide_open_world".into(),
            crate::world_map::TravelPath {
                points: vec![(239.0, 295.0)],
                before: 0,
            },
        );
        let record = world_map_record(&[("wml_wow_docks".into(), 2)], None, &extras, None);
        let Some(Value::List(_, maps)) = record.get(L::SAVEGAME_WORLDMAP_MAPS) else {
            panic!("no maps");
        };
        let Value::Struct(map) = &maps[0] else {
            panic!()
        };
        assert_eq!(
            map.get(L::SAVEGAME_WORLDMAP_MAP_AREA),
            Some(&Value::String("cir100ar_docks".into()))
        );
        let Some(Value::List(_, points)) = map.get(L::SAVEGAME_WORLDMAP_POINTS) else {
            panic!("no points");
        };
        let Value::Struct(point) = &points[0] else {
            panic!()
        };
        assert_eq!(
            point.get(L::SAVEGAME_WORLDMAP_POINT_X),
            Some(&Value::Float32(239.0))
        );
        let Some(Value::List(_, pins)) = map.get(L::SAVEGAME_WORLDMAP_PINS) else {
            panic!("no pins");
        };
        let Value::Struct(pin) = &pins[0] else {
            panic!()
        };
        assert_eq!(
            pin.get(L::SAVEGAME_WORLDMAP_PIN_RECENT),
            Some(&Value::Sint32(1))
        );
        assert_eq!(
            pin.get(L::SAVEGAME_WORLDMAP_PIN_LAST_STATE),
            Some(&Value::Sint32(2))
        );
        assert_eq!(
            pin.get(L::SAVEGAME_WORLDMAP_PIN_NAME),
            Some(&Value::TlkString(377994, String::new()))
        );
    }

    /// A new game's portrait is written beside the save and, once, in the character folder.
    #[test]
    fn a_written_portrait_goes_beside_the_save_and_in_the_character_folder() {
        let dir = std::env::temp_dir().join(format!("origins_engine_portrait_w_{}", std::process::id()));
        let slot = dir.join("Characters/Alex/Saves/Slot_1");
        std::fs::create_dir_all(&slot).unwrap();
        assert!(!has_portrait(&slot));
        write_portrait(&slot, b"jpg");
        assert!(has_portrait(&slot));
        assert_eq!(std::fs::read(slot.join("Alex.jpg")).unwrap(), b"jpg");
        assert_eq!(
            std::fs::read(dir.join("Characters/Alex/Alex.jpg")).unwrap(),
            b"jpg"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A waypoint's map note a script turned on is written to 16015 and put back by the restore's reader and
    /// `restore_waypoint_notes`.
    #[test]
    fn a_waypoint_note_a_script_turned_on_is_saved_and_restored() {
        use crate::waypoint::WaypointNote;
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "tomb");
        let mut wp = Object::new(object_type::WAYPOINT, "wp_note");
        wp.area = Some(area);
        let wp = world.insert(wp);
        let note = WaypointNote {
            has: true,
            enabled: false,
            kind: 3,
            text_ref: 99,
        };
        world.waypoint_notes.insert(wp, note.clone());
        let before = crate::save_session::saved_waypoint_notes(
            &world.snapshot(Clock { seconds: 0 }).unwrap(),
            "tomb",
        );
        assert_eq!(before, [("wp_note".to_string(), false)]);
        world.set_map_pin_state(wp, 1);
        let root = world.snapshot(Clock { seconds: 0 }).unwrap();
        let saved = crate::save_session::saved_waypoint_notes(&root, "tomb");
        assert_eq!(saved, [("wp_note".to_string(), true)]);
        // A fresh load of the area: the file says disabled, the save says enabled
        world.set_map_pin_state(wp, 0);
        world.script.state.clear_map_pin_for_tests(wp);
        world.restore_waypoint_notes(&saved);
        assert_eq!(world.map_pin_state(wp), Some(1));
    }

    #[test]
    fn a_previously_visited_area_keeps_its_entry_waypoint() {
        use crate::save_session::{current_area_entry, saved_waypoint_notes, AREA_WAYPOINTS};
        use crate::waypoint::WaypointNote;
        let mut world = crate::world::test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "old_area");
        let mut entrance = Object::new(object_type::WAYPOINT, "wp_entrance");
        entrance.area = Some(area);
        entrance.position = [12.0, 5.0, 1.0];
        let entrance = world.insert(entrance);
        world.waypoint_notes.insert(
            entrance,
            WaypointNote {
                has: true,
                enabled: false,
                kind: 3,
                text_ref: 99,
            },
        );
        world.set_map_pin_state(entrance, 1);
        world.leave_area();
        area_named(&mut world, "another_area");

        let root = world.snapshot(Clock { seconds: 0 }).unwrap();
        assert_eq!(
            saved_waypoint_notes(&root, "old_area"),
            [("wp_entrance".into(), true)]
        );
        let entry = current_area_entry(&root, "old_area").unwrap();
        let Some(Value::List(_, rows)) = entry.get(AREA_WAYPOINTS) else {
            panic!("the visited area has no waypoint list");
        };
        let [Value::Struct(row)] = rows.as_slice() else {
            panic!("the visited area has no single entry waypoint");
        };
        assert_eq!(
            row.get(L::POSITION),
            Some(&Value::Vector3f([12.0, 5.0, 1.0]))
        );
    }

    /// A store the world holds is written into the current area's record (16017) with its percents and stock, and the
    /// restore's reader takes it back.
    #[test]
    fn a_store_is_saved_with_its_stock() {
        use crate::store::StoreDef;
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        area_named(&mut world, "tomb");
        let store = world.insert(Object::new(object_type::STORE, "store_test"));
        world.rules.containers.entry(store).or_default();
        world.rules.stores.insert(
            store,
            StoreDef {
                resref: "store_test".into(),
                tag: "store_test".into(),
                mark_up: 130,
                mark_down: 20,
                ..Default::default()
            },
        );
        world.create_item(store, "potion", "", 3).unwrap();
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let stores = crate::save_session::saved_stores(&root, "tomb");
        assert_eq!(
            stores,
            [crate::save_session::StoreSave {
                resref: "store_test".into(),
                mark_up: 130,
                mark_down: 20,
                gold: -1,
                max_buy: -1,
                items: vec![("potion".into(), 3)],
            }]
        );
    }

    /// The hero's voice goes to both sound-set labels, and a port save runs the party in drive mode.
    #[test]
    fn the_hero_voice_and_drive_mode_are_written() {
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.set_voice_set(hero, "ss_pc_fdwarf_sultry");
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let record = world.character_record(hero, true);
        assert_eq!(
            record.get(16951),
            Some(&Value::String("ss_pc_fdwarf_sultry".into()))
        );
        assert_eq!(
            record.get(16952),
            Some(&Value::String("ss_pc_fdwarf_sultry".into()))
        );
        let Some(Value::Struct(party)) = root.get(L::SAVEGAME_PARTYLIST) else {
            panic!("no party");
        };
        assert_eq!(party.get(RUN_IN_DRIVE_MODE), Some(&Value::Sint32(1)));
        let bytes = das::write(&root).expect("the save writes");
        let back = das::parse(&bytes).is_ok();
        assert!(back);
    }

    /// The party's learned recipes are written to 16227 and read back by the restore.
    #[test]
    fn the_learned_recipes_are_saved_and_restored() {
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.learn_recipe(40);
        world.learn_recipe(2);
        world.learn_recipe(40);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(party)) = root.get(L::SAVEGAME_PARTYLIST) else {
            panic!("no party");
        };
        let Some(Value::List(_, ids)) = party.get(PARTY_RECIPES) else {
            panic!("no recipe list");
        };
        assert_eq!(ids, &[Value::Uint32(40), Value::Uint32(2)]);
        let restore = crate::save_session::restore_from_tree(&root).unwrap();
        assert_eq!(restore.recipes, [40, 2]);
    }

    /// The unread codex entries are written to the plot manager's 16521 and read back; a quest's news is not in the list.
    #[test]
    fn the_unread_codex_entries_are_saved_and_restored() {
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.game.unread_plots.insert("cod_crt_rat".into());
        world.game.unread_plots.insert("plt_quest".into());
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = crate::save_session::restore_from_tree(&root).unwrap();
        assert_eq!(restore.unread_codex, ["cod_crt_rat"]);
    }

    /// The `.met`'s class, gender and race come from the hero (not the sample hero's constants).
    #[test]
    fn the_met_takes_the_heros_class_gender_and_race() {
        use crate::rules::tables::CURRENT_CLASS;
        use crate::world::test_world;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.set_base(hero, CURRENT_CLASS, 1.0);
        world.rules.creatures.entry(hero).or_default().race = 3;
        world.hero_look.gender = Some(1);
        assert_eq!(world.met_hero().background, 5, "no Background property");
        world
            .rules
            .set_base(hero, crate::rules::tables::BACKGROUND, 4.0);
        let identity = world.met_hero();
        assert_eq!(
            identity,
            MetHero {
                class: 1,
                gender: 1,
                race: 3,
                background: 4
            }
        );
        let met = met_record("a", 1, 1, "H", identity, "");
        assert_eq!(met.get(16803), Some(&Value::Sint32(1)));
        assert_eq!(met.get(16804), Some(&Value::Sint32(1)));
        assert_eq!(met.get(16805), Some(&Value::Sint32(3)));
        assert_eq!(met.get(16806), Some(&Value::Sint32(4)));
    }

    #[test]
    fn the_met_round_trips_through_the_met_parser() {
        let met = met_record("tomb", 90, 7, "Hero", MetHero::default(), "");
        let bytes = das::write_met(&met).unwrap();
        let back = das::parse_met(&bytes).unwrap();
        assert_eq!(back, met);
    }

    #[test]
    fn a_saved_time_played_is_read_back_from_the_met_next_to_the_das() {
        // A loaded save carries its time on: the next save adds the session to it (the Slot_2 original: 11161 s)
        let dir = std::env::temp_dir().join(format!("origins_engine_played_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let das = dir.join("savegame.das");
        let met = met_record(
            "Ostagar",
            11_161,
            5,
            "Hero",
            MetHero::default(),
            "The siege.",
        );
        let bytes = das::write_met(&met).unwrap();
        std::fs::write(dir.join("savegame.das.met"), bytes).unwrap();
        let played = played_seconds_of(&das);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(played, Some(11_161));
    }

    #[test]
    fn the_port_state_field_is_a_struct_with_the_version() {
        let mut port = Record::new();
        port.set(PORT_VERSION, Value::Uint32(PORT_LAYOUT));
        assert_eq!(port.get(PORT_VERSION), Some(&Value::Uint32(10)));
    }

    /// The hero's carried items, the party backpack (with its stacks) and the hero's worn items survive a save and a
    /// load, and a companion's carried items are in its record. Before, the writer kept the backpack and the worn
    /// items only, so the Magi camp save had 6 carried items and loaded 2 (gaps/playthrough-blockers.md, pass 114).
    #[test]
    fn the_carried_backpack_and_worn_items_survive_a_save_and_load() {
        use crate::save_session::{member, restore_from_tree};
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        world.create_item(hero, "mana_potion", "", 3);
        let kit = world
            .create_item(hero, "injury_kit", "", 10)
            .expect("the kit");
        world.put_in_backpack(kit);
        // The test has no blueprints, so the robe is worn by the inventory directly
        let robe = world.create_item(hero, "robe", "", 1).expect("the robe");
        world
            .rules
            .creatures
            .get_mut(&hero)
            .expect("the hero's record")
            .inventory
            .equip(robe, 4);
        world.create_item(companion, "staff", "", 1);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let parsed = das::parse(&bytes).expect("the save parses");
        let restore = restore_from_tree(&parsed).expect("the save restores");
        let party = restore.raw.party.as_ref().expect("party record");
        let Some(Value::List(_, backpack)) = party.get(L::SAVEGAME_BACKPACK) else {
            panic!("backpack list");
        };
        let Value::Struct(kit) = &backpack[0] else {
            panic!("backpack item record");
        };
        assert_eq!(
            kit.get(ITEM_VFX_PROPERTY).and_then(int_of),
            Some(i64::from(NO_ITEM_PROPERTY))
        );
        assert_eq!(restore.backpack, [("injury_kit".to_string(), 10, 1)]);
        assert_eq!(restore.hero.carried, [("mana_potion".to_string(), 3, 1)]);
        assert_eq!(restore.hero.equipped, [(4, "robe".to_string(), 1)]);
        let companion_record = world.character_record(companion, false);
        let companion_member = member(&companion_record, "companion").expect("the companion reads");
        assert_eq!(companion_member.carried, [("staff".to_string(), 1, 1)]);

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        // The blueprint's gear is worn before the load (no blueprints here, so the inventory wears it). The save's
        // inventory replaces it: the worn chest must not come back as a carried item.
        let kit = loaded
            .create_item(pc, "blueprint_chest", "", 1)
            .expect("the kit");
        loaded
            .rules
            .creatures
            .get_mut(&pc)
            .expect("the hero's record")
            .inventory
            .equip(kit, 4);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let resrefs = |world: &World, items: &[ObjectId]| -> Vec<String> {
            items
                .iter()
                .filter_map(|&item| world.object(item))
                .map(|o| o.resref.clone())
                .collect()
        };
        let carried: Vec<ObjectId> = loaded
            .inventory_of(pc)
            .map(|inventory| inventory.carried.clone())
            .unwrap_or_default();
        assert_eq!(resrefs(&loaded, &carried), ["mana_potion"]);
        assert_eq!(loaded.creation.items[&carried[0]].stack, 3);
        let backpack: Vec<ObjectId> = loaded.backpack().all().collect();
        assert_eq!(resrefs(&loaded, &backpack), ["injury_kit"]);
        assert_eq!(loaded.creation.items[&backpack[0]].stack, 10);
    }

    /// The droppable flag (16224) of a carried and a backpack item comes back as it was saved, 0 and 1, and a save of the
    /// loaded world keeps it. Before, a load made every item droppable (`ItemDroppable` 1 when unset), so a body bag
    /// took the undroppable items the save held.
    #[test]
    fn a_carried_and_a_backpack_items_droppable_flag_survives_a_save_and_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let key = world.create_item(hero, "den_key", "", 1).expect("the key");
        world.game.set_int(key, "ItemDroppable", 0);
        let kit = world
            .create_item(hero, "injury_kit", "", 1)
            .expect("the kit");
        world.game.set_int(kit, "ItemDroppable", 1);
        world.game.set_int(kit, "ItemDamaged", 1);
        world.put_in_backpack(kit);

        let save_and_read = |world: &World| {
            let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
            let bytes = das::write(&root).expect("the save writes");
            restore_from_tree(&das::parse(&bytes).expect("the save parses"))
                .expect("the save restores")
        };
        let restore = save_and_read(&world);
        assert_eq!(restore.hero.carried, [("den_key".to_string(), 1, 0)]);
        assert_eq!(restore.backpack, [("injury_kit".to_string(), 1, 1)]);

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let carried: Vec<ObjectId> = loaded
            .inventory_of(pc)
            .map(|inventory| inventory.carried.clone())
            .unwrap_or_default();
        let backpack: Vec<ObjectId> = loaded.backpack().all().collect();
        assert_eq!(loaded.game.int_or(carried[0], "ItemDroppable", 1), 0);
        assert_eq!(loaded.game.int_or(backpack[0], "ItemDroppable", 1), 1);

        assert_eq!(loaded.game.int(backpack[0], "ItemDamaged"), 1);
        loaded.game.set_int(backpack[0], "ItemDamaged", 0);
        let again = save_and_read(&loaded);
        assert_eq!(again.hero.carried, [("den_key".to_string(), 1, 0)]);
        assert_eq!(again.backpack, [("injury_kit".to_string(), 1, 1)]);
        let mut reloaded = test_world();
        let pc = reloaded.insert(Object::new(object_type::CREATURE, "hero"));
        reloaded.set_hero_for_tests(pc);
        reloaded.apply_restore(pc, &again).unwrap();
        let kit = reloaded.backpack().all().next().unwrap();
        assert_eq!(reloaded.game.int(kit, "ItemDamaged"), 0);
    }

    #[test]
    fn reusing_an_old_quiver_id_does_not_mark_an_unrelated_item_as_ammunition() {
        let mut world = crate::world::test_world();
        let first = world.insert(Object::new(object_type::ITEM, "quiver"));
        world.game.set_int(first, "DefaultAmmo", 1);
        world.remove(first).unwrap();
        // The arena reuses the same slot with successive generations.
        let replacement = (0..256)
            .find_map(|_| {
                let item = world.insert(Object::new(object_type::ITEM, "helmet"));
                if item == first {
                    return Some(item);
                }
                world.remove(item).unwrap();
                None
            })
            .expect("the original id is reused");
        assert!(!world.is_default_ammunition(replacement));
    }

    #[test]
    fn default_ammunition_is_live_but_absent_from_saved_inventories() {
        let mut world = crate::world::test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "woods");
        let npc = creature_in(&mut world, area, "archer", [0.0; 3]);
        for owner in [hero, npc] {
            let free = world.create_item(owner, "", "", 99).unwrap();
            let arrows = world.create_item(owner, "enchanted_arrows", "", 5).unwrap();
            world.game.set_int(free, "DefaultAmmo", 1);
            assert!(world.inventory_mut(owner).unwrap().equip(free, 2));
            assert!(world.stow_in_other_set(owner, arrows, 2));
            assert_eq!(world.equipped_of(owner), [(2, free)]);
        }
        let backpack = world.create_item(hero, "", "", 50).unwrap();
        world.game.set_int(backpack, "DefaultAmmo", 1);
        assert!(world.put_in_backpack(backpack));
        let root = world.snapshot(Clock { seconds: 0 }).unwrap();
        let restored = crate::save_session::restore_from_tree(
            &das::parse(&das::write(&root).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(restored.hero.equipped.is_empty());
        assert_eq!(
            restored.hero.other_set,
            [(2, "enchanted_arrows".into(), 5, 1)]
        );
        assert!(restored.backpack.is_empty());
        let archer = restored
            .creatures
            .iter()
            .find(|c| c.template == "archer")
            .unwrap();
        assert!(archer.equipped.is_empty());
        assert_eq!(archer.other_set, [(2, "enchanted_arrows".into(), 5, 1)]);
        assert_eq!(archer.gear_ids.len(), 1);
    }

    /// The droppable flag (16224) of a worn item and a stowed one, the hero's and a companion's worn item, comes back as it
    /// was saved, 0 and 1, and a save of the loaded world keeps it. Before, a load made the worn and the stowed items
    /// droppable again, so a body bag took the undroppable gear the save held.
    #[test]
    fn a_worn_and_a_stowed_items_droppable_flag_survives_a_save_and_load() {
        use crate::save_session::{member, restore_from_tree};
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        // The test has no blueprints, so the gear is worn and stowed by the inventory directly (as the test above does)
        let armour = world
            .create_item(hero, "armour", "", 1)
            .expect("the armour");
        world.game.set_int(armour, "ItemDroppable", 0);
        let bow = world.create_item(hero, "bow", "", 1).expect("the bow");
        world.game.set_int(bow, "ItemDroppable", 1);
        world.game.set_int(armour, "ItemAbility", 200010);
        world.game.set_int(bow, "ItemAbility", 200262);
        let robe = world
            .create_item(companion, "robe", "", 1)
            .expect("the robe");
        world.game.set_int(robe, "ItemDroppable", 0);
        let record = world
            .rules
            .creatures
            .get_mut(&hero)
            .expect("the hero's record");
        assert!(record.inventory.equip(armour, 4));
        assert!(world.stow_in_other_set(hero, bow, 0));
        let record = world
            .rules
            .creatures
            .get_mut(&companion)
            .expect("the companion's record");
        assert!(record.inventory.equip(robe, 4));

        let save_and_read = |world: &World| {
            let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
            let bytes = das::write(&root).expect("the save writes");
            restore_from_tree(&das::parse(&bytes).expect("the save parses"))
                .expect("the save restores")
        };
        let restore = save_and_read(&world);
        assert_eq!(restore.hero.equipped, [(4, "armour".to_string(), 0)]);
        assert_eq!(restore.hero.other_set, [(0, "bow".to_string(), 1, 1)]);
        let companion_record = world.character_record(companion, false);
        let companion_member = member(&companion_record, "companion").expect("the companion reads");
        assert_eq!(companion_member.equipped, [(4, "robe".to_string(), 0)]);

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let worn = loaded.equipped_of(pc);
        let stowed = loaded.other_set_of(pc);
        assert_eq!(loaded.game.int_or(worn[0].1, "ItemDroppable", 1), 0);
        assert_eq!(loaded.game.int_or(stowed[0].1, "ItemDroppable", 1), 1);
        assert_eq!(loaded.game.int(worn[0].1, "ItemAbility"), 200010);
        assert_eq!(loaded.game.int(stowed[0].1, "ItemAbility"), 200262);
        loaded.game.set_int(worn[0].1, "ItemAbility", 0);

        let again = save_and_read(&loaded);
        assert_eq!(again.hero.equipped, [(4, "armour".to_string(), 0)]);
        assert_eq!(again.hero.other_set, [(0, "bow".to_string(), 1, 1)]);
        let mut second = test_world();
        let pc = second.insert(Object::new(object_type::CREATURE, "hero"));
        second.set_hero_for_tests(pc);
        second.apply_restore(pc, &again).unwrap();
        assert_eq!(
            second.game.int(second.equipped_of(pc)[0].1, "ItemAbility"),
            0
        );
        assert_eq!(
            second.game.int(second.other_set_of(pc)[0].1, "ItemAbility"),
            200262
        );
    }

    /// A companion's worn items and its active weapon set are in its record and come back through the file. Before, the
    /// writer put the worn items on the hero only, so a save and load stripped every companion of its gear (Slot_12 to
    /// Slot_50 headless: all eight companions' `worn` lists empty, the hero's kept; gaps/playthrough-blockers.md, pass 156).
    #[test]
    fn a_companions_worn_items_and_weapon_set_survive_a_save_through_the_file() {
        use crate::save_session::member;
        use crate::world::test_world;

        let mut world = test_world();
        let companion = world.insert(Object::new(object_type::CREATURE, "gen00fl_wynne"));
        let staff = world
            .create_item(companion, "staff", "", 1)
            .expect("the staff");
        let robe = world
            .create_item(companion, "robe", "", 1)
            .expect("the robe");
        // A bow of the other set (set 0, in slot 0 beside the staff of set 1)
        let bow = world.create_item(companion, "bow", "", 1).expect("the bow");
        let record = world
            .rules
            .creatures
            .get_mut(&companion)
            .expect("the companion's record");
        record.weapon_set = Some(1);
        assert!(record.inventory.equip(staff, 0));
        assert!(record.inventory.equip(robe, 4));
        assert!(world.stow_in_other_set(companion, bow, 0));

        let saved = world.character_record(companion, false);
        let mut root = Record::new();
        root.set(
            90_001,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(saved)]),
        );
        let parsed = through_the_file(&root);
        let Some(Value::List(_, items)) = parsed.get(90_001) else {
            panic!("the companion list reads back");
        };
        let Some(Value::Struct(record)) = items.first() else {
            panic!("the companion reads back");
        };
        let back = member(record, "companion").expect("the companion reads");
        assert_eq!(back.weapon_set, 1);
        assert_eq!(
            back.equipped,
            [(0, "staff".to_string(), 1), (4, "robe".to_string(), 1)]
        );
        // The bow is the other set's (set 0), in its slot, and not a carried item
        assert_eq!(back.other_set, [(0, "bow".to_string(), 1, 1)]);
        assert!(back.carried.is_empty());
    }

    /// A property modifier (ten seconds into thirty) and a shape change (modal ability 100081, appearance row 37) come
    /// back with the load: the modifier with the 20 seconds it had left, the form with its appearance and its modal
    /// state, and the creator is the restored hero. Each is one effect after the load: no APPLY runs twice.
    #[test]
    fn an_effect_and_a_shape_change_survive_a_save_and_load() {
        use crate::rules::effects::{DurationType, EffectSpec, MODIFY_PROPERTY, SHAPECHANGE};
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut modify = EffectSpec::new(MODIFY_PROPERTY, DurationType::Temporary, 30.0, hero);
        modify.integers.insert(0, 3);
        modify.floats.insert(0, 5.0);
        world.apply_effect(hero, modify);
        let mut form = EffectSpec::new(SHAPECHANGE, DurationType::Permanent, 0.0, hero);
        form.ability_id = 100081;
        world.apply_effect(hero, form);
        world.creation.appearance.insert(hero, 37);
        world.ai.set_modal(hero, 100081, true);
        world
            .rules
            .creatures
            .get_mut(&hero)
            .expect("the hero's record")
            .effects
            .tick(10.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let restore = restore_from_tree(&das::parse(&bytes).expect("the save parses"))
            .expect("the save restores");
        assert_eq!(restore.hero.effects.len(), 2);
        assert_eq!(restore.hero.appearance, Some(37));

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let active = loaded.rules.creatures[&pc].effects.active();
        assert_eq!(active.len(), 2);
        let modifier = active
            .iter()
            .find(|e| e.spec.kind == MODIFY_PROPERTY)
            .expect("the modifier");
        assert_eq!(modifier.spec.property_modifier(), Some((3, 5.0)));
        assert!(
            (modifier.remaining - 20.0).abs() < 0.01,
            "the time left: {}",
            modifier.remaining
        );
        let shape = active
            .iter()
            .find(|e| e.spec.kind == SHAPECHANGE)
            .expect("the shape change");
        assert_eq!(shape.spec.ability_id, 100081);
        assert_eq!(shape.spec.creator, pc, "the creator is the restored hero");
        assert!(shape.remaining.is_infinite());
        assert_eq!(loaded.appearance_override(pc), Some(37));
        assert!(loaded.is_modal_ability(pc, 100081));
    }

    #[test]
    fn a_visited_area_is_restored_as_it_was_left() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let creature_in = |world: &mut World, area: ObjectId, resref: &str, at: [f32; 3]| {
            let mut object = Object::new(object_type::CREATURE, resref);
            object.resref = resref.into();
            object.position = at;
            object.area = Some(area);
            object.active = true;
            world.insert(object)
        };

        // The first visit: a chest the player opened, a guard that moved, and a skeleton that is killed
        // (destroyed before the area is left, so it is not in the cache)
        let tomb = area_named(&mut world, "tomb");
        let chest = placeable(&mut world, tomb, "chest_wood", [1.0, 2.0, 0.0]);
        world
            .object_mut(chest)
            .expect("chest")
            .overrides
            .placeable_state = Some(2);
        let guard = creature_in(&mut world, tomb, "guard", [7.0, 7.0, 0.0]);
        world.object_mut(guard).expect("guard").position = [9.0, 9.0, 0.0];
        let skeleton = creature_in(&mut world, tomb, "skeleton", [3.0, 3.0, 0.0]);
        world.destroy(skeleton);
        world.leave_area();

        // The second visit: the objects as the area's ARE places them
        let tomb = area_named(&mut world, "tomb");
        let fresh_chest = placeable(&mut world, tomb, "chest_wood", [1.0, 2.0, 0.0]);
        let fresh_guard = creature_in(&mut world, tomb, "guard", [7.0, 7.0, 0.0]);
        let fresh_skeleton = creature_in(&mut world, tomb, "skeleton", [3.0, 3.0, 0.0]);
        let warnings = world.restore_visited_area();

        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            world
                .object(fresh_chest)
                .expect("chest")
                .overrides
                .placeable_state,
            Some(2),
            "the opened chest keeps its state"
        );
        assert_eq!(
            world.object(fresh_guard).expect("guard").position,
            [9.0, 9.0, 0.0],
            "the guard keeps the place it was left at"
        );
        assert!(
            world.object(fresh_skeleton).is_none(),
            "the skeleton that was killed is gone again"
        );
    }

    /// A companion's granted abilities and tactic list survive its save record (written by `character_record`,
    /// read back by the save's member reader). Before, the writer dropped both, so a loaded companion had no
    /// tactics and no abilities.
    #[test]
    fn a_companion_keeps_its_abilities_and_tactics_in_the_save() {
        use crate::ai::Tactic;
        use crate::world::test_world;

        let mut world = test_world();
        let mut object = Object::new(object_type::CREATURE, "gen00fl_alistair");
        object.resref = "gen00fl_alistair".into();
        let id = world.insert(object);
        world.grant_ability(id, 808);
        world.grant_ability(id, 617);
        let tactics = vec![
            Tactic {
                enabled: true,
                target_type: 1,
                condition: 74,
                command: 5,
                command_param: 808,
                command_item: 0,
                ..Default::default()
            },
            Tactic {
                enabled: false,
                target_type: 3,
                condition: 8,
                command: 4,
                command_param: 617,
                command_item: 0,
                ..Default::default()
            },
        ];
        world.ai.set_tactics(id, tactics.clone());

        let record = world.character_record(id, false);
        let member = crate::save_session::member(&record, "test").expect("the member reads back");
        assert_eq!(member.abilities, vec![808, 617]);
        assert_eq!(member.tactics, tactics);
        // Through the file bytes too: the saved Slot_3 read back a shifted tactic (the fields after the enabled
        // flag), which the in-memory record did not show.
        // The companions sit in a list of structs in the save's root, so the record is also written that way.
        let mut root = Record::new();
        root.set(
            90_001,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(record)]),
        );
        let bytes = das::write(&root).expect("the record writes");
        let parsed = das::parse(&bytes).expect("the bytes parse");
        let Some(Value::List(_, items)) = parsed.get(90_001) else {
            panic!("the companion list reads back");
        };
        let Some(Value::Struct(record)) = items.first() else {
            panic!("the companion reads back");
        };
        let member = crate::save_session::member(record, "test").expect("the member reads back");
        assert_eq!(member.tactics, tactics, "the file keeps every tactic field");
    }

    /// The hero's granted abilities survive the save through the file bytes (the hero's record is the player's
    /// character, written by the same `character_record` as a companion's). Without this a hero could lose its
    /// talents on a save and load while the companions kept theirs; the port's chain saves lacking them came from
    /// an older writer, not from this path (gaps/playthrough-blockers.md, pass 192).
    #[test]
    fn the_heros_abilities_survive_a_save_through_the_file() {
        use crate::world::test_world;
        let mut world = test_world();
        let mut object = Object::new(object_type::CREATURE, "hero");
        object.resref = "default_player".into();
        let id = world.insert(object);
        for ability in [3080, 603, 100001] {
            world.grant_ability(id, ability);
        }
        let record = world.character_record(id, true);
        let mut root = Record::new();
        root.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(record));
        let bytes = das::write(&root).expect("the record writes");
        let parsed = das::parse(&bytes).expect("the bytes parse");
        let Some(Value::Struct(hero)) = parsed.get(L::SAVEGAME_PLAYERCHAR_CHAR) else {
            panic!("the hero record reads back");
        };
        let member = crate::save_session::member(hero, "hero").expect("the hero reads back");
        assert_eq!(member.abilities, vec![3080, 603, 100001]);
    }

    /// A companion's abilities go to the list their AbilityType names (`character_record`): spells (2) to 16305, skills
    /// (3) to 16307, talents (1) to 16306. Before, all three went to 16306, so a mage's spells were lost in the real game.
    #[test]
    fn a_companions_abilities_are_written_to_the_list_of_their_type() {
        use crate::world::test_world;
        use aurora::gda::Table;

        let mut world = test_world();
        let text = b"2DA V2.0\n\n   ID AbilityType\n0 4023 2\n1 10104 2\n2 617 1\n3 100061 3\n";
        world
            .script
            .twodas
            .preset("abi_base", Table::parse(text).expect("the table parses"));
        let mut object = Object::new(object_type::CREATURE, "gen00fl_morrigan");
        object.resref = "gen00fl_morrigan".into();
        let id = world.insert(object);
        for ability in [4023, 10104, 617, 100061] {
            world.grant_ability(id, ability);
        }
        let record = world.character_record(id, false);
        let Some(Value::Struct(sheet)) = record.get(L::SAVEGAME_CREATURE_STATS) else {
            panic!("the stat sheet is written");
        };
        let ids = |label: u32| -> Vec<u32> {
            match sheet.get(label) {
                Some(Value::List(_, items)) => items
                    .iter()
                    .filter_map(|v| match v {
                        Value::Uint32(x) => Some(*x),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        assert_eq!(ids(L::SAVEGAME_SPELLS), vec![4023, 10104], "the spells");
        assert_eq!(ids(L::SAVEGAME_ABILITIES), vec![617], "the talents");
        assert_eq!(ids(L::SAVEGAME_SKILLS), vec![100061], "the skills");
    }

    /// A thug of the area `area` made as the area file places it: its `index` in the file's creature list, and `tag`
    /// to tell the instances apart in the tests.
    fn thug_in(
        world: &mut World,
        area: ObjectId,
        tag: &str,
        index: usize,
        at: [f32; 3],
    ) -> ObjectId {
        let mut object = Object::new(object_type::CREATURE, tag);
        object.resref = "bdc120cr_thug".into();
        object.position = at;
        object.area = Some(area);
        object.active = true;
        object.are_index = Some(index);
        world.insert(object)
    }

    /// The tags of the creatures of the world that are not down.
    fn living_tags(world: &World) -> Vec<String> {
        world
            .area_instances()
            .into_iter()
            .filter(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.object_type & object_type::CREATURE != 0)
            })
            .filter(|&id| !world.is_down(id))
            .filter_map(|id| world.object(id).map(|o| o.tag.clone()))
            .collect()
    }

    /// A creature killed before the save is dead after the load. The save has no record of it (a killed creature that left
    /// a body bag is not in the area's list), and the two thugs still alive have walked away from where the area file puts
    /// them. The load matches the area's instances to the records by template and distance, and the killed one
    /// is the nearest instance to the place a living thug now stands, so it must not be the one that is kept.
    #[test]
    fn a_creature_killed_before_the_save_is_not_alive_after_the_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "bdc120ar_berahts_hideout");
        // The first wave as the area file places it: the one killed at 150, and two that fight on at 155 and 160
        let killed = thug_in(&mut world, area, "killed", 0, [150.0, -150.0, 0.0]);
        let living = thug_in(&mut world, area, "living", 1, [155.0, -150.0, 0.0]);
        let other = thug_in(&mut world, area, "other", 2, [160.0, -150.0, 0.0]);
        world.script.state.mark_dead(killed, true);
        world.creation.body_bags.insert(killed, hero);
        world.object_mut(living).expect("living").position = [101.0, -100.0, 0.0];
        world.object_mut(other).expect("other").position = [100.0, -99.0, 0.0];
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        assert_eq!(restore.creatures.len(), 2, "the killed one has no record");

        // The load: the area as the ARE places it, then the restore
        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, "bdc120ar_berahts_hideout");
        thug_in(&mut loaded, area, "killed", 0, [150.0, -150.0, 0.0]);
        thug_in(&mut loaded, area, "living", 1, [155.0, -150.0, 0.0]);
        thug_in(&mut loaded, area, "other", 2, [160.0, -150.0, 0.0]);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");

        let alive = living_tags(&loaded);
        assert!(
            !alive.iter().any(|t| t == "killed"),
            "the killed thug is alive again: {alive:?}"
        );
        assert_eq!(alive.len(), 2, "the two living thugs stay: {alive:?}");
    }

    /// The same on a return to a visited area: the cache `leave_area` kept holds the thugs as they were left, the
    /// killed one not among them, and the area's instances come back as the ARE places them.
    #[test]
    fn a_creature_killed_in_a_visited_area_stays_dead_on_a_return() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "bdc120ar_berahts_hideout");
        let killed = thug_in(&mut world, area, "killed", 0, [150.0, -150.0, 0.0]);
        let living = thug_in(&mut world, area, "living", 1, [155.0, -150.0, 0.0]);
        world.script.state.mark_dead(killed, true);
        world.object_mut(living).expect("living").position = [101.0, -100.0, 0.0];
        world.leave_area();

        let area = area_named(&mut world, "bdc120ar_berahts_hideout");
        thug_in(&mut world, area, "killed", 0, [150.0, -150.0, 0.0]);
        thug_in(&mut world, area, "living", 1, [155.0, -150.0, 0.0]);
        assert!(world.restore_visited_area().is_empty());

        let alive = living_tags(&world);
        assert_eq!(
            alive,
            ["living".to_string()],
            "only the living thug is kept: {alive:?}"
        );
    }

    /// An area creature's stat bases and modifier survive a save and a load: the bases are the ones the save held, and the
    /// modifier a load set (`restore_modifier`) is written back and comes back as the save's total, not added twice.
    #[test]
    fn an_area_creatures_bases_and_modifier_survive_a_save_and_load() {
        use crate::rules::tables::HEALTH;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "orz540ar_anvil_of_the_void");
        let branka = thug_in(&mut world, area, "branka", 0, [150.0, -150.0, 0.0]);
        world.rules.set_base(branka, HEALTH, 1248.5);
        world.rules.set_base(branka, 6, 64.0);
        world.rules.restore_modifier(branka, HEALTH, 120.0);
        // Hurt, so that the record holds a stat sheet (the original's untouched creatures hold none)
        world.rules.set_current(branka, HEALTH, 1000.0);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        assert_eq!(restore.creatures.len(), 1, "Branka has a record");

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, "orz540ar_anvil_of_the_void");
        let branka = thug_in(&mut loaded, area, "branka", 0, [150.0, -150.0, 0.0]);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert_eq!(loaded.rules.base(branka, HEALTH), 1248.5);
        assert_eq!(loaded.rules.base(branka, 6), 64.0);
        assert_eq!(loaded.rules.modifier(branka, HEALTH), 120.0);

        // The next save writes the same modifier and bases again
        let root = loaded.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let again = restore_from_tree(&root).expect("the snapshot restores");
        assert_eq!(again.creatures[0].stats, restore.creatures[0].stats);
        assert_eq!(again.creatures[0].modifiers, restore.creatures[0].modifiers);
    }

    /// A save taken during a stun holds the hero's Dexterity base (16300) at 20 and its modifier (16301) at -1000, and a
    /// load gives the same base and modifier back, so the total is -980 while the stun lasts and 20 once it is undone.
    #[test]
    fn a_save_during_a_dexterity_modifier_keeps_the_base_and_the_modifier_apart() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;
        const DEX: i32 = 2;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.set_base(hero, DEX, 20.0);
        world.rules.add_modifier(hero, DEX, -1000.0);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        let saved = |list: &[(i32, f32)]| list.iter().find(|(s, _)| *s == DEX).map(|&(_, v)| v);
        assert_eq!(saved(&restore.hero.stats), Some(20.0), "the base 16300");
        assert_eq!(
            saved(&restore.hero.modifiers),
            Some(-1000.0),
            "the modifier 16301"
        );

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let warnings = loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert!(
            !warnings.iter().any(|w| w.contains("corrupt")),
            "a base of 20 is not corrupt: {warnings:?}"
        );
        assert_eq!(loaded.rules.base(pc, DEX), 20.0);
        assert_eq!(loaded.rules.modifier(pc, DEX), -1000.0);
        assert_eq!(
            loaded.rules.base(pc, DEX) + loaded.rules.modifier(pc, DEX),
            -980.0
        );
    }

    /// A save whose attribute base is below 0 comes from an older port build. The load keeps the value as saved (it is
    /// not patched) and reports it as a warning, which the frontend prints.
    #[test]
    fn a_negative_attribute_base_in_a_save_is_kept_and_reported() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;
        const DEX: i32 = 2;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.set_base(hero, DEX, -980.0);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let warnings = loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert_eq!(loaded.rules.base(pc, DEX), -980.0, "not patched");
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("attribute 2") && w.contains("corrupt")),
            "a warning names the attribute: {warnings:?}"
        );
    }

    /// Blueprints held in memory, as an archive layer of the resource manager.
    struct Blueprints(Vec<(String, u16, Vec<u8>)>);

    impl aurora::resman::ArchiveSource for Blueprints {
        fn entries(&self) -> Vec<aurora::resman::ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(index, (name, ty, _))| aurora::resman::ArchiveEntry {
                    name: Some(name.clone()),
                    type_id: *ty,
                    hash: None,
                    index,
                })
                .collect()
        }

        fn read(&self, index: usize) -> aurora::Result<Vec<u8>> {
            Ok(self.0[index].2.clone())
        }
    }

    /// A world whose resources are one creature blueprint, `resref`, with the group `group`.
    fn world_with_group_blueprint(resref: &str, group: u8) -> World {
        let mut w = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"UTC "),
            u32::from_be_bytes(*b"V3.2"),
        );
        w.top().add_exostring("Tag", resref);
        w.top().add_byte("GroupId", group);
        let utc = aurora::filetype::from_extension("utc").expect("the utc type");
        let mut rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        rm.add_archive(
            std::sync::Arc::new(Blueprints(vec![(resref.to_string(), utc, w.to_bytes())])),
            1,
        );
        World::new(std::sync::Arc::new(rm))
    }

    /// The save's area list (17100) is the install's `.lst` that names the current area, else the area itself, as the 21
    /// real saves hold it (Slot_9: `pre05al_flemeth` for `pre210ar_flemeths_hut_ext`; the rest the area); a new game wrote
    /// "" before (pass 716).
    #[test]
    fn the_area_list_is_the_list_naming_the_area_or_the_area() {
        use crate::world::test_world;

        let mut w = aurora::gff3::Gff3Writer::new(
            u32::from_be_bytes(*b"LST "),
            u32::from_be_bytes(*b"V3.2"),
        );
        let list = w.top().add_list("Area_List");
        list.add_struct(0)
            .add_exostring("Area_Name", "pre210ar_flemeths_hut_ext");
        let lst = aurora::filetype::from_extension("lst").expect("the lst type");
        let mut rm = aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64);
        rm.add_archive(
            std::sync::Arc::new(Blueprints(vec![
                ("pre05al_flemeth".to_string(), lst, w.to_bytes()),
                ("campaign_extension".to_string(), lst, w.to_bytes()),
            ])),
            1,
        );
        let list_of = |world: &mut World, area: &str| {
            let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
            world.set_hero_for_tests(hero);
            area_named(world, area);
            let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
            let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
                panic!("no campaign");
            };
            campaign.get(17100).cloned()
        };
        let mut world = World::new(std::sync::Arc::new(rm));
        assert_eq!(
            list_of(&mut world, "pre210ar_flemeths_hut_ext"),
            Some(Value::String("pre05al_flemeth".into()))
        );
        world.set_resource_names(&[("campaign_extension".into(), lst)]);
        assert_eq!(
            world.area_list_of("PRE210AR_FLEMETHS_HUT_EXT"),
            "campaign_extension"
        );
        world.set_resource_names(&[]);
        assert_eq!(
            world.area_list_of("pre210ar_flemeths_hut_ext"),
            "pre210ar_flemeths_hut_ext"
        );
        let mut world = test_world();
        assert_eq!(
            list_of(&mut world, "cir100ar_docks"),
            Some(Value::String("cir100ar_docks".into()))
        );
    }

    /// A creature of blueprint `resref` in `area`, with no group cached (the scripts never asked for it).
    fn creature_of_blueprint(
        world: &mut World,
        area: ObjectId,
        resref: &str,
        at: [f32; 3],
    ) -> ObjectId {
        let mut object = Object::new(object_type::CREATURE, resref);
        object.resref = resref.into();
        object.position = at;
        object.area = Some(area);
        object.active = true;
        world.insert(object)
    }

    /// A creature the scripts never asked the group of keeps no cached group, and its save holds its blueprint's (the
    /// engine keeps a group for every creature). A list of records is written with one template, so an absent label
    /// reads back as 0 (gff4_write): a creature saved as "no group" beside one with a group came back as group 0, and a
    /// later GetGroupId would answer 0 for good.
    #[test]
    fn an_uncached_creature_is_saved_with_its_blueprint_group() {
        use crate::save_session::restore_from_tree;

        let mut world = world_with_group_blueprint("cir310cr_templar_dreamer", 3);
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "cir310ar_fade_burning_tower");
        let cached = thug_in(&mut world, area, "cached", 0, [0.0, 0.0, 0.0]);
        world.script.state.cache_group(cached, 1);
        creature_of_blueprint(
            &mut world,
            area,
            "cir310cr_templar_dreamer",
            [5.0, 0.0, 0.0],
        );

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        let dreamer = restore
            .creatures
            .iter()
            .find(|c| c.template == "cir310cr_templar_dreamer")
            .expect("the dreamer has a record");
        assert_eq!(dreamer.group, Some(3), "the blueprint's group, not 0");
        let cached = restore
            .creatures
            .iter()
            .find(|c| c.template == "bdc120cr_thug")
            .expect("the cached creature has a record");
        assert_eq!(cached.group, Some(1), "a cached group is saved as it is");
    }

    /// The save as the file holds it: the snapshot written to `.das` bytes and read back. A list of records is one
    /// template in the file, so a label one record lacks reads back as the default in another. The tree alone does not
    /// show that, so the round trip tests below go through the file.
    fn through_the_file(root: &Record) -> Record {
        let bytes = das::write(root).expect("the save writes");
        das::parse(&bytes).expect("the save reads")
    }

    /// A creature the game never damaged keeps no stored health, beside a wounded one of the same area. A list of records
    /// is written with one template, so a label one record holds reads back as 0 in another that lacks it: the undamaged
    /// creature's health entry took the wounded one's current, 0 was read as dead, and a load killed it.
    #[test]
    fn an_undamaged_creature_is_not_dead_beside_a_wounded_one() {
        use crate::rules::tables::HEALTH;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "orz540ar_anvil_of_the_void");
        let wounded = thug_in(&mut world, area, "wounded", 0, [0.0, 0.0, 0.0]);
        world.rules.set_base(wounded, HEALTH, 100.0);
        world.rules.set_current(wounded, HEALTH, 40.0);
        let fresh = thug_in(&mut world, area, "fresh", 1, [5.0, 0.0, 0.0]);
        world.rules.set_base(fresh, HEALTH, 100.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        let record = |at: [f32; 3]| {
            restore
                .creatures
                .iter()
                .find(|c| c.position == at)
                .expect("a record at the place")
        };
        assert_eq!(
            record([0.0; 3]).current_health,
            Some(40.0),
            "the wounded one keeps its health"
        );
        assert_eq!(
            record([5.0, 0.0, 0.0]).current_health,
            None,
            "the undamaged one has no stored health"
        );

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, "orz540ar_anvil_of_the_void");
        thug_in(&mut loaded, area, "wounded", 0, [0.0, 0.0, 0.0]);
        let fresh_id = thug_in(&mut loaded, area, "fresh", 1, [5.0, 0.0, 0.0]);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert!(
            !loaded.is_dead(fresh_id),
            "the undamaged creature is alive after the load"
        );
    }

    /// A creature killed in the session with nothing to loot (no body bag) is written as a corpse record with the kept
    /// death effect, as the engine writes Ostagar's ten dead ridge soldiers in Slot_3; one that left a bag is the bag.
    /// The corpse loads dead.
    #[test]
    fn a_body_with_no_bag_is_kept_as_a_corpse_record() {
        use crate::rules::tables::HEALTH;
        use crate::save_effects::killed_before_the_save;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "pre100ar_kings_camp_night");
        let soldier = thug_in(&mut world, area, "soldier", 0, [1.0, 0.0, 0.0]);
        let looted = thug_in(&mut world, area, "looted", 1, [2.0, 0.0, 0.0]);
        for id in [soldier, looted] {
            world.rules.set_base(id, HEALTH, 100.0);
            assert!(world.kill_creature(id, hero));
        }
        world.creation.body_bags.insert(looted, hero);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        let at = |x: f32| {
            restore
                .creatures
                .iter()
                .find(|c| c.position == [x, 0.0, 0.0])
        };
        let corpse = at(1.0).expect("the body with no bag is a record");
        assert!(
            killed_before_the_save(&corpse.effects),
            "with the kept death effect"
        );
        let file = through_the_file(&root);
        let entry = crate::save_session::current_area_entry(&file, "pre100ar_kings_camp_night")
            .expect("the area's record");
        let Some(Value::List(_, records)) = entry.get(crate::save_session::AREA_CREATURES) else {
            panic!("the area's creatures");
        };
        let pose = records.iter().find_map(|r| match r {
            Value::Struct(r) if r.get(L::POSITION) == Some(&Value::Vector3f([1.0, 0.0, 0.0])) => {
                r.get(16256).cloned()
            }
            _ => None,
        });
        assert_eq!(pose, Some(Value::Uint32(3)), "and the dead pose");
        assert!(
            at(2.0).is_none(),
            "the body that left a bag is not a record"
        );

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, "pre100ar_kings_camp_night");
        let again = thug_in(&mut loaded, area, "soldier", 0, [1.0, 0.0, 0.0]);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert!(loaded.is_dead(again), "the corpse loads dead");
    }

    /// A creature with a stored health and no health base (its base is derived from its class) keeps the health and gets
    /// no base back: the base it does not have is not written, and a list-mate's base is not read as its own.
    #[test]
    fn a_stored_health_with_no_base_is_kept_without_a_base() {
        use crate::rules::tables::HEALTH;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, "orz540ar_anvil_of_the_void");
        let stored = thug_in(&mut world, area, "stored", 0, [0.0, 0.0, 0.0]);
        world.rules.restore_current(stored, HEALTH, 40.0);
        let based = thug_in(&mut world, area, "based", 1, [5.0, 0.0, 0.0]);
        world.rules.set_base(based, HEALTH, 100.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        let record = restore
            .creatures
            .iter()
            .find(|c| c.position == [0.0; 3])
            .expect("a record at the place");
        assert_eq!(
            record.current_health,
            Some(40.0),
            "the stored health is kept"
        );
        assert!(
            record.stats.iter().all(|&(stat, _)| stat != HEALTH),
            "no health base is saved for it: {:?}",
            record.stats
        );
    }

    /// A shape change's appearance row is kept for the creature that has one, and a creature that never had one has none
    /// after a load (in an area and in the pool), though a list-mate has a row. The row is written only for the one, so a
    /// list-mate read it as row 0, which the load then applied as the creature's appearance.
    #[test]
    fn an_appearance_row_is_not_given_to_a_creature_beside_one_that_has_one() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.creation.appearance.insert(hero, 37);
        let area = area_named(&mut world, "orz540ar_anvil_of_the_void");
        let changed = thug_in(&mut world, area, "changed", 0, [0.0, 0.0, 0.0]);
        world.creation.appearance.insert(changed, 12);
        thug_in(&mut world, area, "plain", 1, [5.0, 0.0, 0.0]);
        let mut leske = Object::new(object_type::CREATURE, "bdc200cr_leske");
        leske.resref = "bdc200cr_leske".into();
        let leske = world.insert(leske);
        world.remember_in_pool(leske);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        assert_eq!(restore.hero.appearance, Some(37), "the hero's row is kept");
        assert_eq!(restore.pooled.len(), 1, "the pool member is saved");
        assert_eq!(
            restore.pooled[0].appearance, None,
            "a pool member with no row has none"
        );
        let plain = restore
            .creatures
            .iter()
            .find(|c| c.position == [5.0, 0.0, 0.0])
            .expect("the plain creature has a record");
        assert_eq!(
            plain.appearance, None,
            "an area creature with no row has none"
        );
        let changed = restore
            .creatures
            .iter()
            .find(|c| c.position == [0.0; 3])
            .expect("the changed creature has a record");
        assert_eq!(
            changed.appearance,
            Some(12),
            "the changed creature keeps its row"
        );
    }

    /// A character's health with no set base (derived from its class) is written with the derived base, not with 0 and
    /// the no-base flag: the original read that 0 as the base and cut the current to 0 + modifier + Constitution bonus
    /// (a hero of an origin, 150 to 50 in pass 712's round 2).
    #[test]
    fn a_characters_derived_health_base_is_written() {
        use crate::rules::tables::testing::table;
        use crate::rules::tables::{Tables, CURRENT_CLASS, HEALTH, LEVEL};
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        world.rules.tables = Tables::from_source(|name| {
            match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n 7 Health DEPLETABLE 1 9999\n",
            )),
            "cla_data" => Some(table(
                "2DA V2.0\n\n  ID Label BaseHealth BUsesMana BaseManaStamina DepletableProgression \
                 BaseAttack BaseDefense DefensePerLevel HealthPerLevel DamagePerLevel StrAdjust \
                 DexAdjust WillAdjust MagAdjust IntAdjust ConAdjust\n\
                 1 Warrior 100 0 100 5 60 45 1 6 0.4 4 3 0 0 0 3\n",
            )),
            _ => None,
        }
        });
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.set_base(hero, CURRENT_CLASS, 1.0);
        world.rules.set_base(hero, LEVEL, 3.0);
        world.rules.restore_current(hero, HEALTH, 40.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        assert!(
            restore
                .hero
                .stats
                .iter()
                .any(|&(stat, value)| stat == HEALTH && value == 112.0),
            "the derived base (100 + 2 * 6) is written: {:?}",
            restore.hero.stats
        );
    }

    /// A character's health with no health base (derived from its class) is kept: the stat list holds the health the
    /// character had, and a load puts it back, as it does for a character with a base.
    #[test]
    fn a_characters_health_with_no_base_is_kept_on_a_load() {
        use crate::rules::tables::HEALTH;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.restore_current(hero, HEALTH, 40.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&through_the_file(&root)).expect("the save restores");
        assert!(
            restore
                .hero
                .current
                .iter()
                .any(|&(stat, value)| stat == HEALTH && value == 40.0),
            "the hero's health is kept: {:?}",
            restore.hero.current
        );
    }

    /// A placeable of the area `area` in the world, at `at`, as the area's ARE would place it.
    fn placeable(world: &mut World, area: ObjectId, resref: &str, at: [f32; 3]) -> ObjectId {
        let mut object = Object::new(object_type::PLACEABLE, resref);
        object.resref = resref.into();
        object.position = at;
        object.area = Some(area);
        object.usable = true;
        object.active = true;
        world.insert(object)
    }

    /// An area object with its resref, made the current area of the world.
    fn area_named(world: &mut World, resref: &str) -> ObjectId {
        let mut object = Object::new(object_type::AREA, resref);
        object.resref = resref.into();
        let id = world.insert(object);
        world.current_area = Some(id);
        id
    }

    #[test]
    fn a_companion_left_in_camp_is_saved_and_restored_in_camp() {
        use crate::party::FOLLOWER_IN_CAMP;
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        // The companion the Commoner's hideout leaves behind: no area, not in the party, in camp
        let mut leske = Object::new(object_type::CREATURE, "bdc200cr_leske");
        leske.resref = "bdc200cr_leske".into();
        let leske = world.insert(leske);
        world.game.set_int(leske, "FollowerState", FOLLOWER_IN_CAMP);
        world.remember_in_pool(leske);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("a restore");
        assert!(
            restore.companions.is_empty(),
            "a camp companion is not active"
        );
        let camp: Vec<&str> = restore
            .in_camp
            .iter()
            .map(|m| m.template.as_str())
            .collect();
        assert_eq!(camp, ["bdc200cr_leske"]);
    }

    #[test]
    fn a_pool_member_who_left_the_party_is_saved_and_restored_in_the_pool() {
        // Jowan after the phylactery: recruited (in the pool), not in the party, not in camp. The save writes him with
        // status 3 (neither), and the restore gives him back to the pool, not to the party.
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        // The party left him: no follower state (the party list and the active followers do not name him)
        let mut jowan = Object::new(object_type::CREATURE, "bhm100cr_jowan");
        jowan.resref = "bhm100cr_jowan".into();
        let jowan = world.insert(jowan);
        world.remember_in_pool(jowan);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("a restore");
        assert!(restore.companions.is_empty() && restore.in_camp.is_empty());
        let pooled: Vec<&str> = restore.pooled.iter().map(|m| m.template.as_str()).collect();
        assert_eq!(pooled, ["bhm100cr_jowan"]);
    }

    #[test]
    fn a_companions_approval_survives_a_save_and_load() {
        // The approval list (16275) is written with each companion, and a load reads it back by object id, for a companion
        // in the party, in camp and in the pool alike.
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut alistair = Object::new(object_type::CREATURE, "gen00fl_alistair");
        alistair.resref = "gen00fl_alistair".into();
        let alistair = world.insert(alistair);
        world.join_party(alistair);
        world.set_follower_approval(alistair, 45);
        let mut leske = Object::new(object_type::CREATURE, "bdc200cr_leske");
        leske.resref = "bdc200cr_leske".into();
        let leske = world.insert(leske);
        world
            .game
            .set_int(leske, "FollowerState", crate::party::FOLLOWER_IN_CAMP);
        world.set_follower_approval(leske, -30);
        // The description the script stored (371487, Neutral) is older than the approval band (Warm at 45): a save holds it
        world.set_approval_description(alistair, 371_487);
        world.remember_in_pool(leske);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("a restore");
        let description = |m: &crate::save_session::Member| m.approval_description;
        assert_eq!(
            restore
                .companions
                .iter()
                .map(description)
                .collect::<Vec<_>>(),
            [Some(371_487)]
        );
        let approval = |m: &crate::save_session::Member| m.approval;
        assert_eq!(
            restore.companions.iter().map(approval).collect::<Vec<_>>(),
            [Some(45)]
        );
        assert_eq!(
            restore.in_camp.iter().map(approval).collect::<Vec<_>>(),
            [Some(-30)]
        );
    }

    /// The party's new items survive a save and a load (`SAVEGAME_PARTY_NEW_ITEM_LIST`): a backpack item that was new is
    /// new again after the load, the item the inventory had seen is not (pass 369).
    #[test]
    fn a_new_item_stays_new_across_a_save_and_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let seen = world
            .create_item(hero, "injury_kit", "", 1)
            .expect("the kit");
        world.put_in_backpack(seen);
        let new = world
            .create_item(hero, "mana_potion", "", 1)
            .expect("the potion");
        world.put_in_backpack(new);
        world.mark_new_item(new);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let restore = restore_from_tree(&das::parse(&bytes).expect("the save parses"))
            .expect("the save restores");
        assert_eq!(restore.new_items.len(), 1);

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let backpack: Vec<ObjectId> = loaded.backpack().all().collect();
        assert_eq!(backpack.len(), 2);
        let new_after: Vec<&str> = backpack
            .iter()
            .filter(|&&item| loaded.is_new_item(item))
            .filter_map(|&item| loaded.object(item))
            .map(|o| o.resref.as_str())
            .collect();
        assert_eq!(new_after, ["mana_potion"]);
    }

    /// Pass 405: a plot item (blueprint `Plot`) is written in the party's plot-item list (16211), not the backpack's
    /// (16210), as the real saves write it, and a new plot item keeps its mark across a save and a load (its id is
    /// in the new-item list, which must map to the item the load made).
    #[test]
    fn a_plot_item_is_listed_as_a_plot_item_and_stays_new_across_a_save_and_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let seen = world
            .create_item(hero, "injury_kit", "", 1)
            .expect("the kit");
        world.put_in_backpack(seen);
        let plot = world
            .create_item(hero, "letter", "", 1)
            .expect("the letter");
        world.put_in_backpack(plot);
        world.object_mut(plot).expect("the letter").overrides.plot = Some(true);
        world.mark_new_item(plot);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let tree = das::parse(&bytes).expect("the save parses");
        let party = match tree.get(16003) {
            Some(aurora::gff4_write::Value::Struct(p)) => p,
            _ => panic!("the party record"),
        };
        let count = |label: u32| match party.get(label) {
            Some(aurora::gff4_write::Value::List(_, items)) => items.len(),
            _ => 0,
        };
        assert_eq!(
            count(16210),
            1,
            "the backpack holds the item that is not a plot item"
        );
        assert_eq!(count(16211), 1, "the plot item is in the plot-item list");

        let restore = restore_from_tree(&tree).expect("the save restores");
        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let new_after: Vec<&str> = loaded
            .backpack()
            .all()
            .filter(|&item| loaded.is_new_item(item))
            .filter_map(|item| loaded.object(item))
            .map(|o| o.resref.as_str())
            .collect();
        assert_eq!(new_after, ["letter"]);
    }

    #[test]
    #[ignore = "uses the installed Stone Prisoner control rod blueprint"]
    fn felix_control_rod_inherits_plot_and_preserves_an_explicit_clear() {
        use crate::campaigns::Campaigns;
        use crate::script::funcs_query::is_plot_of;
        use std::{path::PathBuf, sync::Arc};
        let path = PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = Campaigns::discover(&path);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let (rm, _) = campaigns.mount(&path, campaign).unwrap();
        let resources = Arc::new(rm);
        let mut world = World::new(resources.clone());
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let rod = world
            .create_item(hero, "shl100im_control_rod", "", 1)
            .unwrap();
        assert!(is_plot_of(&world, rod));
        world.object_mut(rod).unwrap().overrides.plot = Some(false);
        world.put_in_backpack(rod);
        assert!(!is_plot_of(&world, rod));

        let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
        let tree = das::parse(&das::write(&snapshot).unwrap()).unwrap();
        let restored = crate::save_session::restore_from_tree(&tree).unwrap();
        let mut loaded = World::new(resources);
        let hero = loaded.create_fake_pc();
        loaded.set_hero_for_tests(hero);
        loaded.apply_restore(hero, &restored).unwrap();
        let rod = loaded
            .backpack()
            .all()
            .find(|&item| {
                loaded
                    .object(item)
                    .is_some_and(|obj| obj.resref == "shl100im_control_rod")
            })
            .expect("the cleared rod is still in inventory");
        assert!(!is_plot_of(&loaded, rod));
    }

    /// A new item the hero wears keeps its mark across a save and a load (pass 371: the new-item list held the backpack's
    /// items only, and a worn item's saved id was never mapped to the item the load made for it).
    #[test]
    fn a_new_worn_item_stays_new_across_a_save_and_load() {
        use crate::rules::items::{slot, BaseItemDef};
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let chest_armour = || BaseItemDef {
            id: 0,
            equippable_slots: 1 << slot::CHEST,
            ..Default::default()
        };
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.rules.tables.base_items.insert(0, chest_armour());
        let armour = world
            .create_item(hero, "armour", "", 1)
            .expect("the armour");
        assert!(world.equip_carried_item(hero, armour, slot::CHEST));
        world.mark_new_item(armour);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let restore = restore_from_tree(&das::parse(&bytes).expect("the save parses"))
            .expect("the save restores");

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded.rules.tables.base_items.insert(0, chest_armour());
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let worn: Vec<ObjectId> = loaded
            .equipped_of(pc)
            .into_iter()
            .map(|(_, item)| item)
            .collect();
        assert_eq!(worn.len(), 1, "the armour is worn after the load");
        assert!(
            loaded.is_new_item(worn[0]),
            "the worn new item is still new"
        );
    }

    #[test]
    fn a_camp_companion_is_saved_once_as_a_pool_member() {
        // The camp activates the companion it left, so it is in the camp area. The area's creature records must not
        // hold it as well: the save writes it once, as a pool member (`snapshot`).
        use crate::party::{CAMP_SCRIPT, FOLLOWER_IN_CAMP};
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut camp = Object::new(object_type::AREA, "cam100ar_camp_plains");
        camp.resref = "cam100ar_camp_plains".into();
        camp.script = Some(CAMP_SCRIPT.into());
        let camp = world.insert(camp);
        world.current_area = Some(camp);
        let mut leske = Object::new(object_type::CREATURE, "bdc200cr_leske");
        leske.resref = "bdc200cr_leske".into();
        let leske = world.insert(leske);
        world.game.set_int(leske, "FollowerState", FOLLOWER_IN_CAMP);
        world.remember_in_pool(leske);
        world.join_camp_area(leske);
        assert_eq!(world.object(leske).and_then(|o| o.area), Some(camp));

        let (_, creatures) = world.area_save_objects();
        assert!(
            creatures.iter().all(|c| c.id != leske.0),
            "the camp's creature list does not hold the companion"
        );
    }

    #[test]
    fn the_party_leader_round_trips_through_the_save() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.script.party_leader = Some(hero);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("a restore");
        assert_eq!(restore.party_leader, Some(hero.0));

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded
            .apply_restore(pc, &restore)
            .expect("applying the save");
        assert_eq!(loaded.script.party_leader, Some(pc));
    }

    #[test]
    fn heroic_totals_include_combat_since_the_previous_save() {
        use crate::heroic::{DAMAGE, KILLS, PARTY_DAMAGE, PARTY_KILLS};
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        let saved = |world: &World| {
            let snapshot = world.snapshot(Clock { seconds: 0 }).unwrap();
            let bytes = das::write(&snapshot).unwrap();
            restore_from_tree(&das::parse(&bytes).unwrap()).unwrap()
        };

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.restore_heroic(
            hero,
            &[(KILLS, 7.0), (DAMAGE, 200.0), (6, 94.5)],
            &[(PARTY_KILLS, 21.0), (PARTY_DAMAGE, 900.0), (31, 15.0)],
        );
        let restore = saved(&world);

        let mut loaded = test_world();
        let hero = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(hero);
        loaded.apply_restore(hero, &restore).unwrap();
        let foe = loaded.insert(Object::new(object_type::CREATURE, "foe"));
        loaded.heroic_damage(hero, foe, 25.0);
        loaded.heroic_kill(hero, foe);

        let restored = saved(&loaded);
        for expected in [(KILLS, 8.0), (DAMAGE, 225.0), (6, 94.5)] {
            assert!(restored.hero.heroic.contains(&expected), "{expected:?}");
        }
        for expected in [(PARTY_KILLS, 22.0), (PARTY_DAMAGE, 925.0), (31, 15.0)] {
            assert!(
                restored.hero.heroic_party.contains(&expected),
                "{expected:?}"
            );
        }
    }

    /// The character the player controls is the party's selected character (16270), apart from the leader (16278):
    /// Slot_7 names Morrigan and its leader is the hero, and the original loads it with Morrigan controlled. The load's
    /// side needs the companions' blueprints: `saves_restore::slot_7_loads_with_morrigan_controlled`.
    #[test]
    fn the_controlled_companion_is_the_selected_character_of_the_save() {
        use crate::save_session::restore_from_tree;
        use crate::world::{object_type, test_world, Object};

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut alistair = Object::new(object_type::CREATURE, "gen00fl_alistair");
        alistair.resref = "gen00fl_alistair".into();
        let alistair = world.insert(alistair);
        world.join_party(alistair);
        world.script.party_leader = Some(hero);
        world.select_members(&[alistair]);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("a restore");
        assert_eq!(restore.party_leader, Some(hero.0));
        assert_eq!(restore.selected_character, Some(alistair.0));
    }

    #[test]
    fn every_visited_area_keeps_its_objects_in_the_save() {
        use crate::save_session::{restore_from_tree, saved_areas};
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);

        // The first area: a placeable the player opened (state 2, not usable) and one that stays.
        let tomb = area_named(&mut world, "tomb");
        let chest = placeable(&mut world, tomb, "chest_wood", [1.0, 2.0, 0.0]);
        world
            .object_mut(chest)
            .expect("chest")
            .overrides
            .placeable_state = Some(2);
        placeable(&mut world, tomb, "lever", [5.0, 5.0, 0.0]);
        // Its objects are the ones the snapshot writes once the area is left
        let left = world.area_save_objects();
        world.leave_area();
        assert_eq!(world.visited_areas.get("tomb"), Some(&left));

        // The second area is the current one, with a placeable of its own
        let crypt = area_named(&mut world, "crypt");
        placeable(&mut world, crypt, "urn", [0.0, 0.0, 0.0]);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let saved = saved_areas(&root);
        assert_eq!(
            saved.keys().map(String::as_str).collect::<Vec<_>>(),
            ["crypt", "tomb"],
            "one record per visited area"
        );
        assert_eq!(saved["tomb"], left, "the visited area keeps its state");
        assert_eq!(saved["tomb"].0.len(), 2);
        assert_eq!(
            saved["tomb"].0[0].state, 2,
            "the opened chest keeps its state"
        );
        assert_eq!(saved["crypt"].0.len(), 1);

        // The load reads the same records back, and keeps the other areas for the next save
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        assert_eq!(restore.other_areas.len(), 1);
        assert_eq!(restore.other_areas["tomb"], left);
        let mut next = test_world();
        let pc = next.insert(Object::new(object_type::CREATURE, "hero"));
        next.set_hero_for_tests(pc);
        next.apply_restore(pc, &restore)
            .expect("the restore applies");
        let again = next.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            saved_areas(&again).get("tomb"),
            saved_areas(&root).get("tomb")
        );
    }

    #[test]
    fn an_area_entered_again_keeps_its_locals() {
        // The forest's first visit sets AREA_DO_ONCE_A on the area object. A second visit is a new area object,
        // and without its locals the do-once guard replays (the forest's Tamlen talk came back with Merrill).
        use crate::world::test_world;
        use nwscript::Variable;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let forest = area_named(&mut world, "forest");
        world
            .object_mut(forest)
            .expect("the area")
            .vars
            .set("AREA_DO_ONCE_A", Variable::Int(1));
        world.leave_area();

        let again = area_named(&mut world, "forest");
        assert_eq!(
            world
                .object(again)
                .and_then(|o| o.vars.get("AREA_DO_ONCE_A").cloned()),
            None,
            "a new area object has no locals yet"
        );
        assert!(world.restore_visited_area().is_empty());
        assert_eq!(
            world
                .object(again)
                .and_then(|o| o.vars.get("AREA_DO_ONCE_A").cloned()),
            Some(Variable::Int(1)),
            "the left area's locals come back on the second visit"
        );
    }

    #[test]
    fn an_object_of_an_area_entered_again_gets_its_saved_id_back_and_a_destroyed_one_drops_its_entry(
    ) {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        // A chest the load restored under the save's id 900
        let tomb = area_named(&mut world, "tomb");
        let chest = placeable(&mut world, tomb, "chest_wood", [1.0, 2.0, 0.0]);
        world.saved_ids.insert(900, chest);
        world.leave_area();
        // The chest is destroyed with the area, and so is its entry (its port id may be reused)
        assert!(
            world.saved_ids.is_empty(),
            "the destroyed chest's entry is dropped"
        );
        assert_eq!(
            world.visited_saved_ids.get("tomb"),
            Some(&std::collections::HashMap::from([(chest.0, 900)])),
            "the area keeps the port id of each saved object, as it was at the leave"
        );

        // Entered again, the ARE's chest takes the cached state, and the save id comes back to the new object
        let again = area_named(&mut world, "tomb");
        let new_chest = placeable(&mut world, again, "chest_wood", [1.0, 2.0, 0.0]);
        assert!(world.restore_visited_area().is_empty());
        assert_eq!(
            world.saved_ids.len(),
            1,
            "only the save id maps: no port id is taken for a save id"
        );
        assert_eq!(world.saved_ids.get(&900), Some(&new_chest));

        // Left again, the translation is the new port id's
        world.leave_area();
        assert_eq!(
            world.visited_saved_ids.get("tomb"),
            Some(&std::collections::HashMap::from([(new_chest.0, 900)]))
        );
    }

    /// A worn item's bonus is counted once when its area is entered again. The cached creature holds the bonus its worn
    /// item gives (as the save writes it), and the re-entry put it back as a kept effect whose creator is the old item,
    /// so the creature held it twice, and a bulk removal took the bonus off.
    #[test]
    fn a_worn_items_bonus_is_not_doubled_when_its_area_is_entered_again() {
        use crate::rules::effects::MODIFY_PROPERTY;
        use crate::rules::items::{Item, ItemProperty};
        use crate::rules::tables::WILLPOWER;
        use crate::script::host::testing::invoke;
        use crate::script::host::DaHost;
        use crate::world::test_world;
        use nwscript::{ObjectId, Variable};

        let bonus = || Item {
            properties: vec![ItemProperty {
                property_id: 1,
                power: 1,
                effect: MODIFY_PROPERTY,
                int0: WILLPOWER,
                float0: 5.0,
                all_attributes: false,
            }],
            ..Default::default()
        };
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let lothering = area_named(&mut world, "lothering");
        let (old_item, new_item) = (ObjectId(0x501), ObjectId(0x601));
        world.rules.items.insert(old_item, bonus());
        let genlock = creature_in(&mut world, lothering, "genlock_dagger", [1.0, 2.0, 0.0]);
        world.object_mut(genlock).expect("the creature").are_index = Some(0);
        world.rules.set_base(genlock, WILLPOWER, 10.0);
        world
            .rules
            .creatures
            .entry(genlock)
            .or_default()
            .inventory
            .equipped
            .insert(11, old_item);
        world.leave_area();

        // Entered again, the ARE's creature takes the cached state and wears its own copy of the item
        let again = area_named(&mut world, "lothering");
        let entered = creature_in(&mut world, again, "genlock_dagger", [1.0, 2.0, 0.0]);
        world.object_mut(entered).expect("the creature").are_index = Some(0);
        world.rules.items.insert(new_item, bonus());
        world
            .rules
            .creatures
            .entry(entered)
            .or_default()
            .inventory
            .equipped
            .insert(11, new_item);
        assert!(world.restore_visited_area().is_empty());

        let written = world.saved_effects(entered);
        let bonus_records = written
            .iter()
            .filter(|e| e.kind == MODIFY_PROPERTY && e.ability == 0)
            .count();
        assert_eq!(
            bonus_records, 1,
            "the worn item's bonus is one record, not the cached copy as well"
        );
        assert_eq!(world.rules.modifier(entered, WILLPOWER), 5.0);

        // A bulk removal (RemoveAllEffects keeps only the ability 500000 range) leaves the worn bonus in place
        {
            let mut h = DaHost::dao(&mut world);
            invoke(
                &mut h,
                "RemoveAllEffects",
                vec![
                    Variable::Object(entered),
                    Variable::Int(0),
                    Variable::Int(0),
                ],
            );
        }
        assert_eq!(
            world.rules.modifier(entered, WILLPOWER),
            5.0,
            "the worn item's bonus survives a bulk removal"
        );
    }

    #[test]
    fn an_area_locals_survive_a_save_and_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;
        use nwscript::Variable;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let forest = area_named(&mut world, "forest");
        world
            .object_mut(forest)
            .expect("the area")
            .vars
            .set("AREA_DO_ONCE_A", Variable::Int(1));
        world.leave_area();
        area_named(&mut world, "crypt");

        // The save writes the left area's VarTable with its record, and the load reads it back
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        assert_eq!(
            restore.other_area_variables["forest"],
            vec![(
                "AREA_DO_ONCE_A".to_string(),
                crate::save_session::ScriptValue::Int(1)
            )]
        );
        let mut next = test_world();
        let pc = next.insert(Object::new(object_type::CREATURE, "hero"));
        next.set_hero_for_tests(pc);
        next.apply_restore(pc, &restore)
            .expect("the restore applies");

        // The loaded game enters the forest: its do-once local is still set
        let again = area_named(&mut next, "forest");
        assert!(next.restore_visited_area().is_empty());
        assert_eq!(
            next.object(again)
                .and_then(|o| o.vars.get("AREA_DO_ONCE_A").cloned()),
            Some(Variable::Int(1))
        );
    }

    /// The Wide Open World's pin states survive a save and a load (`SAVEGAME_WORLDMAP`). Before, the writer left the
    /// world map out, so a Redcliffe pin the scripts had set to active loaded as the file's grayed one, and the trip
    /// from the Urn could not start from a save (gaps/playthrough-blockers.md, pass 176).
    #[test]
    fn the_wide_open_world_pin_states_survive_a_save_and_load() {
        use crate::world::test_world;
        use crate::world_map::{Pin, WorldMapDef, STATE_ACTIVE, STATE_DESTROYED, STATE_GRAYED_OUT};
        let map = || WorldMapDef {
            name: "wide_open_world".into(),
            routes: Vec::new(),
            id: 0,
            pins: vec![
                Pin {
                    index: 0,
                    tag: "wml_wow_lothering".into(),
                    state: STATE_DESTROYED,
                    ..Pin::default()
                },
                Pin {
                    index: 1,
                    tag: "wml_wow_redcliffe".into(),
                    state: STATE_GRAYED_OUT,
                    ..Pin::default()
                },
            ],
        };
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.script.ui.world_map.primary = Some(map());
        assert!(world.script.ui.world_map.set_state(1, STATE_ACTIVE));

        let map_state = world.world_map_mut();
        map_state.last_pin = Some(1);
        map_state.paths.insert(
            "wide_open_world".into(),
            crate::world_map::TravelPath {
                points: vec![(10.5, 20.0), (30.0, 40.5), (50.0, 60.0)],
                before: 2,
            },
        );
        map_state.paths.insert(
            "denerim".into(),
            crate::world_map::TravelPath {
                points: vec![(75.0, 89.0)],
                before: 0,
            },
        );
        let paths = map_state.paths.clone();
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let restore = crate::save_session::restore_from_tree(&das::parse(&bytes).expect("parses"))
            .expect("the save restores");
        assert_eq!(
            restore.world_map_states,
            vec![
                ("wml_wow_lothering".to_string(), STATE_DESTROYED),
                ("wml_wow_redcliffe".to_string(), STATE_ACTIVE),
            ]
        );

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded.script.ui.world_map.primary = Some(map());
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert_eq!(
            loaded.script.ui.world_map.state_of(1),
            Some(STATE_ACTIVE),
            "the loaded Redcliffe pin is the saved active one"
        );
        assert_eq!(loaded.ui().world_map.last_pin, Some(1));
        assert_eq!(loaded.ui().world_map.paths, paths);
        loaded
            .world_map_mut()
            .paths
            .insert("wide_open_world".into(), Default::default());
        let resaved = through_the_file(&loaded.snapshot(Clock { seconds: 1 }).unwrap());
        let resumed = crate::save_session::restore_from_tree(&resaved).unwrap();
        assert_eq!(resumed.world_map_paths, loaded.ui().world_map.paths);
        assert_eq!(resumed.world_map_last_pin, Some(1));
    }

    /// The Denerim climax map as primary survives a save and a load: the save names it (label 16781) with its pins' states,
    /// and the load reads it back. Slot_14 (the city gates) has it primary with the five trips' pins grayed out; a pin a
    /// script activated is still active after a save.
    #[test]
    fn the_climax_map_as_primary_survives_a_save_and_load() {
        use crate::world::test_world;
        use crate::world_map::{
            AltMap, Pin, WorldMapDef, CLIMAX_MAP, STATE_ACTIVE, STATE_GRAYED_OUT,
        };
        let map = || WorldMapDef {
            name: CLIMAX_MAP.into(),
            routes: Vec::new(),
            id: 4,
            pins: ["wml_cli_city_gates", "wml_cli_palace_district"]
                .iter()
                .enumerate()
                .map(|(index, tag)| Pin {
                    index,
                    tag: (*tag).into(),
                    state: STATE_GRAYED_OUT,
                    ..Pin::default()
                })
                .collect(),
        };
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.script.ui.world_map.primary = Some(map());
        world.script.ui.world_map.primary_alt = Some(AltMap::Climax);
        assert!(world.script.ui.world_map.set_state(1, STATE_ACTIVE));

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let bytes = das::write(&root).expect("the save writes");
        let restore = crate::save_session::restore_from_tree(&das::parse(&bytes).expect("parses"))
            .expect("the save restores");
        assert_eq!(
            restore.world_map_primary,
            Some((
                AltMap::Climax,
                vec![
                    ("wml_cli_city_gates".to_string(), STATE_GRAYED_OUT),
                    ("wml_cli_palace_district".to_string(), STATE_ACTIVE),
                ]
            ))
        );

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        loaded.script.ui.world_map.primary = Some(map());
        loaded.script.ui.world_map.primary_alt = Some(AltMap::Climax);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert_eq!(loaded.script.ui.world_map.state_of(1), Some(STATE_ACTIVE));
        assert_eq!(loaded.script.ui.world_map.primary_alt, Some(AltMap::Climax));
    }

    /// A loaded character's fields the port has no model of are kept by the next save: its active flag, its tag, its morph
    /// names, its quickbar (in the stat sheet), its appearance's other fields and its portrait values. The fields the port
    /// models are the port's (its position here), so a loaded value of one is replaced. Before the pass that kept the loaded
    /// records, the save dropped all of these (gaps/playthrough-blockers.md, pass 376).
    #[test]
    fn a_loaded_characters_unmodelled_fields_are_kept_by_the_next_save() {
        use crate::world::test_world;

        let mut world = test_world();
        let mut hero_object = Object::new(object_type::CREATURE, "hero");
        hero_object.position = [1.0, 2.0, 3.0];
        let hero = world.insert(hero_object);
        world.set_hero_for_tests(hero);
        // The record the save held: the quickbar entry 16308 in the stat sheet, the appearance's gender and skin fields,
        // the morph names and a portrait value; its position is one the port does not have
        let mut quick = Record::new();
        quick.set(16311, Value::Sint32(617));
        quick.set(16331, Value::Uint32(0));
        let mut stats = Record::new();
        stats.set(16308, list(vec![Value::Struct(quick)]));
        let mut look = Record::new();
        look.set(16321, Value::Uint8(3));
        look.set(16322, Value::Uint8(2));
        let mut base = Record::new();
        // 16222 is the object tag (OBJECT_TAG) of a creature record
        base.set(16222, Value::String("player".into()));
        base.set(16201, Value::Sint32(1));
        base.set(16951, Value::String("ss_pc_fdwarf_sultry".into()));
        base.set(L::SAVEGAME_APPEARANCE, Value::Struct(look));
        base.set(16332, Value::Float32(-7.5288));
        base.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(stats));
        base.set(L::POSITION, Value::Vector3f([9.0, 9.0, 9.0]));
        world.loaded.characters.insert(hero, base);

        let fresh = world.character_record(hero, true);
        assert_eq!(fresh.get(16222), Some(&Value::String("player".into())));
        assert_eq!(fresh.get(16201), Some(&Value::Sint32(1)));
        assert_eq!(
            fresh.get(16951),
            Some(&Value::String("ss_pc_fdwarf_sultry".into()))
        );
        assert_eq!(fresh.get(16332), Some(&Value::Float32(-7.5288)));
        let Some(Value::Struct(look)) = fresh.get(L::SAVEGAME_APPEARANCE) else {
            panic!("the appearance is kept");
        };
        assert_eq!(look.get(16321), Some(&Value::Uint8(3)));
        let Some(Value::Struct(stats)) = fresh.get(L::SAVEGAME_CREATURE_STATS) else {
            panic!("the stat sheet is written");
        };
        assert!(stats.get(16308).is_some(), "the quickbar is kept");
        // The port's own field wins over the loaded one
        assert_eq!(
            fresh.get(L::POSITION),
            Some(&Value::Vector3f([1.0, 2.0, 3.0]))
        );
    }

    /// A companion with no loaded record takes its constant fields from a loaded party record: the lowest-id one. The
    /// loaded records sit in a std `HashMap`, whose order changes per process, so the first one it yields would make the
    /// save differ from run to run.
    #[test]
    fn a_new_companion_takes_the_constants_of_the_lowest_id_party_record() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let first = world.insert(Object::new(object_type::CREATURE, "alistair"));
        let second = world.insert(Object::new(object_type::CREATURE, "morrigan"));
        let companion = world.insert(Object::new(object_type::CREATURE, "dog"));
        assert!(first.0 < second.0, "the ids rise with the inserts");
        for (id, value) in [(second, 2), (first, 1)] {
            let mut record = Record::new();
            record.set(NEW_CHARACTER_CONSTANTS[0], Value::Sint32(value));
            world.loaded.characters.insert(id, record);
        }
        let fresh = world.character_record(companion, false);
        assert_eq!(
            fresh.get(NEW_CHARACTER_CONSTANTS[0]),
            Some(&Value::Sint32(1))
        );
    }

    /// A new game has no loaded party record to copy the constants from: a companion's record holds the values of the real
    /// saves' pool members, in the file's types (pass 712: written as 0, the original read a character that cannot level
    /// up, cannot change its equipment, is not interactive and has no tactics table). An object the area file gave no
    /// facing (orientation [0; 4]) is written as the identity rotation, as the original rewrote it.
    #[test]
    fn a_companion_of_a_new_game_holds_the_real_constants_and_a_facing() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let companion = world.insert(Object::new(object_type::CREATURE, "dog"));
        assert!(world.loaded.characters.is_empty());
        let fresh = world.character_record(companion, false);
        assert_eq!(fresh.get(16456), Some(&Value::Sint8(-1)), "can level up");
        assert_eq!(fresh.get(16463), Some(&Value::Uint8(1)), "equipment");
        assert_eq!(fresh.get(16459), Some(&Value::Uint8(1)), "interactive");
        assert_eq!(fresh.get(16821), Some(&Value::Uint8(1)), "tactics table");
        assert_eq!(fresh.get(16226), Some(&Value::Sint32(-1)), "max items");
        assert_eq!(fresh.get(16212), Some(&Value::Sint32(-1)), "money");
        assert_eq!(fresh.get(16600), Some(&Value::Uint32(u32::MAX)), "body bag");
        // The look has the appearance type in the file's Uint16 (it was left out and read as 0, no portrait)
        let Some(Value::Struct(look)) = fresh.get(L::SAVEGAME_APPEARANCE) else {
            panic!("the companion's look is written");
        };
        assert_eq!(look.get(16321), Some(&Value::Uint16(0)));
        assert_eq!(look.get(16327), Some(&Value::Uint16(0)));
        assert_eq!(
            fresh.get(L::ORIENTATION),
            Some(&Value::Quaternionf([0.0, 0.0, 0.0, 1.0]))
        );
    }

    /// The party's backpack capacity (16226) comes back as the leader's MaxInventory, and the selected character (16270)
    /// is the restored object of the id the save named. A save with no loaded party writes the default capacity.
    /// An area record is written with the template of the real saves' areas (`ARE1`), whether the save held the area or
    /// not and whatever tag the loaded areas have, not the schema template that holds the most of its fields: the original
    /// read the port's new areas, Lothering among them, as trigger records (pass 726: also when the loaded save's areas
    /// had no tag at all).
    #[test]
    fn a_new_area_takes_the_area_template() {
        // the loaded area has the tag, or none (an older port save wrote none), or the trigger template the writer once
        // gave the port's new areas: the new area is written with the real saves' area template in each case
        for loaded_tag in [0x4152_4531, 0, 0x5452_4752] {
            let mut loaded = Record::new();
            loaded.set(AREA_TAG, Value::String("pre100ar_kings_camp".into()));
            loaded.set_tag(loaded_tag);
            let mut fresh = Record::new();
            fresh.set(AREA_TAG, Value::String("lot100ar_lothering".into()));
            let written = over_loaded_area(
                &[loaded.clone()],
                "lot100ar_lothering",
                fresh,
                None,
                &Default::default(),
            );
            assert_eq!(
                written.tag(),
                AREA_TEMPLATE_TAG,
                "loaded tag {loaded_tag:x}"
            );
            // an area the save held is written with it as well
            let mut again = Record::new();
            again.set(AREA_TAG, Value::String("pre100ar_kings_camp".into()));
            let written = over_loaded_area(
                &[loaded],
                "pre100ar_kings_camp",
                again,
                None,
                &Default::default(),
            );
            assert_eq!(
                written.tag(),
                AREA_TEMPLATE_TAG,
                "loaded tag {loaded_tag:x}"
            );
        }
        let mut fresh = Record::new();
        fresh.set(AREA_TAG, Value::String("lot100ar_lothering".into()));
        let written = over_loaded_area(&[], "lot100ar_lothering", fresh, None, &Default::default());
        assert_eq!(written.tag(), AREA_TEMPLATE_TAG);
    }

    /// A companion who joined in the session has no loaded record: its record takes the fields every party record of the
    /// real saves holds alike from a loaded companion's record (rank 100, team -1, controllable), and its own script,
    /// race and appearance, not the 0 the list's shared template wrote (the original showed no portrait for Morrigan).
    /// The hero's record is never the donor (its head morph name broke the file in the original).
    #[test]
    fn a_companion_new_to_the_session_gets_the_party_record_fields() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let alistair = world.insert(Object::new(object_type::CREATURE, "gen00fl_alistair"));
        let mut morrigan = Object::new(object_type::CREATURE, "gen00fl_morrigan");
        morrigan.script = Some("player_core.ncs".into());
        let morrigan = world.insert(morrigan);
        world.join_party(alistair);
        world.join_party(morrigan);
        let mut look = Record::new();
        look.set(APPEARANCE_TYPE, Value::Uint32(15));
        look.set(L::SAVEGAME_APPEARANCE_GENDER, Value::Uint8(1));
        let mut loaded = Record::new();
        loaded.set(16458, Value::Uint8(1));
        loaded.set(16612, Value::Sint32(100));
        loaded.set(16453, Value::Sint32(-1));
        loaded.set(HEARTBEAT_INTERVAL, Value::Float32(3.0));
        loaded.set(L::SAVEGAME_APPEARANCE, Value::Struct(look));
        world.loaded.characters.insert(alistair, loaded);
        let mut hero_record = Record::new();
        hero_record.set(16458, Value::Uint8(1));
        hero_record.set(L::SAVEGAME_APPEARANCE, Value::Struct(Record::new()));
        world.loaded.characters.insert(hero, hero_record);

        let record = world.carried_character(morrigan, world.character_record(morrigan, false));
        assert_eq!(record.get(16612), Some(&Value::Sint32(100)), "rank");
        assert_eq!(record.get(16453), Some(&Value::Sint32(-1)), "team");
        assert_eq!(record.get(16458), Some(&Value::Uint8(1)), "controllable");
        assert_eq!(
            record.get(HEARTBEAT_INTERVAL),
            Some(&Value::Float32(3.0)),
            "an active member's heartbeat"
        );
        assert_eq!(
            record.get(OBJECT_EVENT_SCRIPT),
            Some(&Value::String("player_core".into())),
            "the script, without its extension"
        );
        let Some(Value::Struct(look)) = record.get(L::SAVEGAME_APPEARANCE) else {
            panic!("no appearance block");
        };
        assert!(
            look.get(APPEARANCE_TYPE).is_some(),
            "a companion's appearance block, from a companion's record"
        );
    }

    /// A new game's hero holds no loaded record: its appearance block carries the gender and the appearance type (0 was written
    /// before, where the blueprint has the race's), and the head morph the creation or `start` gave it. A loaded hero keeps its
    /// own record's type (pass 735; the original crashed on the character screen of a hero with no head).
    #[test]
    fn a_new_games_hero_is_written_with_its_appearance_type_and_head() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.hero_look = HeroLook {
            head_morph: vec![71, 70],
            gender: Some(1),
            race: Some(2),
        };
        let appearance = |world: &World| {
            let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
            let Some(Value::Struct(player)) = root.get(L::SAVEGAME_PLAYERCHAR) else {
                panic!("the player is written");
            };
            let Some(Value::Struct(hero)) = player.get(L::SAVEGAME_PLAYERCHAR_CHAR) else {
                panic!("the hero is written");
            };
            let morph = hero.get(L::SAVEGAME_HEAD_MORPH).is_some();
            let Some(Value::Struct(look)) = hero.get(L::SAVEGAME_APPEARANCE) else {
                panic!("no appearance block");
            };
            (
                look.get(APPEARANCE_TYPE).is_some(),
                look.get(APPEARANCE_ORIGINAL_TYPE).is_some(),
                morph,
            )
        };
        assert_eq!(appearance(&world), (true, true, true));
        // A loaded hero's record keeps the type it has: none is written over it
        world.loaded.characters.insert(hero, Record::new());
        assert_eq!(appearance(&world), (false, false, true));
    }

    #[test]
    fn a_loaded_capacity_and_selected_character_come_back_in_the_next_save() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut party = Record::new();
        party.set(CAPACITY, Value::Sint32(90));
        party.set(SELECTED_CHARACTER, Value::Uint32(121));
        world.loaded.party = Some(party);
        world.saved_ids.insert(121, hero);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(party)) = root.get(L::SAVEGAME_PARTYLIST) else {
            panic!("the party is written");
        };
        assert_eq!(party.get(CAPACITY), Some(&Value::Sint32(90)));
        // Written under the save's id, as the save gave the hero to the port (`write_ids`)
        assert_eq!(party.get(SELECTED_CHARACTER), Some(&Value::Uint32(121)));
    }

    /// The quickbar the next save writes is the port's bar (pass 447): a slot the player filled is written with its ability,
    /// the potion the loaded save held in a slot the bar leaves empty is kept as loaded, and the file keeps both. Before, the
    /// writer kept the loaded list whatever the bar was, so a change made in play was lost on the next save.
    #[test]
    fn a_changed_quickbar_is_the_one_the_next_save_writes_and_a_loaded_potion_stays() {
        use crate::quickbar::SavedSlot;
        use crate::world::test_world;
        // The bar the port holds after the test's changes: the loaded ability, the player's drag, and the potion
        let quick_expected = || {
            vec![
                SavedSlot {
                    slot: 0,
                    ability: 3044,
                    item: String::new(),
                },
                SavedSlot {
                    slot: 6,
                    ability: 11,
                    item: String::new(),
                },
                SavedSlot {
                    slot: 13,
                    ability: 200010,
                    item: "gen_im_qck_health_101".into(),
                },
            ]
        };
        let quick = |slot: u32, ability: i32, tag: &str| {
            let mut e = Record::new();
            e.set(16311, Value::Sint32(ability));
            e.set(16312, Value::String(tag.into()));
            e.set(16331, Value::Uint32(slot));
            Value::Struct(e)
        };
        let mut world = test_world();
        let mut hero_object = Object::new(object_type::CREATURE, "hero");
        hero_object.resref = "default_player".into();
        let hero = world.insert(hero_object);
        world.set_hero_for_tests(hero);
        let mut stats = Record::new();
        stats.set(
            16308,
            list(vec![
                quick(0, 3044, ""),
                quick(13, 200010, "gen_im_qck_health_101"),
            ]),
        );
        let mut base = Record::new();
        base.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(stats));
        world.loaded.characters.insert(hero, base);
        // The port's bar: the loaded ability kept, the player's drag into slot 7
        world.restore_quickbar(
            hero,
            &[crate::quickbar::SavedSlot {
                slot: 0,
                ability: 3044,
                item: String::new(),
            }],
        );
        world.set_quickslot(hero, 6, 11);

        let record = world.character_record(hero, true);
        let member = crate::save_session::member(&record, "test").expect("the member reads back");
        assert_eq!(member.quickslots, Some(quick_expected()));
        // Through the file bytes: the entries read back in the same slots, and the potion keeps its tag
        let mut root = Record::new();
        root.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(record));
        let bytes = das::write(&root).expect("the record writes");
        let parsed = das::parse(&bytes).expect("the bytes parse");
        let Some(Value::Struct(hero_record)) = parsed.get(L::SAVEGAME_PLAYERCHAR_CHAR) else {
            panic!("the hero record reads back");
        };
        let member =
            crate::save_session::member(hero_record, "test").expect("the member reads back");
        assert_eq!(member.quickslots, Some(quick_expected()));
        let Some(Value::Struct(sheet)) = hero_record.get(L::SAVEGAME_CREATURE_STATS) else {
            panic!("the stat sheet is written");
        };
        let Some(Value::List(_, entries)) = sheet.get(16308) else {
            panic!("the quickbar list is written");
        };
        let potion = entries.iter().find_map(|entry| match entry {
            Value::Struct(e) if e.get(16331) == Some(&Value::Uint32(13)) => Some(e),
            _ => None,
        });
        assert_eq!(
            potion.and_then(|e| e.get(16312)),
            Some(&Value::String("gen_im_qck_health_101".into())),
            "the loaded potion keeps its item tag in its slot"
        );
    }

    /// A saved area record: its resref, a sounds field (16050) the port has no model of, and nothing else.
    fn saved_area(tag: &str, sound: i32) -> Record {
        let mut area = Record::new();
        area.set(AREA_TAG, Value::String(tag.into()));
        area.set(16050, Value::Sint32(sound));
        area
    }

    /// The area list a save holds: one record per area, labelled 0..n.
    fn area_list(areas: Vec<Record>) -> Value {
        let mut list = Record::new();
        for (i, area) in areas.into_iter().enumerate() {
            list.set(i as u32, Value::Struct(area));
        }
        Value::Struct(list)
    }

    /// The area records of a snapshot's area list, in label order.
    fn areas_of(root: &Record) -> Vec<Record> {
        let Some(Value::Generic(list) | Value::Struct(list)) = root.get(AREA_LIST) else {
            panic!("no area list");
        };
        let mut entries: Vec<(u32, Record)> = list
            .fields()
            .iter()
            .map(|(label, v)| match v {
                Value::Struct(a) => (*label, a.clone()),
                other => panic!("an area entry is not a record: {other:?}"),
            })
            .collect();
        entries.sort_by_key(|(label, _)| *label);
        entries.into_iter().map(|(_, a)| a).collect()
    }

    /// A creature of the area `area` in the world, at `at`, as the area's ARE would place it.
    fn creature_in(world: &mut World, area: ObjectId, resref: &str, at: [f32; 3]) -> ObjectId {
        let mut object = Object::new(object_type::CREATURE, resref);
        object.resref = resref.into();
        object.position = at;
        object.area = Some(area);
        world.insert(object)
    }

    #[test]
    fn a_queued_event_the_loaded_save_held_is_not_written_back_once_the_port_has_fired_it() {
        // Pass 467: the writer laid the port's queue over the loaded game state, and a loaded entry the port did not write
        // (fired, or dropped at the load) was kept. Slot_13 came back with its one event after a second in the port.
        use crate::save_events::{read_queue, with_queue, SavedEvent};
        use crate::world::test_world;

        let entry = |time: i64| SavedEvent {
            day: 450_331,
            time,
            priority: 10,
            caller: 0,
            recipient: 0,
            event_type: 50_007,
            creator: 0,
            target: 0,
            ints: Vec::new(),
            floats: Vec::new(),
            booleans: Vec::new(),
            vectors: Vec::new(),
            orientations: Vec::new(),
            resources: Vec::new(),
            strings: Vec::new(),
            objects: Vec::new(),
            script: String::new(),
        };
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        // The loaded save holds two events; the session has none pending
        let mut tree = Record::new();
        tree.set(
            save_events::GAME_STATE,
            Value::Struct(with_queue(
                Record::new(),
                &[entry(1_604_609), entry(1_700_000)],
            )),
        );
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            read_queue(&root).len(),
            0,
            "the port holds no event, and the save writes none"
        );
    }

    /// An area the session did not enter is copied through as the save had it, and the labels of the area list are 0..n.
    #[test]
    fn an_area_the_session_did_not_enter_is_kept_as_the_save_had_it() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut tree = Record::new();
        tree.set(
            AREA_LIST,
            area_list(vec![saved_area("crypt", 3), saved_area("tomb", 9)]),
        );
        world.loaded.tree = Some(tree);
        // The session is in the crypt; the tomb is an area it did not enter
        area_named(&mut world, "crypt");

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let areas = areas_of(&root);
        assert_eq!(areas.len(), 2, "one record per saved area");
        let tomb = areas
            .iter()
            .find(|a| tag_of(a) == Some("tomb"))
            .expect("the tomb is kept");
        assert_eq!(
            tomb,
            &saved_area("tomb", 9),
            "the tomb is as the save had it"
        );
        let crypt = areas
            .iter()
            .find(|a| tag_of(a) == Some("crypt"))
            .expect("the current area is written");
        assert_eq!(
            crypt.get(16050),
            Some(&Value::Sint32(3)),
            "the current area keeps its field"
        );
        let Some(Value::Generic(list) | Value::Struct(list)) = root.get(AREA_LIST) else {
            panic!("no area list");
        };
        let mut labels: Vec<u32> = list.fields().iter().map(|(label, _)| *label).collect();
        labels.sort_unstable();
        assert_eq!(labels, vec![0, 1]);
    }

    /// The objects of an area the session entered are laid over the loaded objects they came from (by saved id, with the
    /// same template), and the area keeps the fields the port has no model of. A placeable the save did not hold is the
    /// port's record alone.
    #[test]
    fn an_area_objects_are_laid_over_the_loaded_objects_they_came_from() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let crypt = area_named(&mut world, "crypt");
        let thug = creature_in(&mut world, crypt, "cr_thug", [1.0, 2.0, 0.0]);
        let urn = placeable(&mut world, crypt, "urn", [0.0, 0.0, 0.0]);
        let new_chest = placeable(&mut world, crypt, "chest_new", [4.0, 4.0, 0.0]);
        // The saved ids the load matched them by (the save's object ids, 158348 and 50)
        world.saved_ids.insert(158_348, thug);
        world.saved_ids.insert(50, urn);

        // The loaded record of the crypt: the thug with a field of its own (16600) and an unmodelled effect-free record
        let mut loaded_thug = Record::new();
        loaded_thug.set(OBJECT_ID, Value::Sint32(158_348));
        loaded_thug.set(TEMPLATE, Value::String("cr_thug".into()));
        loaded_thug.set(16600, Value::Sint32(5));
        let mut loaded_urn = Record::new();
        loaded_urn.set(OBJECT_ID, Value::Sint32(50));
        loaded_urn.set(TEMPLATE, Value::String("urn".into()));
        loaded_urn.set(16610, Value::String("unmodelled".into()));
        let mut crypt_saved = saved_area("crypt", 3);
        crypt_saved.set(
            AREA_CREATURES,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![Value::Struct(loaded_thug)],
            ),
        );
        crypt_saved.set(
            AREA_PLACEABLES,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![Value::Struct(loaded_urn)],
            ),
        );
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![crypt_saved]));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let areas = areas_of(&root);
        assert_eq!(areas.len(), 1);
        let crypt = &areas[0];
        assert_eq!(
            crypt.get(16050),
            Some(&Value::Sint32(3)),
            "the area's sounds"
        );
        let Some(Value::List(_, creatures)) = crypt.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        // Written under the save's id (`write_ids`), which is the loaded record's
        let Some(Value::Struct(thug_record)) = creatures.iter().find(
            |v| matches!(v, Value::Struct(r) if r.get(OBJECT_ID) == Some(&Value::Sint32(158_348))),
        ) else {
            panic!("the thug is written");
        };
        assert_eq!(
            thug_record.get(16600),
            Some(&Value::Sint32(5)),
            "the thug's field the port has no model of is the save's"
        );
        assert_eq!(creatures.len(), 1, "the port's creatures, one each");
        let Some(Value::List(_, placeables)) = crypt.get(AREA_PLACEABLES) else {
            panic!("no placeables");
        };
        let Some(Value::Struct(urn_record)) = placeables.iter().find(
            |v| matches!(v, Value::Struct(r) if r.get(OBJECT_ID) == Some(&Value::Sint32(50))),
        ) else {
            panic!("the urn is written");
        };
        assert_eq!(
            urn_record.get(16610),
            Some(&Value::String("unmodelled".into())),
            "the urn's field is the save's"
        );
        let Some(Value::Struct(chest_record)) = placeables.iter().find(
            |v| matches!(v, Value::Struct(r) if r.get(OBJECT_ID) == Some(&Value::Sint32(new_chest.0 as i32))),
        ) else {
            panic!("the new chest is written");
        };
        assert_eq!(
            chest_record.get(16610),
            None,
            "a placeable the save did not hold is the port's alone"
        );
    }

    /// An area creature's facing: the loaded one is kept, and a creature the area file gave none, or whose record holds the
    /// zeros an earlier port save wrote, is written with the identity rotation (pass 712: the original rewrote the zeros to
    /// it, 457 leaves in 6 of 14 saves; the real saves hold 3,256 identities and no zero).
    #[test]
    fn an_area_creature_never_holds_a_zero_facing() {
        let creature = |id: i32, facing: Option<[f32; 4]>| {
            let mut r = Record::new();
            r.set(crate::save_session::OBJECT_ID, Value::Sint32(id));
            r.set(TEMPLATE, Value::String("guard".into()));
            if let Some(q) = facing {
                r.set(L::ORIENTATION, Value::Quaternionf(q));
            }
            r
        };
        let turned = [0.0, 0.0, 0.707_106_95, 0.707_106_6];
        let mut loaded = Record::new();
        loaded.set(
            AREA_CREATURES,
            records_list(vec![creature(1, Some(turned)), creature(2, Some([0.0; 4]))]),
        );
        let mut fresh = Record::new();
        fresh.set(
            AREA_CREATURES,
            records_list(vec![
                creature(1, None),
                creature(2, None),
                creature(3, None),
            ]),
        );
        let out = over_loaded_objects(&loaded, fresh, None);
        let Some(Value::List(_, items)) = out.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        let facing = |i: usize| match &items[i] {
            Value::Struct(r) => r.get(L::ORIENTATION).cloned(),
            _ => None,
        };
        let identity = Some(Value::Quaternionf([0.0, 0.0, 0.0, 1.0]));
        // The port writes no facing: a loaded one stays, loaded zeros and none become the identity
        assert_eq!(facing(0), Some(Value::Quaternionf(turned)));
        assert_eq!(facing(1), identity);
        assert_eq!(facing(2), identity);
    }

    /// A creature list the save holds, one struct per record.
    fn records_list(records: Vec<Record>) -> Value {
        Value::List(
            aurora::gff4::FieldType::Struct,
            records.into_iter().map(Value::Struct).collect(),
        )
    }

    /// A creature's worn items as a save holds them (`EQUIPMENT_ITEMS`): one item of the template `item`.
    fn worn(item: &str) -> Value {
        let mut record = Record::new();
        record.set(TEMPLATE, Value::String(item.into()));
        records_list(vec![record])
    }

    /// A creature of an area the save held, as `save_session` reads it: the id and template, the rest empty.
    fn saved_creature(id: u32, template: &str) -> CreatureSave {
        CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id,
            template: template.into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [0.0, 0.0, 0.0],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: None,
            effects: Vec::new(),
            item_effects: Vec::new(),
            weapon_set: None,
            equipped: Vec::new(),
            gear_ids: Vec::new(),
            other_set: Vec::new(),
            item_state: Vec::new(),
            appearance: None,
            script: None,
            abilities: Default::default(),
        }
    }

    /// A creature the port makes from a `.utc` blueprint name keeps its loaded record. The save's template is
    /// `genlock_axe.utc` and the port's object is `genlock_axe` (the object drops the extension): the record is laid
    /// over the loaded one all the same, and it keeps the template string the save wrote.
    #[test]
    fn a_creature_named_with_a_utc_template_is_laid_over_its_loaded_record() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let crypt = area_named(&mut world, "crypt");
        let guard = creature_in(&mut world, crypt, "genlock_axe", [1.0, 2.0, 0.0]);
        world.saved_ids.insert(158_868, guard);
        // The guard wears the sword its save holds (the port's own copy, in slot 0)
        let sword = world
            .create_item(guard, "genlock_axe_sword", "", 1)
            .expect("the sword");
        world
            .rules
            .creatures
            .get_mut(&guard)
            .expect("the guard's record")
            .inventory
            .equip(sword, 0);
        let mut loaded_guard = Record::new();
        loaded_guard.set(OBJECT_ID, Value::Sint32(158_868));
        loaded_guard.set(TEMPLATE, Value::String("genlock_axe.utc".into()));
        loaded_guard.set(EQUIPMENT_ITEMS, worn("genlock_axe_sword"));
        let mut crypt_saved = saved_area("crypt", 3);
        crypt_saved.set(AREA_CREATURES, records_list(vec![loaded_guard]));
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![crypt_saved]));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let crypt = areas_of(&root).remove(0);
        let Some(Value::List(_, creatures)) = crypt.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        assert_eq!(creatures.len(), 1, "the guard, once");
        let Some(Value::Struct(record)) = creatures.first() else {
            panic!("the guard is not written");
        };
        assert_eq!(
            record.get(TEMPLATE),
            Some(&Value::String("genlock_axe.utc".into())),
            "the template string is the save's"
        );
        let Some(Value::List(_, gear)) = record.get(EQUIPMENT_ITEMS) else {
            panic!("the guard's gear is not written");
        };
        assert_eq!(gear.len(), 1, "the guard's sword, once");
        let Some(Value::Struct(item)) = gear.first() else {
            panic!("the sword is not written");
        };
        assert_eq!(
            item.get(TEMPLATE),
            Some(&Value::String("genlock_axe_sword".into())),
            "the worn item is the one the guard wears"
        );
    }

    /// An area the session did not enter has the save's own object ids, so its creatures match their loaded records by
    /// those ids as they are. Here the unentered creature's saved id is the port id of a creature of the current area:
    /// mapping it through the port's ids found no record, and the creature was written with no worn items (Slot_14's
    /// royal palace, saved ids 778 to 928, and the city gates' port ids in the same range).
    #[test]
    fn an_area_the_session_did_not_enter_is_matched_by_its_saved_ids() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let crypt = area_named(&mut world, "crypt");
        let thug = creature_in(&mut world, crypt, "cr_thug", [1.0, 2.0, 0.0]);
        world.saved_ids.insert(158_348, thug);
        let guard_id = thug.0;
        world.visited_areas.insert(
            "bdn120ar_royal_palace".into(),
            (Vec::new(), vec![saved_creature(guard_id, "bdn120cr_rica")]),
        );
        world
            .saved_keyed_areas
            .insert("bdn120ar_royal_palace".into());

        let mut loaded_thug = Record::new();
        loaded_thug.set(OBJECT_ID, Value::Sint32(158_348));
        loaded_thug.set(TEMPLATE, Value::String("cr_thug".into()));
        let mut loaded_guard = Record::new();
        loaded_guard.set(OBJECT_ID, Value::Sint32(guard_id as i32));
        loaded_guard.set(TEMPLATE, Value::String("bdn120cr_rica".into()));
        loaded_guard.set(EQUIPMENT_ITEMS, worn("bdn120ar_rica_sword"));
        let mut crypt_saved = saved_area("crypt", 3);
        crypt_saved.set(AREA_CREATURES, records_list(vec![loaded_thug]));
        let mut palace_saved = saved_area("bdn120ar_royal_palace", 4);
        palace_saved.set(AREA_CREATURES, records_list(vec![loaded_guard]));
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![crypt_saved, palace_saved]));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let palace = areas_of(&root)
            .into_iter()
            .find(|a| tag_of(a) == Some("bdn120ar_royal_palace"))
            .expect("the palace is kept");
        let Some(Value::List(_, creatures)) = palace.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        let Some(Value::Struct(record)) = creatures.first() else {
            panic!("the guard is not written");
        };
        assert_eq!(
            record.get(OBJECT_ID),
            Some(&Value::Sint32(guard_id as i32)),
            "the guard keeps its saved id"
        );
        assert_eq!(
            record.get(EQUIPMENT_ITEMS),
            Some(&worn("bdn120ar_rica_sword")),
            "the guard's worn items are the save's"
        );
    }

    /// The gear an area creature holds when the save is written is the gear it holds in play (pass 459): an item it wore
    /// when the save was loaded and no longer wears is not written, and an item it wears now is, with its object id. The
    /// loaded item of the same template and place keeps its other fields.
    #[test]
    fn an_area_creatures_changed_gear_is_written() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let crypt = area_named(&mut world, "crypt");
        let guard = creature_in(&mut world, crypt, "genlock_axe", [1.0, 2.0, 0.0]);
        world.saved_ids.insert(158_868, guard);
        // In play the guard took off its sword (the sword is carried, not worn) and put on a shield (slot 1)
        world.create_item(guard, "genlock_axe_sword", "", 1);
        let shield = world
            .create_item(guard, "genlock_shield", "", 1)
            .expect("the shield");
        world
            .rules
            .creatures
            .get_mut(&guard)
            .expect("the guard's record")
            .inventory
            .equip(shield, 1);

        let mut loaded_guard = Record::new();
        loaded_guard.set(OBJECT_ID, Value::Sint32(158_868));
        loaded_guard.set(TEMPLATE, Value::String("genlock_axe.utc".into()));
        loaded_guard.set(EQUIPMENT_ACTIVE_SET, Value::Uint32(0));
        loaded_guard.set(EQUIPMENT_ITEMS, worn("genlock_axe_sword"));
        let mut crypt_saved = saved_area("crypt", 3);
        crypt_saved.set(AREA_CREATURES, records_list(vec![loaded_guard]));
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![crypt_saved]));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let crypt = areas_of(&root).remove(0);
        let Some(Value::List(_, creatures)) = crypt.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        let Some(Value::Struct(record)) = creatures.first() else {
            panic!("the guard is not written");
        };
        let Some(Value::List(_, gear)) = record.get(EQUIPMENT_ITEMS) else {
            panic!("the guard's gear is not written");
        };
        let templates: Vec<String> = gear
            .iter()
            .filter_map(|item| match item {
                Value::Struct(item) => match item.get(TEMPLATE) {
                    Some(Value::String(template)) => Some(template.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            templates,
            ["genlock_shield".to_string()],
            "the guard wears the shield now, and the sword it took off is not written"
        );
        let Some(Value::Struct(shield)) = gear.first() else {
            panic!("no shield");
        };
        assert_eq!(
            shield.get(L::POSITION),
            Some(&Value::Vector3f([1.0, 0.0, 0.0])),
            "the shield is in its slot, set 0"
        );
        assert_eq!(
            record.get(EQUIPMENT_ACTIVE_SET),
            Some(&Value::Uint32(0)),
            "the weapon set in use is written"
        );
    }

    /// A creature the session made at run time has no saved id, so it has no loaded record, even where its port id is
    /// the saved id of one: the id spaces overlap, and the port's number is not the save's.
    #[test]
    fn a_creature_the_session_made_is_not_laid_over_a_loaded_record_of_its_number() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let crypt = area_named(&mut world, "crypt");
        let made = creature_in(&mut world, crypt, "cr_thug", [1.0, 2.0, 0.0]);
        let mut loaded_thug = Record::new();
        loaded_thug.set(OBJECT_ID, Value::Sint32(made.0 as i32));
        loaded_thug.set(TEMPLATE, Value::String("cr_thug".into()));
        loaded_thug.set(EQUIPMENT_ITEMS, worn("cr_thug_sword"));
        let mut crypt_saved = saved_area("crypt", 3);
        crypt_saved.set(AREA_CREATURES, records_list(vec![loaded_thug]));
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![crypt_saved]));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let crypt = areas_of(&root).remove(0);
        let Some(Value::List(_, creatures)) = crypt.get(AREA_CREATURES) else {
            panic!("no creatures");
        };
        let Some(Value::Struct(record)) = creatures.first() else {
            panic!("the creature is not written");
        };
        assert_eq!(
            record.get(EQUIPMENT_ITEMS),
            Some(&Value::List(aurora::gff4::FieldType::Struct, Vec::new())),
            "the made creature wears nothing, and the save's worn item is not kept"
        );
    }

    /// The campaign's journal (16504), the story so far (16008) and the world database (16500) are kept by the next save:
    /// the port writes none of them.
    #[test]
    fn the_journal_story_so_far_and_world_database_are_kept_by_the_next_save() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let mut journal = Record::new();
        journal.set(16505, Value::String("clipt_main".into()));
        let mut campaign = Record::new();
        campaign.set(L::SAVEGAME_JOURNAL, Value::Struct(journal.clone()));
        let mut tree = Record::new();
        tree.set(L::SAVEGAME_CAMPAIGN, Value::Struct(campaign));
        tree.set(L::SAVEGAME_STORYSOFAR, Value::Sint32(42));
        let mut db = Record::new();
        db.set(16501, Value::Sint32(7));
        tree.set(L::SAVEGAME_WORLDDATABASE, Value::Struct(db.clone()));
        world.loaded.tree = Some(tree);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        assert_eq!(
            campaign.get(L::SAVEGAME_JOURNAL),
            Some(&Value::Struct(journal))
        );
        assert_eq!(root.get(L::SAVEGAME_STORYSOFAR), Some(&Value::Sint32(42)));
        assert_eq!(
            root.get(L::SAVEGAME_WORLDDATABASE),
            Some(&Value::Struct(db))
        );
    }

    /// A new game's save writes its quests into the journal lists (the original rebuilds nothing from the flags): a
    /// started quest in the active list, an ended one in the complete list, each with its title and text references.
    #[test]
    fn a_new_games_save_writes_its_quests_into_the_journal() {
        use crate::plot::{Plot, PlotEntry, PlotFlag, TalkText};
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let flag = |id: i64, strref: u32, ends_plot: bool| PlotFlag {
            id,
            journal: TalkText {
                strref,
                text: "step".into(),
            },
            ends_plot,
            ..Default::default()
        };
        let quest = |resref: &str, guid: &str, flags: Vec<PlotFlag>| PlotEntry {
            resref: resref.into(),
            guid: guid.into(),
            parent_plot: "plt_group".into(),
            name: TalkText {
                strref: 77,
                text: "title".into(),
            },
            flags,
            ..Default::default()
        };
        let plot = Plot {
            entries: vec![
                quest("plt_a", "GA", vec![flag(1, 500, false)]),
                quest("plt_b", "GB", vec![flag(1, 600, true)]),
                quest("plt_c", "GC", vec![flag(1, 700, false)]),
            ],
        };
        world.script.plots.register(&plot);
        world.plot_flags_mut().set("GA", 1, true);
        world.plot_flags_mut().set("GB", 1, true);
        world.journal_at_load = Some((std::sync::Arc::new(vec![plot]), Default::default()));

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        let Some(Value::Struct(journal)) = campaign.get(L::SAVEGAME_JOURNAL) else {
            panic!("no journal");
        };
        let resrefs = |label: u32| match journal.get(label) {
            Some(Value::List(_, items)) => items
                .iter()
                .map(|v| match v {
                    Value::Struct(r) => match r.get(16510) {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    },
                    _ => String::new(),
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        };
        assert_eq!(resrefs(16505), ["plt_a"], "the started quest");
        assert_eq!(resrefs(16506), ["plt_b"], "the ended quest");
        let Some(Value::List(_, active)) = journal.get(16505) else {
            panic!("no active list");
        };
        let Value::Struct(entry) = &active[0] else {
            panic!("not a struct");
        };
        assert_eq!(entry.get(16507), Some(&Value::TlkString(77, String::new())));
        assert_eq!(
            entry.get(16508),
            Some(&Value::TlkString(500, String::new()))
        );
        assert_eq!(entry.get(16524), Some(&Value::String("".into())));
        assert_eq!(entry.get(16509), Some(&Value::String("plt_group".into())));
    }

    /// The world database's group 0 `LastID` is raised to the highest object id the tree holds (a load of a save with ids
    /// above it faulted in the original, pass 720), never lowered, and the other groups and the ids of the other groups are
    /// left alone.
    #[test]
    fn the_world_databases_last_id_is_at_least_the_highest_object_id() {
        let group = |g: u32, last: u32| {
            let mut r = Record::new();
            r.set(WORLD_DB_GROUP, Value::Uint32(g));
            r.set(WORLD_DB_LAST_ID, Value::Uint32(last));
            Value::Struct(r)
        };
        let object = |id: u32| {
            let mut r = Record::new();
            r.set(crate::save_session::OBJECT_ID, Value::Uint32(id));
            Value::Struct(r)
        };
        let tree = |last: u32, ids: &[u32]| {
            let mut root = Record::new();
            root.set(
                L::SAVEGAME_WORLDDATABASE,
                Value::List(
                    aurora::gff4::FieldType::Struct,
                    vec![group(1, 0x3FFF_FFFF), group(0, last), group(2, 0x7FFF_FFFF)],
                ),
            );
            root.set(
                L::SAVEGAME_AREALIST,
                Value::List(
                    aurora::gff4::FieldType::Struct,
                    ids.iter().map(|&i| object(i)).collect(),
                ),
            );
            raise_world_db_last_id(&mut root);
            let Some(Value::List(_, groups)) = root.get(L::SAVEGAME_WORLDDATABASE) else {
                panic!("no world database");
            };
            groups
                .iter()
                .map(|g| match g {
                    Value::Struct(r) => match r.get(WORLD_DB_LAST_ID) {
                        Some(Value::Uint32(v)) => *v,
                        other => panic!("{other:?}"),
                    },
                    other => panic!("{other:?}"),
                })
                .collect::<Vec<_>>()
        };
        // 934's case: the donor's 67252 under ids up to 69180
        assert_eq!(
            tree(67252, &[68137, 69180, 758]),
            [0x3FFF_FFFF, 69180, 0x7FFF_FFFF]
        );
        // a value at or above the highest id stays
        assert_eq!(tree(70000, &[69180])[1], 70000);
        // an id of a higher group does not count
        assert_eq!(tree(10, &[5, 0x8000_0001])[1], 10);
        // the file's last step: a port id (0x3F000010) is numbered after the largest saved one, and the value follows it
        let mut root = Record::new();
        root.set(
            L::SAVEGAME_WORLDDATABASE,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    group(1, 0x3FFF_FFFF),
                    group(0, 67252),
                    group(2, 0x7FFF_FFFF),
                ],
            ),
        );
        root.set(
            L::SAVEGAME_AREALIST,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![object(68842), object(0x3F00_0010), object(0x3F00_0011)],
            ),
        );
        let out = compact_ids(&root);
        let Some(Value::List(_, groups)) = out.get(L::SAVEGAME_WORLDDATABASE) else {
            panic!("no world database");
        };
        let Value::Struct(g0) = &groups[1] else {
            panic!("no group 0");
        };
        assert_eq!(g0.get(WORLD_DB_LAST_ID), Some(&Value::Uint32(68844)));
    }

    #[test]
    #[ignore = "needs DAO_PATH (the install)"]
    fn a_new_areas_exploration_map_has_the_originals_exact_size() {
        let dir = std::env::var_os("DAO_PATH").expect("set DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&dir)).unwrap();
        let mut world = World::new(std::sync::Arc::new(rm));
        for (name, size) in [
            ("den280ar_smithy", 6),
            ("bdn110ar_proving", 141),
            ("bdn200ar_ruined_taig", 822),
        ] {
            let are = world.blueprint(name, "are", b"ARE ").unwrap();
            let layout = are.top().get_string("Layout").unwrap().unwrap();
            let mut area = crate::area::load_environment(&world.resources, &layout).unwrap();
            area.resref = name.into();
            world.enter_exploration_map(&area);
            assert_eq!(world.exploration[name].bytes(), vec![0; size]);
        }
    }

    /// An effect in a creature's list that has no id gets one above the highest the tree holds, and the counter follows.
    #[test]
    fn an_effect_with_no_id_is_numbered_above_the_highest() {
        let effect = |id: i32| {
            let mut r = Record::new();
            r.set(crate::save_effects::EFFECT_ID, Value::Sint32(id));
            Value::Struct(r)
        };
        let mut creature = Record::new();
        creature.set(
            crate::save_effects::EFFECT_LIST,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![effect(40), effect(0), effect(0)],
            ),
        );
        let mut game = Record::new();
        game.set(EFFECT_STARTING_ID, Value::Sint32(0));
        let mut root = Record::new();
        root.set(crate::save_events::GAME_STATE, Value::Struct(game));
        root.set(L::SAVEGAME_AREALIST, Value::Struct(creature));
        number_unnumbered_effects(&mut root);
        raise_effect_starting_id(&mut root);
        let Some(Value::Struct(creature)) = root.get(L::SAVEGAME_AREALIST) else {
            panic!("no creature");
        };
        let Some(Value::List(_, list)) = creature.get(crate::save_effects::EFFECT_LIST) else {
            panic!("no list");
        };
        let ids: Vec<_> = list
            .iter()
            .map(|e| match e {
                Value::Struct(r) => r.get(crate::save_effects::EFFECT_ID).cloned(),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            [
                Some(Value::Sint32(40)),
                Some(Value::Sint32(41)),
                Some(Value::Sint32(42))
            ]
        );
        let Some(Value::Struct(game)) = root.get(crate::save_events::GAME_STATE) else {
            panic!("no game state");
        };
        assert_eq!(game.get(EFFECT_STARTING_ID), Some(&Value::Sint32(43)));
    }

    /// `SavegameEffectStartingID` is raised to one above the highest effect id the tree holds, never lowered, and a tree
    /// with no game state record is left alone (pass 726).
    #[test]
    fn the_effect_starting_id_is_above_the_highest_effect_id() {
        let effect = |id: i32| {
            let mut r = Record::new();
            r.set(crate::save_effects::EFFECT_ID, Value::Sint32(id));
            Value::Struct(r)
        };
        let tree = |start: i32, ids: &[i32]| {
            let mut game = Record::new();
            game.set(EFFECT_STARTING_ID, Value::Sint32(start));
            let mut creature = Record::new();
            creature.set(
                crate::save_effects::EFFECT_LIST,
                Value::List(
                    aurora::gff4::FieldType::Struct,
                    ids.iter().map(|&i| effect(i)).collect(),
                ),
            );
            let mut root = Record::new();
            root.set(crate::save_events::GAME_STATE, Value::Struct(game));
            root.set(L::SAVEGAME_AREALIST, Value::Struct(creature));
            raise_effect_starting_id(&mut root);
            let Some(Value::Struct(game)) = root.get(crate::save_events::GAME_STATE) else {
                panic!("no game state");
            };
            game.get(EFFECT_STARTING_ID).cloned()
        };
        // 933's case: 132853 under effect ids up to 132934
        assert_eq!(tree(132853, &[132934, 132000]), Some(Value::Sint32(132935)));
        // a value above the highest id stays; an equal one is moved past it (real saves hold 1 to 514 above)
        assert_eq!(tree(55161, &[54643]), Some(Value::Sint32(55161)));
        assert_eq!(tree(5, &[5]), Some(Value::Sint32(6)));
        // a new game's 0 with no effect stays 0
        assert_eq!(tree(0, &[]), Some(Value::Sint32(0)));
        // no game state record: nothing is added
        let mut root = Record::new();
        root.set(L::SAVEGAME_AREALIST, Value::Struct(Record::new()));
        raise_effect_starting_id(&mut root);
        assert!(root.get(crate::save_events::GAME_STATE).is_none());
    }

    /// A trigger record the port writes new is written with the trigger template, not the schema template holding most of its
    /// fields (a store's, pass 726), whether the save held other triggers or none, and as the identity rotation, not the zero
    /// quaternion (the original wrote the identity over them).
    #[test]
    fn a_new_trigger_takes_the_trigger_template_and_a_facing() {
        use crate::save_session::{set_area_triggers, trigger_list, TriggerSave, AREA_TRIGGERS};

        let trigger = |template: &str| TriggerSave {
            template: template.into(),
            tag: String::new(),
            position: [1.0, 2.0, 3.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            geometry: Vec::new(),
            active: 1,
            variables: Vec::new(),
        };
        let triggers = |area: &Record| -> Vec<Record> {
            match area.get(AREA_TRIGGERS) {
                Some(Value::Struct(table)) => table
                    .fields()
                    .iter()
                    .filter_map(|(_, v)| match v {
                        Value::Struct(t) => Some(t.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };
        let mut entry = Record::new();
        entry.set(L::TAG, Value::String("arl170ar_general_store".into()));
        set_area_triggers(&mut entry, &[trigger("a"), trigger("b")]);
        assert!(triggers(&entry).iter().all(|t| t.tag() == 0));
        // an area the save did not hold, with or without loaded areas
        let mut loaded = Record::new();
        loaded.set(L::TAG, Value::String("lot100ar_village".into()));
        for loaded in [vec![], vec![loaded]] {
            let out = over_loaded_area(
                &loaded,
                "arl170ar_general_store",
                entry.clone(),
                None,
                &Default::default(),
            );
            let written = triggers(&out);
            assert_eq!(written.len(), 2);
            assert_eq!(trigger_list(&out).len(), 2);
            for t in &written {
                assert_eq!(t.tag(), TRIGGER_TEMPLATE_TAG);
                assert_eq!(
                    t.get(L::ORIENTATION),
                    Some(&Value::Quaternionf([0.0, 0.0, 0.0, 1.0]))
                );
            }
        }
        // an area the save held, whose loaded record has no such trigger
        let mut base = Record::new();
        base.set(L::TAG, Value::String("arl170ar_general_store".into()));
        let out = over_loaded_area(
            &[base],
            "arl170ar_general_store",
            entry,
            None,
            &Default::default(),
        );
        assert!(triggers(&out)
            .iter()
            .all(|t| t.tag() == TRIGGER_TEMPLATE_TAG));
    }

    /// The world map keeps the maps and pins the port writes no entry for: the other map, and the pin the save held that
    /// the port's primary map does not list. The pin the port has (Lothering) takes the port's state.
    #[test]
    fn the_world_map_keeps_the_maps_and_pins_the_port_does_not_write() {
        use crate::world::test_world;
        use crate::world_map::{Pin, WorldMapDef, STATE_ACTIVE, STATE_DESTROYED};

        let pin = |tag: &str, state: i32| {
            let mut p = Record::new();
            p.set(L::SAVEGAME_WORLDMAP_PIN_TAG, Value::String(tag.into()));
            p.set(L::SAVEGAME_WORLDMAP_PIN_STATE, Value::Sint32(state));
            Value::Struct(p)
        };
        let map = |name: &str, pins: Vec<Value>| {
            let mut m = Record::new();
            m.set(L::SAVEGAME_WORLDMAP_MAP_NAME, Value::String(name.into()));
            m.set(
                L::SAVEGAME_WORLDMAP_PINS,
                Value::List(aurora::gff4::FieldType::Struct, pins),
            );
            Value::Struct(m)
        };
        let mut world_map = Record::new();
        world_map.set(
            L::SAVEGAME_WORLDMAP_MAPS,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    map("denerim_climax", vec![pin("den_gate", 2)]),
                    map(
                        "wide_open_world",
                        vec![pin("wml_wow_lothering", STATE_ACTIVE), pin("wml_kept", 3)],
                    ),
                ],
            ),
        );
        let mut campaign = Record::new();
        campaign.set(L::SAVEGAME_WORLDMAP, Value::Struct(world_map));
        let mut tree = Record::new();
        tree.set(L::SAVEGAME_CAMPAIGN, Value::Struct(campaign));

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.loaded.tree = Some(tree);
        world.script.ui.world_map.primary = Some(WorldMapDef {
            name: "wide_open_world".into(),
            routes: Vec::new(),
            id: 0,
            pins: vec![Pin {
                index: 0,
                tag: "wml_wow_lothering".into(),
                state: STATE_DESTROYED,
                ..Pin::default()
            }],
        });

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        let Some(Value::Struct(world_map)) = campaign.get(L::SAVEGAME_WORLDMAP) else {
            panic!("no world map");
        };
        let Some(Value::List(_, maps)) = world_map.get(L::SAVEGAME_WORLDMAP_MAPS) else {
            panic!("no maps");
        };
        assert_eq!(maps.len(), 2, "the other map is kept");
        assert_eq!(maps[0], map("denerim_climax", vec![pin("den_gate", 2)]));
        let Value::Struct(wide) = &maps[1] else {
            panic!("the wide open world is a record");
        };
        let Some(Value::List(_, pins)) = wide.get(L::SAVEGAME_WORLDMAP_PINS) else {
            panic!("no pins");
        };
        // The port's pin takes its state (and writes its extras), the save's other pin is kept as it was
        let Value::Struct(first) = &pins[0] else {
            panic!("a pin is a record");
        };
        assert_eq!(
            first.get(L::SAVEGAME_WORLDMAP_PIN_STATE),
            Some(&Value::Sint32(STATE_DESTROYED))
        );
        assert_eq!(&pins[1], &pin("wml_kept", 3));
    }

    /// A property table row for a test world (the depletable stats need theirs).
    fn property(
        id: i32,
        kind: crate::rules::tables::PropertyKind,
    ) -> crate::rules::tables::PropertyDef {
        crate::rules::tables::PropertyDef {
            id,
            label: String::new(),
            kind,
            min: 0.0,
            max: 9999.0,
            engine_link: 0,
        }
    }

    /// The world clock (16700: the day 16701 and the time of day 16702) runs on from the save's: Slot_1 holds day 450332
    /// and time 4394228, and a save two seconds of play later holds 4396228. The queue's due times are on it (the
    /// original's Slot_14 queue is due on its timer's day). Before pass 482 the timer was written back as loaded and the
    /// queue on the port's session clock, day 0.
    #[test]
    fn the_world_clock_runs_on_from_the_loaded_one() {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.loaded.tree = Some(Record::new());
        world.world_timer_base = Some((450_332 * DAY_MS as i64 + 4_394_228, world.clock.now()));
        world.clock.advance(2.0);

        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(game_state)) = root.get(crate::save_events::GAME_STATE) else {
            panic!("no game state");
        };
        let mut timer = Record::new();
        timer.set(16701, Value::Uint32(450_332));
        timer.set(16702, Value::Uint32(4_396_228));
        assert_eq!(game_state.get(16700), Some(&Value::Struct(timer)));
    }

    /// The campaign's creature time before decay (16499) and plot actions switch (16841, in 16840) are the scripts' when the
    /// session set them, and the loaded ones when it did not (120000 and 1 in Slot_1). The CIF entry area list (17100) is the
    /// loaded one: the port holds none. Before, the save wrote 0, 0 and "" for them.
    #[test]
    fn the_decay_time_and_the_plot_actions_switch_are_the_scripts_or_the_loaded() {
        use crate::game_state::GLOBAL;
        use crate::world::test_world;

        let mut actions = Record::new();
        actions.set(16841, Value::Sint32(1));
        let mut campaign = Record::new();
        campaign.set(16499, Value::Uint32(120_000));
        campaign.set(16840, Value::Struct(actions.clone()));
        campaign.set(17100, Value::String("pre04al_kings_camp_night".into()));
        let mut tree = Record::new();
        tree.set(L::SAVEGAME_CAMPAIGN, Value::Struct(campaign));
        let loaded_world = || {
            let mut world = test_world();
            let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
            world.set_hero_for_tests(hero);
            world.loaded.tree = Some(tree.clone());
            world
        };

        let root = loaded_world()
            .snapshot(Clock { seconds: 0 })
            .expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        assert_eq!(campaign.get(16499), Some(&Value::Uint32(120_000)));
        assert_eq!(campaign.get(16840), Some(&Value::Struct(actions)));
        assert_eq!(
            campaign.get(17100),
            Some(&Value::String("pre04al_kings_camp_night".into()))
        );

        let mut scripted = loaded_world();
        scripted.script.ui.creatures_max_decay = Some(60_000);
        scripted.game.set_int(GLOBAL, "PlotActionsEnabled", 0);
        let root = scripted.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let Some(Value::Struct(campaign)) = root.get(L::SAVEGAME_CAMPAIGN) else {
            panic!("no campaign");
        };
        assert_eq!(campaign.get(16499), Some(&Value::Sint32(60_000)));
        let Some(Value::Struct(actions)) = campaign.get(16840) else {
            panic!("no plot actions");
        };
        assert_eq!(actions.get(16841), Some(&Value::Uint16(0)));
    }

    /// A creature's mana (stat 8) keeps the save's current when the port derives it (no current stored: the maximum). A
    /// current the session stored is the port's. Slot_1's den510cr_assassin_1 holds 182.5 (its base is what the port has).
    #[test]
    fn a_creatures_mana_current_is_the_saves_unless_the_session_stored_one() {
        use crate::rules::tables::{PropertyKind, MANA_STAMINA};

        let saved_entry = |current: f32| {
            let mut entry = Record::new();
            entry.set(
                L::SAVEGAME_STATPROPERTY_INDEX,
                Value::Uint16(MANA_STAMINA as u16),
            );
            entry.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(200.0));
            entry.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(current));
            Value::Struct(entry)
        };
        let mut sheet = Record::new();
        sheet.set(
            L::SAVEGAME_STATLIST,
            Value::List(aurora::gff4::FieldType::Struct, vec![saved_entry(182.5)]),
        );
        let mut loaded = Record::new();
        loaded.set(OBJECT_ID, Value::Sint32(158_348));
        loaded.set(TEMPLATE, Value::String("den510cr_assassin_1".into()));
        loaded.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        let mut area = saved_area("den510ar", 3);
        area.set(
            AREA_CREATURES,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(loaded)]),
        );
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![area]));

        // The creature the port derives its mana for: no stored current
        let mut derived = test_world_with_area("den510ar");
        let area = area_here(&derived);
        let assassin = creature_in(&mut derived, area, "den510cr_assassin_1", [0.0; 3]);
        derived.saved_ids.insert(158_348, assassin);
        derived.rules.tables.properties.insert(
            MANA_STAMINA,
            property(MANA_STAMINA, PropertyKind::Depletable),
        );
        derived.rules.set_base(assassin, MANA_STAMINA, 200.0);
        derived.loaded.tree = Some(tree.clone());
        let root = derived.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            mana_current_of(&root, 158_348),
            Some(182.5),
            "the save's current"
        );

        // The same creature, with a current the session stored
        let mut stored = test_world_with_area("den510ar");
        let area = area_here(&stored);
        let assassin = creature_in(&mut stored, area, "den510cr_assassin_1", [0.0; 3]);
        stored.saved_ids.insert(158_348, assassin);
        stored.rules.tables.properties.insert(
            MANA_STAMINA,
            property(MANA_STAMINA, PropertyKind::Depletable),
        );
        stored.rules.set_base(assassin, MANA_STAMINA, 200.0);
        stored.rules.set_current(assassin, MANA_STAMINA, 40.0);
        stored.loaded.tree = Some(tree);
        let root = stored.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            mana_current_of(&root, 158_348),
            Some(40.0),
            "the session's current"
        );
    }

    /// A world with the hero and an area of the resref `resref` made the current one.
    fn test_world_with_area(resref: &str) -> World {
        use crate::world::test_world;

        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        area_named(&mut world, resref);
        world
    }

    /// The current area of a test world (see `test_world_with_area`).
    fn area_here(world: &World) -> ObjectId {
        world.current_area.expect("the area")
    }

    /// The current of mana (stat 8) of the creature `id` in the area list of a snapshot.
    /// The mana current of the creature written under `id` (the save's id when the save gave it to the port).
    fn mana_current_of(root: &Record, id: u32) -> Option<f32> {
        let area = areas_of(root).into_iter().next()?;
        let Some(Value::List(_, creatures)) = area.get(AREA_CREATURES) else {
            return None;
        };
        let Some(Value::Struct(creature)) = creatures
            .iter()
            .find(|v| matches!(v, Value::Struct(r) if r.get(OBJECT_ID) == Some(&Value::Sint32(id as i32))))
        else {
            return None;
        };
        let Some(Value::Struct(sheet)) = creature.get(L::SAVEGAME_CREATURE_STATS) else {
            return None;
        };
        let Some(Value::List(_, entries)) = sheet.get(L::SAVEGAME_STATLIST) else {
            return None;
        };
        entries.iter().find_map(|v| match v {
            Value::Struct(e)
                if e.get(L::SAVEGAME_STATPROPERTY_INDEX) == Some(&Value::Uint16(8)) =>
            {
                match e.get(L::SAVEGAME_STATPROPERTY_CURRENT) {
                    Some(Value::Float32(current)) => Some(*current),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    /// A creature's race and rank are its blueprint's (`CreatureRules`): Slot_1's hurlock is race 7, rank 2. A creature the
    /// port has no record of keeps the loaded ones. Before, the save wrote 0 and 0.
    #[test]
    fn a_creatures_race_and_rank_are_the_blueprints_or_the_loaded() {
        use crate::save_session::{CREATURE_RACE, CREATURE_RANK};

        let mut loaded = Record::new();
        loaded.set(OBJECT_ID, Value::Sint32(158_348));
        loaded.set(TEMPLATE, Value::String("hurlock".into()));
        loaded.set(CREATURE_RACE, Value::Sint32(7));
        loaded.set(CREATURE_RANK, Value::Sint32(2));
        let mut area = saved_area("crypt", 3);
        area.set(
            AREA_CREATURES,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(loaded)]),
        );
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![area]));
        let race_and_rank = |root: &Record| {
            let area = areas_of(root).into_iter().next().expect("the area");
            let Some(Value::List(_, creatures)) = area.get(AREA_CREATURES) else {
                panic!("no creatures");
            };
            let Some(Value::Struct(c)) = creatures.first() else {
                panic!("no creature");
            };
            (c.get(CREATURE_RACE).cloned(), c.get(CREATURE_RANK).cloned())
        };

        // The port's record of the creature: the blueprint's race and rank
        let mut world = test_world_with_area("crypt");
        let area = area_here(&world);
        let hurlock = creature_in(&mut world, area, "hurlock", [0.0; 3]);
        world.saved_ids.insert(158_348, hurlock);
        world.rules.creatures.entry(hurlock).or_default().race = 7;
        world.rules.creatures.entry(hurlock).or_default().rank = 2;
        world.loaded.tree = Some(tree.clone());
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            race_and_rank(&root),
            (Some(Value::Sint32(7)), Some(Value::Sint32(2)))
        );

        // A creature with no record of its own in the port: the loaded values
        let mut world = test_world_with_area("crypt");
        let area = area_here(&world);
        let hurlock = creature_in(&mut world, area, "hurlock", [0.0; 3]);
        world.saved_ids.insert(158_348, hurlock);
        world.loaded.tree = Some(tree);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            race_and_rank(&root),
            (Some(Value::Sint32(7)), Some(Value::Sint32(2)))
        );
    }

    /// Keep the loaded health when the world has neither a UTP nor a script-set value.
    #[test]
    fn missing_placeable_health_preserves_the_loaded_value() {
        use crate::save_session::{OBJECT_HEALTH, PLACEABLE_USEABLE};

        let mut loaded = Record::new();
        loaded.set(OBJECT_ID, Value::Sint32(50));
        loaded.set(TEMPLATE, Value::String("urn".into()));
        loaded.set(OBJECT_HEALTH, Value::Sint32(969));
        let mut area = saved_area("crypt", 3);
        area.set(
            AREA_PLACEABLES,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(loaded)]),
        );
        let mut tree = Record::new();
        tree.set(AREA_LIST, area_list(vec![area]));

        let mut world = test_world_with_area("crypt");
        let area = area_here(&world);
        let urn = placeable(&mut world, area, "urn", [0.0; 3]);
        world.saved_ids.insert(50, urn);
        world.loaded.tree = Some(tree);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let area = areas_of(&root).into_iter().next().expect("the area");
        let Some(Value::List(_, placeables)) = area.get(AREA_PLACEABLES) else {
            panic!("no placeables");
        };
        let Some(Value::Struct(urn_record)) = placeables.first() else {
            panic!("no placeable");
        };
        assert_eq!(urn_record.get(OBJECT_HEALTH), Some(&Value::Sint32(969)));
        assert_eq!(
            urn_record.get(PLACEABLE_USEABLE),
            Some(&Value::Sint32(1)),
            "the port's usable flag"
        );
    }

    #[test]
    fn scripted_placeable_health_maximum_and_facing_survive_reload() {
        use crate::save_session::restore_from_tree;
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;

        let setup = || {
            let mut world = test_world_with_area("encounter");
            let area = area_here(&world);
            let exit = placeable(&mut world, area, "exit", [2.0, 1.0, 0.0]);
            (world, exit)
        };
        let orientation = [0.0, 0.0, -0.7071067, 0.7071068];
        let read = |world: &mut World, id: ObjectId| {
            let mut host = DaHost::dao(world);
            ["GetHealth", "Deprecated_GetMaxHealth"]
                .map(|name| invoke(&mut host, name, vec![Variable::Object(id)]))
        };
        let (mut game, exit) = setup();
        game.object_mut(exit).unwrap().orientation = orientation;
        let mut host = DaHost::dao(&mut game);
        for (name, value) in [("SetMaxHealth", 17), ("SetPlaceableHealth", 7)] {
            invoke(
                &mut host,
                name,
                vec![Variable::Object(exit), Variable::Int(value)],
            );
        }
        let expected = [Variable::Int(7), Variable::Int(17)];
        assert_eq!(read(&mut game, exit), expected);

        let save = game.snapshot(Clock { seconds: 0 }).unwrap();
        let restore = restore_from_tree(&save).unwrap();
        let (mut loaded, exit) = setup();
        loaded
            .apply_restore(loaded.hero().unwrap(), &restore)
            .unwrap();
        assert_eq!(read(&mut loaded, exit), expected);
        assert_eq!(loaded.object(exit).unwrap().orientation, orientation);
        let mut host = DaHost::dao(&mut loaded);
        invoke(
            &mut host,
            "SetPlaceableHealth",
            vec![Variable::Object(exit), Variable::Int(0)],
        );
        invoke(
            &mut host,
            "SetPlot",
            vec![Variable::Object(exit), Variable::Int(1)],
        );
        invoke(
            &mut host,
            "SetTeamId",
            vec![Variable::Object(exit), Variable::Int(9)],
        );
        let save = loaded.snapshot(Clock { seconds: 0 }).unwrap();
        let restore = restore_from_tree(&save).unwrap();
        let (mut final_world, exit) = setup();
        final_world
            .apply_restore(final_world.hero().unwrap(), &restore)
            .unwrap();
        assert_eq!(
            read(&mut final_world, exit),
            [Variable::Int(0), Variable::Int(17)]
        );
        let object = final_world.object(exit).unwrap();
        assert_eq!(object.team, Some(9));
        assert_eq!(object.overrides.plot, Some(true));
    }

    /// An effect's float array keeps the save's values beyond the ones the port writes: an item's bonus is written with
    /// its first float only, and Slot_1's Loghain holds [2.0, 1.0] (an eff1012 with the int 53).
    #[test]
    fn an_effects_second_float_is_the_saves_when_the_port_writes_one() {
        let params = |ints: Vec<i32>, floats: Vec<f32>| {
            let mut p = Record::new();
            p.set(
                crate::save_effects::PARAM_INTS,
                Value::List(
                    aurora::gff4::FieldType::Sint32,
                    ints.into_iter().map(Value::Sint32).collect(),
                ),
            );
            p.set(
                crate::save_effects::PARAM_FLOATS,
                Value::List(
                    aurora::gff4::FieldType::Float32,
                    floats.into_iter().map(Value::Float32).collect(),
                ),
            );
            let mut e = Record::new();
            e.set(crate::save_effects::EFFECT_PARAMS, Value::Struct(p));
            e
        };
        let loaded = params(vec![53, 0], vec![2.0, 1.0]);
        let fresh = params(vec![53], vec![2.0]);
        let merged = over_base(Some(&loaded), fresh, &[]);
        let Some(Value::Struct(p)) = merged.get(crate::save_effects::EFFECT_PARAMS) else {
            panic!("no params");
        };
        assert_eq!(
            p.get(crate::save_effects::PARAM_FLOATS),
            Some(&Value::List(
                aurora::gff4::FieldType::Float32,
                vec![Value::Float32(2.0), Value::Float32(1.0)]
            ))
        );
        assert_eq!(
            p.get(crate::save_effects::PARAM_INTS),
            Some(&Value::List(
                aurora::gff4::FieldType::Sint32,
                vec![Value::Sint32(53), Value::Sint32(0)]
            ))
        );
    }

    /// The `(name, int value)` entries of a record's script variable table (17000, 17001, 17003).
    fn int_locals_of(record: &Record) -> Vec<(String, i32)> {
        let Some(Value::Generic(table)) = record.get(SCRIPT_VARS) else {
            return Vec::new();
        };
        table
            .fields()
            .iter()
            .filter_map(|(_, entry)| {
                let Value::Struct(e) = entry else {
                    return None;
                };
                match (e.get(17001), e.get(17003)) {
                    (Some(Value::String(name)), Some(Value::Sint32(v))) => Some((name.clone(), *v)),
                    _ => None,
                }
            })
            .collect()
    }

    /// Pass 476: a companion's locals (its approval and banter flags, its plot flags) are the ones the object holds when the
    /// save is made. The loaded record's table is the save's last copy, not the companion's: a local a script set after
    /// the load (here 3, the loaded 1) is saved at its new value, and the stale table does not stand in for it.
    #[test]
    fn a_companion_saves_the_locals_it_holds_not_the_loaded_ones() {
        use crate::save_session::script_variables_table;
        use crate::world::test_world;

        let mut world = test_world();
        let mut object = Object::new(object_type::CREATURE, "gen00fl_morrigan");
        object.resref = "gen00fl_morrigan".into();
        let id = world.insert(object);
        world
            .object_mut(id)
            .expect("inserted")
            .set_var("APP_APPROVAL_FLAG", nwscript::Variable::Int(3));
        let mut base = Record::new();
        base.set(OBJECT_ID, Value::Sint32(id.0 as i32));
        base.set(L::TEMPLATERESREF, Value::String("gen00fl_morrigan".into()));
        base.set(
            SCRIPT_VARS,
            Value::Generic(script_variables_table(&[(
                "APP_APPROVAL_FLAG".into(),
                crate::save_session::ScriptValue::Int(1),
            )])),
        );
        world.loaded.characters.insert(id, base);

        let record = world.character_record(id, false);
        assert_eq!(
            int_locals_of(&record),
            vec![("APP_APPROVAL_FLAG".to_string(), 3)],
            "the companion's current local is saved, not the loaded one"
        );
    }

    /// Pass 476: a companion's locals are read into its member (`Member::variables`), which a restore sets on the object. A
    /// companion's record that holds a local the object has comes back with it.
    #[test]
    fn a_companion_locals_are_read_back_into_its_member() {
        use crate::save_session::ScriptValue;
        use crate::world::test_world;

        let mut world = test_world();
        let mut object = Object::new(object_type::CREATURE, "gen00fl_morrigan");
        object.resref = "gen00fl_morrigan".into();
        let id = world.insert(object);
        world
            .object_mut(id)
            .expect("inserted")
            .set_var("APP_APPROVAL_FLAG", nwscript::Variable::Int(3));
        let record = world.character_record(id, false);
        let member = crate::save_session::member(&record, "test").expect("the member reads back");
        assert_eq!(
            member.variables,
            vec![("APP_APPROVAL_FLAG".to_string(), ScriptValue::Int(3))]
        );
    }

    /// Sets a declared default on an object the way `World::insert` seeds it: the object holds it, and the save leaves it out
    /// until a script or a load sets it (pass 473).
    fn seed_default(world: &mut World, id: ObjectId, name: &str, value: i32) {
        let object = world.object_mut(id).expect("the object");
        object.vars.set(name, nwscript::Variable::Int(value));
        object
            .seeded
            .insert(name.to_string(), nwscript::Variable::Int(value));
    }

    /// The `(name, int value)` locals of the first object of `label` (`AREA_CREATURES` or `AREA_PLACEABLES`) of the area `tag`
    /// in a snapshot's root.
    fn first_object_locals(root: &Record, tag: &str, label: u32) -> Vec<(String, i32)> {
        let areas = match root.get(L::SAVEGAME_AREALIST) {
            Some(Value::Generic(r) | Value::Struct(r)) => r,
            _ => return Vec::new(),
        };
        let entry = areas.fields().iter().find_map(|(_, v)| match v {
            Value::Struct(e) if matches!(e.get(AREA_TAG), Some(Value::String(t)) if t == tag) => {
                Some(e)
            }
            _ => None,
        });
        match entry.and_then(|e| e.get(label)) {
            Some(Value::List(_, objects)) => match objects.first() {
                Some(Value::Struct(o)) => int_locals_of(o),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// Pass 479: an area creature's locals go both ways. A load sets the local the save holds on the creature, over the
    /// blueprint's default it was seeded with. The next save writes the value the object holds, a script's change included.
    #[test]
    fn an_area_creatures_locals_are_restored_from_the_save_and_saved_from_the_object() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        const AREA: &str = "orz540ar_anvil_of_the_void";
        // The creature as the game left it: a "talked to" local at 2 (its blueprint's default is 0)
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, AREA);
        let branka = thug_in(&mut world, area, "branka", 0, [150.0, -150.0, 0.0]);
        world
            .object_mut(branka)
            .expect("branka")
            .set_var("DA_TALKED", nwscript::Variable::Int(2));
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");

        // The load: the ARE's creature, seeded with the blueprint's default as `World::insert` seeds it
        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, AREA);
        let branka = thug_in(&mut loaded, area, "branka", 0, [150.0, -150.0, 0.0]);
        seed_default(&mut loaded, branka, "DA_TALKED", 0);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert!(
            matches!(
                loaded.object(branka).and_then(|o| o.vars.get("DA_TALKED")),
                Some(nwscript::Variable::Int(2))
            ),
            "the save's 2 is set on the creature, not the blueprint's 0"
        );

        // A script sets it in play (SetLocalInt, the int slot): the next save holds the object's value
        loaded.object_mut(branka).expect("branka").set_var_in(
            1,
            "DA_TALKED",
            nwscript::Variable::Int(5),
        );
        let root = loaded.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            first_object_locals(&root, AREA, AREA_CREATURES),
            [("DA_TALKED".to_string(), 5)],
            "the creature's changed local is in the save"
        );
    }

    #[test]
    fn an_area_creatures_interaction_state_survives_save_and_restore() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        const AREA: &str = "bdn110ar_proving";
        let setup = || {
            let mut world = test_world();
            let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
            world.set_hero_for_tests(hero);
            let area = area_named(&mut world, AREA);
            let master = thug_in(&mut world, area, "bdn110cr_proving_master", 0, [1.0; 3]);
            let guard = thug_in(&mut world, area, "bdn100cr_provingguard", 1, [2.0; 3]);
            (world, hero, master, guard)
        };
        let (mut world, _, _, guard) = setup();
        world.script.state.set_interactive(guard, false);
        let snapshot = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&snapshot).expect("the snapshot restores");

        let (mut loaded, hero, master, guard) = setup();
        loaded
            .apply_restore(hero, &restore)
            .expect("apply the save");
        assert!(loaded.script.state.is_interactive(master));
        assert!(!loaded.script.state.is_interactive(guard));
    }

    /// Pass 481: an ability a script grants an area creature (`AddAbility`, the Redcliffe militia's 150005 at the night's start)
    /// is in the creature's record, and a load gives it back. Before, the area record held no ability list: the save lost the
    /// grant, and the restore left the blueprint's list.
    #[test]
    fn an_ability_a_script_grants_an_area_creature_survives_a_save_and_a_load() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        const AREA: &str = "orz540ar_anvil_of_the_void";
        let creature_in = |world: &mut World| {
            let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
            world.set_hero_for_tests(hero);
            let area = area_named(world, AREA);
            let branka = thug_in(world, area, "branka", 0, [150.0, -150.0, 0.0]);
            (hero, branka)
        };
        let mut world = test_world();
        let (_, branka) = creature_in(&mut world);
        let before = world.creature_ability_list(branka);
        assert!(!before.contains(&150005), "the blueprint has no 150005");
        world.grant_ability(branka, 150005);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");

        let mut loaded = test_world();
        let (pc, branka) = creature_in(&mut loaded);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let list = loaded.creature_ability_list(branka);
        assert!(
            list.contains(&150005),
            "the granted ability is back: {list:?}"
        );
        for ability in &before {
            assert!(list.contains(ability), "the blueprint's {ability} stays");
        }

        // The loaded game grants another and saves again: both are in the second save
        loaded.grant_ability(branka, 150004);
        let root = loaded.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");
        let mut again = test_world();
        let (pc, branka) = creature_in(&mut again);
        again
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let list = again.creature_ability_list(branka);
        assert!(
            list.contains(&150005) && list.contains(&150004),
            "both grants are back after the second save: {list:?}"
        );
    }

    /// Pass 481: an area creature's abilities are written in the list of their type (spells 2, skills 3, the rest talents),
    /// and the record reads back the three lists.
    #[test]
    fn an_area_creatures_abilities_are_written_in_the_list_of_their_type() {
        use crate::save_session::{area_record, entry_objects};

        let kinds: std::collections::HashMap<i32, i32> = [(150005, 1), (10104, 2), (200, 3)].into();
        let abilities = split_abilities(&kinds, &[150005, 10104, 200, 77]);
        assert_eq!(
            abilities.talents,
            vec![150005, 77],
            "an unknown id is a talent"
        );
        assert_eq!(abilities.spells, vec![10104]);
        assert_eq!(abilities.skills, vec![200]);
        let creature = CreatureSave {
            abilities: abilities.clone(),
            ..saved_creature(1, "bdc120cr_thug")
        };
        let (_, read) = entry_objects(&area_record("area", &[], &[creature]));
        assert_eq!(
            read[0].abilities, abilities,
            "the record reads back as written"
        );
        // A creature with no abilities writes no lists: the record reads back empty
        let (_, read) = entry_objects(&area_record(
            "area",
            &[],
            &[saved_creature(2, "bdc120cr_thug")],
        ));
        assert!(read[0].abilities.is_empty());
    }

    /// Pass 799: an area creature that holds only the abilities its blueprint lists gets no stat sheet (the original's null
    /// sheet of Slot_2's `pre100cr_soldier_3`, Slot_8's `urn230cr_*`, Slot_4's and Slot_21's Gorim); one with another
    /// ability (a script's) keeps its sheet.
    #[test]
    fn a_creature_with_only_its_blueprints_abilities_has_no_stat_sheet() {
        use crate::save_session::{area_record, entry_objects};

        let creature = |talents: Vec<i32>, listed: Vec<i32>| CreatureSave {
            abilities: SavedAbilities {
                talents,
                listed,
                ..Default::default()
            },
            ..saved_creature(1, "pre100cr_soldier_3")
        };
        let read = |c| entry_objects(&area_record("area", &[], &[c])).1;
        assert!(read(creature(vec![603, 3002], vec![603, 3002]))[0]
            .abilities
            .is_empty());
        assert_eq!(
            read(creature(vec![603, 3002], vec![603]))[0]
                .abilities
                .talents,
            vec![603, 3002],
            "an ability the blueprint does not list keeps the sheet"
        );
    }

    /// Pass 479: a placeable's locals go both ways, as an area creature's do (`an_area_creatures_locals_are_restored...`).
    #[test]
    fn an_area_placeables_locals_are_restored_from_the_save_and_saved_from_the_object() {
        use crate::save_session::restore_from_tree;
        use crate::world::test_world;

        const AREA: &str = "orz540ar_anvil_of_the_void";
        let placeable_in = |world: &mut World, area: ObjectId| {
            let mut object = Object::new(object_type::PLACEABLE, "chest");
            object.resref = "genip_chest_wood_1".into();
            object.position = [150.0, -150.0, 0.0];
            object.area = Some(area);
            object.active = true;
            world.insert(object)
        };
        // The chest as the game left it: looted, a local at 1 (its blueprint's default is 0)
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let area = area_named(&mut world, AREA);
        let chest = placeable_in(&mut world, area);
        world
            .object_mut(chest)
            .expect("the chest")
            .set_var("PLC_LOOTED", nwscript::Variable::Int(1));
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let restore = restore_from_tree(&root).expect("the snapshot restores");

        let mut loaded = test_world();
        let pc = loaded.insert(Object::new(object_type::CREATURE, "hero"));
        loaded.set_hero_for_tests(pc);
        let area = area_named(&mut loaded, AREA);
        let chest = placeable_in(&mut loaded, area);
        seed_default(&mut loaded, chest, "PLC_LOOTED", 0);
        loaded
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert!(
            matches!(
                loaded.object(chest).and_then(|o| o.vars.get("PLC_LOOTED")),
                Some(nwscript::Variable::Int(1))
            ),
            "the save's 1 is set on the placeable, not the blueprint's 0"
        );

        loaded.object_mut(chest).expect("the chest").set_var_in(
            1,
            "PLC_LOOTED",
            nwscript::Variable::Int(2),
        );
        let root = loaded.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        assert_eq!(
            first_object_locals(&root, AREA, AREA_PLACEABLES),
            [("PLC_LOOTED".to_string(), 2)],
            "the placeable's changed local is in the save"
        );
    }

    /// Matched against the original F5 of the Rust-authored mage origin Slot 117.
    #[test]
    #[ignore = "needs DAO_PATH and the installed mage story plot"]
    fn the_followed_quest_and_story_so_far_are_distinct() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;

        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&dir).unwrap();
        let rm = std::sync::Arc::new(rm);
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.ensure_journal_baseline();
        let story = "mnp00pt_ssf_mage";
        invoke(
            &mut DaHost::dao(&mut world),
            "SetStoryPlot",
            vec![Variable::String(story.into())],
        );

        assert!(world.set_party_plot_flag_quiet(story, 4, true));
        assert!(world.set_party_plot_flag_quiet(story, 5, true));
        assert!(world.set_party_plot_flag_quiet("bhm000pt_main", 1, true));
        assert_eq!(world.active_plot(), "bhm000pt_main");
        assert!(world.set_party_plot_flag_quiet("bhm000pt_undercover", 0, true));
        assert_eq!(
            world.active_plot(),
            "bhm000pt_main",
            "adding another quest preserves the followed one"
        );
        world.set_active_plot("bhm000pt_undercover");
        assert_eq!(
            world.game.journal.groups.len(),
            25,
            "24 installed type-14 plots plus the empty group"
        );
        let bhm = world
            .game
            .journal
            .groups
            .iter()
            .find(|g| g.resref == "bhm_plot_group")
            .unwrap();
        assert_eq!(bhm.priority, 0);
        assert!(bhm.expanded_current && bhm.expanded_completed);
        world.set_journal_group_expansion("bhm_plot_group", false, true);
        let saved = world.snapshot(Clock { seconds: 0 }).unwrap();
        let journal = saved_journal(&saved).unwrap();
        assert_eq!(
            journal.get(JOURNAL_ACTIVE_PLOT),
            Some(&Value::String("bhm000pt_undercover".into()))
        );
        assert_eq!(
            journal.get(JOURNAL_STORY_TEXT),
            Some(&Value::TlkString(398491, String::new()))
        );
        let restored = crate::save_session::restore_from_tree(&saved).unwrap();
        let mut resumed = World::new(rm);
        resumed.set_resource_names(&names);
        resumed.restore_plots_and_variables(&restored);
        assert_eq!(resumed.game.journal.groups, world.game.journal.groups);
        let quests = resumed.journal_quests();
        let values = crate::screens_backend::journal::values(&quests);
        let group = values
            .iter()
            .find(|(key, value)| {
                key.ends_with(".ResRef")
                    && value == &Some(flash::avm::HostValue::String("bhm_plot_group".into()))
            })
            .expect("mage group supplied to the journal movie")
            .0
            .trim_end_matches(".ResRef");
        assert!(values.contains(&(
            format!("{group}.ExpandedInCurrentQuests"),
            Some(flash::avm::HostValue::Number(0.0))
        )));
        assert!(values.contains(&(
            format!("{group}.ExpandedInCompletedQuests"),
            Some(flash::avm::HostValue::Number(1.0))
        )));
        assert_eq!(resumed.game.active_plot, "bhm000pt_undercover");
        assert_eq!(
            resumed.game.journal.story_text.as_ref().unwrap().strref,
            398491
        );

        // Writing an earlier, already-set story flag selects its text again.
        assert!(world.set_party_plot_flag_quiet(story, 4, true));
        assert_eq!(
            world.game.journal.story_text.as_ref().unwrap().strref,
            398490
        );
        assert!(world.set_party_plot_flag_quiet(story, 5, false));
        assert_eq!(
            world.game.journal.story_text.as_ref().unwrap().strref,
            398490
        );
    }

    /// Pass 703: a quest started after a load is appended to the journal's active list, one completed after it moves to the complete
    /// list, both with the layout of the real entries (Slot_10: a top-level quest names its group and has no parent, a child
    /// names its parent; `Completed` 0 and `QuestUpdated` 1 in the active list, 1 and 255 in the complete list).
    #[test]
    fn a_quest_started_after_a_load_is_listed_in_the_written_journal() {
        use crate::plot::JournalQuest;
        let entry = |resref: &str, completed: u8| {
            let mut e = Record::new();
            e.set(16507, Value::TlkString(1, String::new()));
            e.set(16508, Value::TlkString(2, String::new()));
            e.set(16509, Value::String(String::new()));
            e.set(16510, Value::String(resref.into()));
            e.set(16512, Value::String("some_area".into()));
            e.set(16523, Value::Uint8(completed));
            e.set(16524, Value::String("mnp_plot_group".into()));
            e.set(16540, Value::Uint8(0));
            e.set(16541, Value::String(String::new()));
            Value::Struct(e)
        };
        let mut journal = Record::new();
        let kind = aurora::gff4::FieldType::Struct;
        journal.set(
            16505,
            Value::List(kind, vec![entry("old_open", 0), entry("will_end", 0)]),
        );
        journal.set(16506, Value::List(kind, vec![entry("old_done", 1)]));
        let quest = |resref: &str, parent: &str, completed: bool| JournalQuest {
            resref: resref.into(),
            parent: parent.into(),
            name_strref: 70,
            description_strref: 71,
            completed,
            ..Default::default()
        };
        let started = quest("new_main", "den_plot_group", false);
        let child = quest("new_child", "new_main", false);
        let ended = quest("will_end", "", true);
        let written = journal_with_changes(&journal, &[&started, &child, &ended]);
        type Row = (String, String, String, Option<Value>, Option<Value>);
        let resrefs = |label: u32| -> Vec<Row> {
            let Some(Value::List(_, items)) = written.get(label) else {
                panic!("no list {label}");
            };
            items
                .iter()
                .map(|v| {
                    let Value::Struct(r) = v else { panic!() };
                    let s = |l| match r.get(l) {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    (
                        s(16510),
                        s(16509),
                        s(16524),
                        r.get(16523).cloned(),
                        r.get(16540).cloned(),
                    )
                })
                .collect()
        };
        let active = resrefs(16505);
        assert_eq!(
            active.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
            ["old_open", "new_main", "new_child"],
            "the ended quest left the active list, the started ones follow it"
        );
        assert_eq!(
            active[1],
            (
                "new_main".into(),
                String::new(),
                "den_plot_group".into(),
                Some(Value::Uint8(0)),
                Some(Value::Uint8(1))
            )
        );
        assert_eq!(active[2].1, "new_main", "a child names its parent");
        assert_eq!(active[2].2, "", "and no group");
        let complete = resrefs(16506);
        assert_eq!(complete[1].0, "will_end");
        assert_eq!(
            (complete[1].3.clone(), complete[1].4.clone()),
            (Some(Value::Uint8(1)), Some(Value::Uint8(255)))
        );
        // A new entry has no area tag; the one that was listed keeps its own
        let Some(Value::List(_, items)) = written.get(16505) else {
            panic!()
        };
        let Value::Struct(new_entry) = &items[1] else {
            panic!()
        };
        assert_eq!(new_entry.get(16512), Some(&Value::String(String::new())));
        assert_eq!(
            new_entry.get(16507),
            Some(&Value::TlkString(70, String::new()))
        );
        // Reconstructing lists never promotes an arbitrary sorted row to followed quest.
        assert!(written.get(JOURNAL_ACTIVE_PLOT).is_none());
    }

    #[test]
    fn a_completed_child_stays_under_its_open_parent_until_the_parent_archives() {
        use crate::plot::JournalQuest;

        let parent = JournalQuest {
            resref: "bdnpt_main".into(),
            parent: "bdn_plot_group".into(),
            ..Default::default()
        };
        let child = JournalQuest {
            resref: "bdn120pt_dace".into(),
            parent: parent.resref.clone(),
            completed: true,
            description_strref: 27908,
            ..Default::default()
        };
        let open = journal_with_changes(&Record::new(), &[&parent, &child]);
        let active: Vec<_> = journal_rows(&open, 16505).collect();
        assert_eq!(active.len(), 2);
        assert_eq!(journal_name(active[1], 16509), parent.resref);
        assert_eq!(active[1].get(16523), Some(&Value::Uint8(1)));
        assert_eq!(active[1].get(16540), Some(&Value::Uint8(1)));
        assert_eq!(journal_rows(&open, 16506).count(), 0);

        let ended = JournalQuest {
            completed: true,
            ..parent
        };
        let closed = journal_with_changes(&open, &[&ended]);
        assert_eq!(journal_rows(&closed, 16505).count(), 0);
        let complete: Vec<_> = journal_rows(&closed, 16506).collect();
        assert_eq!(complete.len(), 2);
        assert_eq!(journal_name(complete[0], 16510), ended.resref);
        assert_eq!(journal_name(complete[1], 16510), child.resref);
        assert_eq!(complete[1].get(16523), Some(&Value::Uint8(1)));
        assert_eq!(complete[1].get(16540), Some(&Value::Uint8(255)));
    }

    /// The derivation's difference from the load's: a quest the load lacked, or one it held open that has ended since.
    #[test]
    fn only_the_quests_that_changed_since_the_load_are_journal_changes() {
        use crate::plot::{journal_changes, JournalQuest, JournalStep};
        let q = |resref: &str, completed: bool| JournalQuest {
            resref: resref.into(),
            completed,
            ..Default::default()
        };
        let at_load = [
            ("a".to_string(), JournalStep::default()),
            (
                "b".to_string(),
                JournalStep {
                    completed: true,
                    ..Default::default()
                },
            ),
            ("c".to_string(), JournalStep::default()),
            (
                "e".to_string(),
                JournalStep {
                    description_strref: 398800,
                    ..Default::default()
                },
            ),
        ]
        .into();
        let now = [
            q("a", true),
            q("b", true),
            q("c", false),
            q("d", false),
            JournalQuest {
                description_strref: 166701,
                ..q("e", false)
            },
        ];
        let names: Vec<&str> = journal_changes(&at_load, &now)
            .iter()
            .map(|q| q.resref.as_str())
            .collect();
        assert_eq!(names, ["a", "d", "e"]);
    }

    /// Pass 479: an object's locals are laid over the loaded table by name, not by its index. A loaded entry the object has no
    /// value for stays, a name the object holds takes its value, and a local the table lacks follows, each name once.
    #[test]
    fn a_creature_s_locals_lay_over_the_loaded_table_by_name() {
        use crate::save_session::{script_variables_table, ScriptValue};

        let mut base = Record::new();
        base.set(
            SCRIPT_VARS,
            Value::Generic(script_variables_table(&[
                ("A".into(), ScriptValue::Int(1)),
                ("B".into(), ScriptValue::Int(2)),
            ])),
        );
        let locals = script_variables_table(&[
            ("B".into(), ScriptValue::Int(5)),
            ("C".into(), ScriptValue::Int(7)),
        ]);
        let mut merged = Record::new();
        merged.set(
            SCRIPT_VARS,
            Value::Generic(locals_over_loaded(Some(&base), &locals)),
        );
        assert_eq!(
            int_locals_of(&merged),
            vec![
                ("A".to_string(), 1),
                ("B".to_string(), 5),
                ("C".to_string(), 7)
            ],
            "A stays (the object has no value for it), B takes the object's value, C follows"
        );
        // No base: the object's own table is the record's
        let mut alone = Record::new();
        alone.set(
            SCRIPT_VARS,
            Value::Generic(locals_over_loaded(None, &locals)),
        );
        assert_eq!(
            int_locals_of(&alone),
            vec![("B".to_string(), 5), ("C".to_string(), 7)]
        );
    }

    /// Pass 703: an int and a float of one name are two locals (`TS_OVERRIDE_EQUIPMENT` on the Alienage hurlocks), and a load
    /// and save keeps both values; paired by name alone, the float came back as the int's -1.
    #[test]
    fn an_int_and_a_float_of_one_name_keep_their_own_values() {
        use crate::save_session::{script_variables_table, ScriptValue};

        let both = [
            ("TS".to_string(), ScriptValue::Int(-1)),
            ("TS".to_string(), ScriptValue::Float(1.0)),
        ];
        let mut base = Record::new();
        base.set(SCRIPT_VARS, Value::Generic(script_variables_table(&both)));
        // The object holds them in the other order
        let locals = script_variables_table(&[both[1].clone(), both[0].clone()]);
        let merged = locals_over_loaded(Some(&base), &locals);
        let values: Vec<Value> = (0..2)
            .filter_map(|i| match merged.get(i) {
                Some(Value::Struct(e)) => e.get(crate::save_session::SCRIPT_VAR_VALUE).cloned(),
                _ => None,
            })
            .collect();
        assert_eq!(values, [Value::Sint32(-1), Value::Float32(1.0)]);
    }

    #[test]
    fn a_local_that_changes_type_drops_the_loaded_template() {
        use crate::save_session::{script_variables_table, ScriptValue};

        let mut table = script_variables_table(&[("A".into(), ScriptValue::Int(1))]);
        if let Some(Value::Struct(e)) = table.get(0).cloned() {
            let mut e = e;
            e.set_tag(0x5641_5231);
            table.set(0, Value::Struct(e));
        }
        let mut base = Record::new();
        base.set(SCRIPT_VARS, Value::Generic(table));
        let locals = script_variables_table(&[("A".into(), ScriptValue::Float(2.5))]);
        let merged = locals_over_loaded(Some(&base), &locals);
        let Some(Value::Struct(e)) = merged.get(0) else {
            panic!("no entry")
        };
        assert_eq!(e.tag(), 0);
        assert_eq!(
            e.get(crate::save_session::SCRIPT_VAR_VALUE),
            Some(&Value::Float32(2.5))
        );
    }
}
