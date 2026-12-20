//! Putting a `.das` save into the session: the parts of the tree the session needs (the area, the
//! hero, the party, money and items), and applying them to a [`World`] that has entered its module.
//!
//! What is restored: the current area (`CAMPAIGN_CIF_ENTRY_AREA`, 17101), the hero's stats (the
//! stat list 16350: base values by stat id, so level and experience come with them), the hero's
//! position and orientation, the companions in the party (pool members with
//! `SAVEGAME_PARTYMEMBERS` 16203 set), money, the backpack and the equipment (by template resref).
//! The current area's objects: placeables take their saved state, looted containers and body bags
//! (made where the save has them), and creatures the save no longer has are gone (gaps/saves.md
//! section 20). What is not restored: the pending scripts and the other areas' object state.

use aurora::gff4_write::{Record, Value};
use aurora::{Error, Result};

use nwscript::{ObjectId, Variable};

use crate::save_events::{self, SavedEvent};
use crate::save_snapshot::{
    DAY_MS, PORT_AREA_CREATURE_INTERACTION, PORT_CARRIED, PORT_CLOCK, PORT_STATE, PORT_VERSION,
};

use crate::ai::{Tactic, TacticPresets};
use crate::creature::AppearanceData;
use crate::das::label as L;
use crate::events::EventType;
use crate::party::HIRED_SCRIPT;
use crate::quickbar::SavedSlot;
use crate::rules::items::slot;
use crate::save_effects::{
    effect_list, read_effect_list, SavedEffect, EFFECT_LIST, PORT_APPEARANCE, VISUAL_EFFECT,
};
use crate::world::World;

/// `SAVEGAME_PARTYMEMBERS`: the pool member's follower status (Sint8). See [`restore_from_tree`].
const PARTY_MEMBER: u32 = 16203;
pub(crate) const PARTY_MEMBER_SUBSTATE: u32 = 16280;
pub(crate) const PARTY_MEMBER_LOCKED: u32 = 16281;
pub(crate) const PARTY_MEMBER_FOLLOW: u32 = 16282;
/// The statuses that are in the active party. Inferred from the 21 saves (gaps/saves.md section 21):
/// with these, every save has at most three companions (the party holds the hero and three); with bit 0
/// instead, Slots 18 and 20 would have four and Slot 21 eight. 3 is all companions in the epilogue
/// (Slot 21) and Leliana at Fort Drakon, 2 the camp.
const ACTIVE_STATUS: [i64; 2] = [1, 7];
/// The status of a companion left in camp (the camp scripts' GEN_*_IN_CAMP; `party::FOLLOWER_IN_CAMP`).
const CAMP_STATUS: i64 = 2;
/// The status of a pool member in neither the party nor the camp (the real saves' "neither" value).
const POOL_STATUS: i64 = 3;

/// How a saved companion comes back: into the party, into the camp, or into the pool only.
#[derive(Clone, Copy)]
enum Join {
    Active,
    Camp,
    Pool,
    /// A summoned creature of the party: not counted toward the companions' places.
    Summon,
}
/// `SAVEGAME_PARTYPOOLMEMBERS`: the companions the save knows.
const POOL: u32 = 16204;
/// `SAVEGAME_PARTY_APPROVAL_LIST` (16275) of the party: one entry per companion, its object id (16276) and its
/// approval (16277, -100 to 100; the bands are `approval_ranges`).
pub(crate) const PARTY_APPROVAL_LIST: u32 = 16275;

/// `SAVEGAME_PARTY_SEEN_LINES` (16503) of the party: a list of the text strrefs of the `Visibility` 2 dialogue lines
/// already said (real saves hold hundreds, e.g. 107028 and 106930, Zevran's first two lines, once he is recruited).
pub(crate) const PARTY_SEEN_LINES: u32 = 16503;
/// `SAVEGAME_CRAFTING_RECIPE_LIST` (16227) of the party: the learned recipes, as `crafting_recipes` ids (Uint32; the 9 of
/// `Slot_5` are 2, 11, 1, 39, 40, 67, 66, 73, 65).
pub(crate) const PARTY_RECIPES: u32 = 16227;
/// `SAVEGAME_AREA_STORES` (16017) of an area record: the stores (`STO1`), by their blueprint (label 3). The fields of a
/// store record the Slot_5 values show (the labels' names are not in the schema we read): 16150 the mark-down percent (25),
/// 16151 the mark-up percent (120), 16152 the gold (-1 in all seen), 16153 the max buy price (-1), 16154 and 16155 the
/// will-not-buy lists (empty), 16156 the stock (item records).
pub(crate) const AREA_STORES: u32 = 16017;
pub(crate) const STORE_MARK_DOWN: u32 = 16150;
pub(crate) const STORE_MARK_UP: u32 = 16151;
pub(crate) const STORE_GOLD: u32 = 16152;
pub(crate) const STORE_MAX_BUY: u32 = 16153;
pub(crate) const STORE_NO_BUY_A: u32 = 16154;
pub(crate) const STORE_NO_BUY_B: u32 = 16155;
pub(crate) const STORE_ITEMS: u32 = 16156;

/// `SAVEGAME_AREA_WAYPOINTS` (16015) of an area record: the waypoints (`WPT1`), by their tag (16222). 16710 holds whether the
/// waypoint has a map note, 16711 whether the note is enabled (a script turned it on: `SetMapPinState`), 16712 an empty
/// string in all seen, 16713 the note's type, 16714 its text (reference, text).
pub(crate) const AREA_WAYPOINTS: u32 = 16015;
pub(crate) const WAYPOINT_HAS_NOTE: u32 = 16710;
pub(crate) const WAYPOINT_NOTE_ENABLED: u32 = 16711;
pub(crate) const WAYPOINT_16712: u32 = 16712;
pub(crate) const WAYPOINT_NOTE_TYPE: u32 = 16713;
pub(crate) const WAYPOINT_NOTE_TEXT: u32 = 16714;

/// The `(tag, note enabled)` of the waypoints of the area `area` that the save gives a note (16710) to.
pub(crate) fn saved_waypoint_notes(root: &Record, area: &str) -> Vec<(String, bool)> {
    let Some(entry) = current_area_entry(root, area) else {
        return Vec::new();
    };
    waypoint_notes(
        list(entry, AREA_WAYPOINTS)
            .iter()
            .filter_map(|row| match row {
                Value::Struct(waypoint) => Some(waypoint),
                _ => None,
            }),
    )
}

fn waypoint_notes<'a>(rows: impl Iterator<Item = &'a Record>) -> Vec<(String, bool)> {
    rows.filter_map(|w| {
        (int(w, WAYPOINT_HAS_NOTE)? != 0).then_some(())?;
        let tag = text(w, PLACEABLE_TAG, "waypoint tag").ok()?;
        Some((tag, int(w, WAYPOINT_NOTE_ENABLED).unwrap_or(0) != 0))
    })
    .collect()
}

/// A store as a save holds it: its blueprint (a UTM resref), the percents and the stock `(blueprint, stack)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreSave {
    pub resref: String,
    pub mark_up: i32,
    pub mark_down: i32,
    /// The store's cash (-1: it never runs out, as in every record of Slot_5) and the dearest single item it buys (-1: no cap).
    pub gold: i32,
    pub max_buy: i32,
    pub items: Vec<(String, i32)>,
}

/// A stored empty list means the area really has no merchants.
pub(crate) fn area_store_records(root: &Record, area: &str) -> Option<Vec<Record>> {
    let entry = current_area_entry(root, area)?;
    let Value::List(_, values) = entry.get(AREA_STORES)? else {
        return None;
    };
    Some(
        values
            .iter()
            .filter_map(|value| match value {
                Value::Struct(record) => Some(record.clone()),
                _ => None,
            })
            .collect(),
    )
}

/// Merchant inventory in the current area. Two areas can use the same UTM with different stock.
pub(crate) fn saved_stores(root: &Record, current: &str) -> Vec<StoreSave> {
    let Some(entry) = current_area_entry(root, current) else {
        return Vec::new();
    };
    list(entry, AREA_STORES)
        .iter()
        .filter_map(|value| {
            let Value::Struct(record) = value else {
                return None;
            };
            let resref = text(record, TEMPLATE, "store template").ok()?;
            if resref.is_empty() {
                return None;
            }
            Some(StoreSave {
                resref,
                mark_up: int(record, STORE_MARK_UP).unwrap_or(100) as i32,
                mark_down: int(record, STORE_MARK_DOWN).unwrap_or(100) as i32,
                gold: int(record, STORE_GOLD).unwrap_or(-1) as i32,
                max_buy: int(record, STORE_MAX_BUY).unwrap_or(-1) as i32,
                items: saved_items(record, STORE_ITEMS)
                    .into_iter()
                    .map(|(resref, stack, _, _)| (resref, stack))
                    .collect(),
            })
        })
        .collect()
}
pub(crate) const APPROVAL_OBJECT: u32 = 16276;
pub(crate) const APPROVAL_VALUE: u32 = 16277;
/// The approval entry's talk string (16297): the band's name (a reference, the text empty) that the script last stored
/// with `SetFollowerApprovalDescription`. It is the `approval_ranges` band of the approval when the last change put the
/// companion there, and older otherwise: an approval of 100 keeps Warm until the FRIENDLY_ELIGIBLE flag is set (pass 414).
pub(crate) const APPROVAL_TEXT: u32 = 16297;
/// `SAVEGAME_PARTY_NEW_ITEM_LIST` (16290) of the party: one entry per item acquired and not yet seen, its item's
/// saved object id (`NEW_ITEM_ID`, 16289). A load marks the backpack items with those ids as new (`apply_restore`).
pub(crate) const PARTY_NEW_ITEM_LIST: u32 = 16290;
pub(crate) const NEW_ITEM_ID: u32 = 16289;
/// `SAVEGAME_EQUIPMENT_ITEMS`: a creature's worn items, the hero's and each party or pool member's.
const EQUIPMENT_ITEMS: u32 = 16219;
/// `SAVEGAME_EQUIPMENT_ACTIVE_SET` (16218): the weapon set a creature uses, 0 or 1. An item's `POSITION` is
/// (slot, set, 0): the worn items are the ones of the active set, and the other set's are stowed (see `equipped_items`).
pub(crate) const EQUIPMENT_ACTIVE_SET: u32 = 16218;
/// A creature's tactics block (16822): the preset id (16823) and the list of entries (16824). An
/// entry's enabled flag, target type, condition, command and ability are 16825 to 16829.
pub(crate) const TACTICS: u32 = 16822;
const TACTIC_LIST: u32 = 16824;
/// The block's enabled switch (16823) and an entry's unused ints (16818, 16819) and strings (16837, 16838): 1, 0, 0, "" and ""
/// in every block of the real saves.
const TACTICS_ENABLED: u32 = 16823;
const TACTIC_MODIFIED: u32 = 16832;
const TACTIC_PRESET_KIND: u32 = 16833;
const TACTIC_PRESET_INDEX: u32 = 16834;
const TACTIC_PRESET_IDS: u32 = 16835;
const TACTIC_CUSTOM_SLOTS: u32 = 16836;
const TACTIC_UNUSED_A: u32 = 16818;
const TACTIC_UNUSED_B: u32 = 16819;
const TACTIC_TEXT_A: u32 = 16837;
const TACTIC_TEXT_B: u32 = 16838;
const TACTIC_ENABLED: u32 = 16825;
const TACTIC_TARGET: u32 = 16826;
const TACTIC_CONDITION: u32 = 16827;
const TACTIC_COMMAND: u32 = 16828;
const TACTIC_ABILITY: u32 = 16829;
/// `CAMPAIGN_CIF_ENTRY_AREA`: the area the save was made in.
const CURRENT_AREA: u32 = 17101;
/// The party's backpack capacity (16226 under the party record): the leader's `MaxInventory` (90 at Ostagar, 120 or 125
/// later in the real saves). The port's backpack reads the leader's value (`inventory::max_backpack`).
pub(crate) const CAPACITY: u32 = 16226;
pub(crate) const PARTY_PICKER_STATUS: u32 = 16274;
pub(crate) const QUICKBAR_LOCKED: u32 = 16292;
pub(crate) const BACKPACK_SORT: u32 = 16299;
/// The plot manager (16400) of the party, its plot list (16401) and a plot's GUID (16402).
const PLOT_MANAGER: u32 = 16400;
const PLOT_LIST: u32 = 16401;
const PLOT_GUID: u32 = 16402;
pub(crate) const PLOT_UNREAD: u32 = 16521;

/// A creature of the save: its blueprint, where it stood and its stat bases.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    /// The object's id when the save was made (label 23): the queue names the hero and companions by it.
    pub id: u32,
    /// The companion state stored in SAVEGAME_PARTYMEMBERS (16203).
    pub follower_state: Option<i32>,
    /// The separate fields of the follower entry at +4, +8 and +9 (0x6b2659).
    pub follower_substate: i32,
    pub follower_locked: bool,
    pub follow_party_leader: bool,
    pub template: String,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
    /// The stat bases by stat id, from the stat list (`SAVEGAME_STATPROPERTY_INDEX`).
    pub stats: Vec<(i32, f32)>,
    /// The current value of each depletable stat in the list (`SAVEGAME_STATPROPERTY_CURRENT`, 16302): the health,
    /// the mana or stamina the creature had when the save was made. Empty when the save holds none.
    pub current: Vec<(i32, f32)>,
    /// The modifier of each stat in the list (`SAVEGAME_STATPROPERTY_MODIFIER`, 16301), by stat id. Empty when none.
    pub modifiers: Vec<(i32, f32)>,
    /// The abilities the creature has (`SAVEGAME_ABILITIES`, the ids in the save's order).
    pub abilities: Vec<i32>,
    /// The quickbar the save holds (`SAVEGAME_QUICKSLOTS`): one entry per filled slot, the slot 0-based, with the ability and
    /// the item's template (empty for an ability; a potion's slot has both). None when the record has no list at all.
    pub quickslots: Option<Vec<SavedSlot>>,
    /// The heroic accomplishment lists of the stat sheet (16351 the creature's, 16352 the party's): (row, total) pairs, see
    /// [`crate::heroic`]. Empty when the record has none.
    pub heroic: Vec<(usize, f32)>,
    pub heroic_party: Vec<(usize, f32)>,
    /// The name the creature was given, if it has one (`SAVEGAME_OBJECT_NAME`).
    pub name: Option<String>,
    /// The creature's head morph as a `MORP` file, from the save (empty if it has none). It holds
    /// the head's parts and tints as chosen (for the hero, in character creation).
    pub head_morph: Vec<u8>,
    /// The worn items, as (inventory slot, item template, droppable flag): the items of the active weapon set
    /// (`weapon_set`). A worn item's `POSITION` x is its slot (0 main hand, 1 off hand, 4 chest, 5 head, 6 boots, 7 gloves,
    /// 11 amulet in the real saves).
    pub equipped: Vec<(u32, String, i32)>,
    /// The saved object id of each worn item, as (slot, object id) (`OBJECT_ID` on the equipment record). A restore maps
    /// the id to the item it made, so the party's new items (`new_items`) are the worn ones too.
    pub equipped_ids: Vec<(u32, u32)>,
    /// Saved identities of the inactive set's weapons, keyed by their own slots.
    other_set_ids: Vec<(u32, u32)>,
    /// The `vfx_base` rows of the visual effects the worn items hold (`worn_visual_rows`): a flaming axe's crystal upgrade
    /// applies row 1067 while it is worn. Only the items of the active weapon set; a stowed or carried item holds none.
    pub worn_visuals: Vec<i32>,
    /// The visual rows of each worn item of the active weapon set, by its slot (only the items that hold a visual). A
    /// restored item keeps them (`Item::visual_rows`), so an equip or an unequip later starts or ends its visual.
    pub worn_item_rows: Vec<(u32, Vec<i32>)>,
    /// What the save holds of each worn item of the active set (`equipped_item_states`): its material, its property
    /// powers and its runes, which the restored item takes (the blueprint's may differ: an upgrade, a rune).
    pub item_state: Vec<SavedItem>,
    /// The active weapon set (`SAVEGAME_EQUIPMENT_ACTIVE_SET`, 0 or 1); 0 when the record has none.
    pub weapon_set: i32,
    /// The carried items (not worn), as (template, stack size, droppable flag): the port's own list (`PORT_CARRIED`),
    /// which a load gives back to this creature. Empty for a save with none.
    pub carried: Vec<(String, i32, i32)>,
    pub carried_ids: Vec<u32>,
    /// The other weapon set's weapons, as (slot, template, stack size, droppable flag): the items of the set that is not
    /// active, at their slots (`POSITION` y is the other set). A load puts them back in that set, so a switch wears them.
    pub other_set: Vec<(u32, String, i32, i32)>,
    /// The creature's tactic list, in the save's order (the entries of 16824). Empty when none.
    pub tactics: Vec<Tactic>,
    pub tactic_presets: Option<TacticPresets>,
    /// The creature's script variables (its locals: approval and banter flags, plot flags), by name (`SCRIPT_VARS`). A
    /// restore sets them on the companion's object, so the next save and the scripts see them (pass 476).
    pub variables: Vec<(String, ScriptValue)>,
    /// The gender (`SAVEGAME_APPEARANCE`, 2 = female) and the race (`CREATURE_RACE`, a `race_base`
    /// row). None when the record has none.
    pub gender: Option<u32>,
    pub race: Option<u32>,
    pub rank: Option<i32>,
    /// The active effects (`EFFECT_LIST`, 16623), in the save's order. A restore puts them back (`restore_effects`).
    pub effects: Vec<SavedEffect>,
    /// The appearance row a SetAppearanceType gave the creature (`PORT_APPEARANCE`): a shape change's row. None for none.
    pub appearance: Option<i32>,
    /// The saved id of the creature that summoned this one: the creator of its summon effect (`EFFECT_TYPE_SUMMON`) when
    /// that is another object. None for a creature that summoned nothing (see [`summoner_of`]).
    pub summoner: Option<u32>,
    /// The companion's approval, from the party's approval list (`SAVEGAME_PARTY_APPROVAL_LIST`, 16275), matched by
    /// the object id. None when the list has no entry for it. The restore sets the `Approval` the scripts change.
    pub approval: Option<i32>,
    /// The approval entry's talk string (16297), the StringRef the script's `SetFollowerApprovalDescription` stored (the
    /// band the last approval change put the companion in, which can be older than the approval; pass 414). None when
    /// the entry has none.
    pub approval_description: Option<u32>,
}

/// `EFFECT_TYPE_SUMMON` (1009): the effect a summoned creature holds, created by the summoner (the summon ability's effect).
pub(crate) const EFFECT_TYPE_SUMMON: i32 = 1009;

/// The creature that summoned `id`: the creator of its summon effect when the creator is another object. A summoned
/// creature holds that effect (its creator is the summoner, the save's ids); a summoner holds one it created itself.
pub(crate) fn summoner_of(id: u32, effects: &[SavedEffect]) -> Option<u32> {
    effects
        .iter()
        .find(|e| e.kind == EFFECT_TYPE_SUMMON && e.creator.0 != 0 && e.creator.0 != id)
        .map(|e| e.creator.0)
}

/// The records a save holds for the player, the party and each character, as the file has them. A load keeps them
/// (`World::loaded`), and the next save carries the fields the port has no model of through them (`save_snapshot`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawRecords {
    /// The player record (16002) and the party record (16003).
    pub player: Option<Record>,
    pub party: Option<Record>,
    /// The hero's record and each pool member's (every entry of 16204), by the saved object id.
    pub characters: std::collections::BTreeMap<u32, Record>,
    /// The whole save tree as the file has it (the root record). The next save lays the port's records over the parts of
    /// it the port models, and keeps the rest: the areas the session did not enter, the journal, the story so far.
    pub tree: Option<Record>,
}

/// What a save puts into the session.
#[derive(Debug, Clone, PartialEq)]
pub struct Restore {
    /// The party's played seconds (16298). Older or incomplete files may only have metadata.
    pub played_seconds: Option<i64>,
    /// The campaign UID in SAVEGAME_CAMPAIGN_RESOURCE (16014), when the save identifies it.
    pub campaign_resource: String,
    /// The area resref the save was made in.
    pub area: String,
    /// The party leader's saved object id (`SAVEGAME_PARTY_LEADER`), mapped to the live object by
    /// `apply_restore`. None when the save has no leader.
    pub party_leader: Option<u32>,
    /// The character the player controls (16270, the party's selected character), by its saved object id: Slot_7 names
    /// Morrigan while its leader (16278) is the hero, and the original loads it with Morrigan controlled.
    pub selected_character: Option<u32>,
    pub hero: Member,
    /// The companions in the active party.
    pub companions: Vec<Member>,
    /// The summoned creatures of the party (an active member whose summon effect names a summoner, see [`summoner_of`]).
    /// They are in the party's list but are not companions: the save holds them as active members beside three companions.
    pub summons: Vec<Member>,
    /// The companions left in camp (`CAMP_STATUS`): in no area and not in the party until a script
    /// hires them back. They keep their follower state (FOLLOWER_IN_CAMP) when restored.
    pub in_camp: Vec<Member>,
    /// The pool members in neither the party nor the camp (`POOL_STATUS`): in no area, recruited, so GetPartyPoolList
    /// and the party picker answer them. A companion who left the party (Jowan after the phylactery) is one.
    pub pooled: Vec<Member>,
    pub money: i32,
    /// The party backpack's items, as (template, stack size, droppable flag), and the hero's equipment (template
    /// resrefs).
    pub backpack: Vec<(String, i32, i32)>,
    /// The saved object id (label 23) of each backpack item, in the same order (0 for a record with none).
    pub backpack_ids: Vec<u32>,
    /// The saved object ids of the plot items (`SAVEGAME_PLOTITEMS`, 16211), which come back as backpack items marked
    /// plot (a plot item is the list it is in, not only its blueprint's `Plot`; pass 405).
    pub plot_ids: Vec<u32>,
    /// The party's new items (`PARTY_NEW_ITEM_LIST`), by the saved object id of each item (`NEW_ITEM_ID`).
    pub new_items: Vec<u32>,
    pub equipment: Vec<String>,
    /// The set plot flags, by plot GUID (as the save writes it) and flag id. The save keeps four
    /// 32-bit words per plot (`SAVEGAME_PLOT_FLAGS_1..4`, labels 16403..16406): bit `32 * w + b`
    /// of word `w` is flag `32 * w + b`. Only plots with a flag set are listed.
    pub plots: Vec<(String, Vec<i64>)>,
    /// How many plot records the store holds, with or without a flag set (898 in the real saves).
    pub plot_entries: usize,
    /// The campaign's script variables (`SCRIPTVARTABLE`, 17000 under the campaign), by name.
    pub variables: Vec<(String, ScriptValue)>,
    /// The current area's own script variables (`SCRIPTVARTABLE` of its record: `AREA_DO_ONCE_A`
    /// and the like), which its Enter script reads.
    pub area_variables: Vec<(String, ScriptValue)>,
    /// The current area's placeables and creatures, as the save holds them.
    pub placeables: Vec<PlaceableSave>,
    pub creatures: Vec<CreatureSave>,
    /// The saved event queue (`save_events`), and the port's clock at the save in ms (None for a save without one).
    pub events: Vec<SavedEvent>,
    pub saved_clock_ms: Option<i64>,
    /// Whether the save holds a record of the current area. The port's own saves hold none (their area
    /// list is empty), and then the area's creatures and placeables keep the places the area gives them.
    pub area_saved: bool,
    /// The area object's id when the save made it (label 23 of the area's record; the port's saves write it).
    /// The queue names the area as a target (the army's 50009 loop), and this maps it to the restored area.
    pub area_id: Option<u32>,
    /// The other areas the save holds a record of (every area of the list but the current one), by resref. They
    /// are not restored into the world; the session keeps them so that its next save still has them.
    pub other_areas: std::collections::BTreeMap<String, AreaObjects>,
    /// The script variables of the other visited areas (their VarTables), by area resref.
    pub other_area_variables: std::collections::BTreeMap<String, Vec<(String, ScriptValue)>>,
    /// The world map's pin states of the primary map (`wide_open_world`), by pin tag, as the save holds them.
    pub world_map_states: Vec<(String, i32)>,
    pub world_map_history: std::collections::BTreeMap<String, crate::world_map::PinHistory>,
    pub world_map_recent: std::collections::BTreeSet<String>,
    pub world_map_object_ids: Vec<(String, u32)>,
    pub world_map_other_states: Vec<(String, i32)>,
    pub world_map_gui_status: i32,
    pub world_map_paths: std::collections::BTreeMap<String, crate::world_map::TravelPath>,
    pub world_map_last_pin: Option<u32>,
    pub world_map_primary_tag: Option<String>,
    pub world_map_secondary: Option<String>,
    pub world_map_locations: std::collections::BTreeMap<String, String>,
    /// The alternate map the save has as primary (`denerim_climax`, `underground_map`) with its pin states by tag, when it
    /// has one. The Wide Open World as primary is the default and is not listed.
    pub world_map_primary: Option<(crate::world_map::AltMap, Vec<(String, i32)>)>,
    /// The hostile pairs of groups (SetGroupHostility), as the campaign's group list holds them (`GROUP_LIST`).
    pub hostile_pairs: Vec<(i32, i32)>,
    /// The records as the save holds them (see [`RawRecords`]).
    pub raw: RawRecords,
    /// The current area's triggers (`AREA_TRIGGERS`), as the save holds them. A load applies their states
    /// (`restore_trigger_states`).
    pub triggers: Vec<TriggerSave>,
    /// The other visited areas' triggers, by area resref (the states `leave_area` kept).
    pub other_area_triggers: std::collections::BTreeMap<String, Vec<TriggerSave>>,
    /// The current area's live persistent AOEs (the port's zones in its `SAVEGAME_AREA_AOES`, `save_aoe`). A load
    /// makes them again (`restore_zones`) before the saved queue is re-queued, which holds their pulses.
    pub zones: Vec<crate::aoe::ZoneSave>,
    /// The party's approval list as the save holds it, every entry (companions in the party, in camp, and any the party
    /// left in an area), in the save's order. The next save writes them in this order (`save_snapshot`).
    pub approval_order: Vec<SavedApproval>,
    /// The `Visibility` 2 lines the party has heard (`SAVEGAME_PARTY_SEEN_LINES`, 16503: the lines' text strrefs, in the
    /// order they were said). Without it a once-per-game line speaks again after a load.
    pub heard_lines: Vec<u32>,
    /// The codex entries not yet read (the plot manager's 16521: resrefs such as `cod_crt_dragon`, and tutorial entries),
    /// the codex's "new" markers.
    pub unread_codex: Vec<String>,
    /// The recipes the party knows (`SAVEGAME_CRAFTING_RECIPE_LIST`, 16227), as `crafting_recipes` ids.
    pub recipes: Vec<i32>,
    /// The stores the save holds (`AREA_STORES`): a load makes them with the stock they had (`World::restore_stores`).
    pub stores: Vec<StoreSave>,
    /// The current area's waypoint notes the save holds, `(tag, enabled)` (`AREA_WAYPOINTS`): a load sets the pin of a
    /// waypoint whose state the area file does not give (`World::restore_waypoint_notes`).
    pub waypoint_notes: Vec<(String, bool)>,
}

/// One entry of the party's approval list (`SAVEGAME_PARTY_APPROVAL_LIST`), as the save holds it: the object id
/// (16276), the approval (16277, -100 to 100) and the talk string (16297, the band StringRef the script stored with
/// `SetFollowerApprovalDescription`; None when the entry has none).
#[derive(Debug, Clone, PartialEq)]
pub struct SavedApproval {
    pub id: u32,
    pub approval: i32,
    pub description: Option<u32>,
}

/// A trigger of an area, as the save holds it (`AREA_TRIGGERS` entry). The save keeps each trigger's `Active` state
/// (`OBJECT_ACTIVE`) and the locals its scripts set (its VarTable). The trigger's script turns it off when it fires
/// (`SetObjectActive`), so a save made after the fire holds it inactive, and the area file's state is not that.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerSave {
    /// The trigger's template resref (label 3).
    pub template: String,
    /// The authored or script-set instance tag (`SAVEGAME_OBJECT_TAG`, 16222).
    pub tag: String,
    /// `OBJECT_POSITION` (4): the trigger's place, which tells the instances of one template apart.
    pub position: [f32; 3],
    /// The trigger's facing and the vertices in its own frame.
    pub orientation: [f32; 4],
    pub geometry: Vec<[f32; 3]>,
    /// `OBJECT_ACTIVE` (16201): 0 for a trigger a script turned off.
    pub active: i64,
    /// The script variables the trigger holds (its VarTable, `SCRIPT_VARS`), by name.
    pub variables: Vec<(String, ScriptValue)>,
}

/// A placeable of the current area, as the save holds it (`SAVEGAME_AREA_PLACEABLES` entry).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceableSave {
    /// The object's id when the save was made (label 23, `OBJECT_ID`): the queue names objects by it.
    pub id: u32,
    /// `SAVEGAME_OBJECT_TAG` (16222).
    pub tag: String,
    pub template: String,
    /// `SAVEGAME_AREA_PLACEABLE_STATE` (16100): the placeable's state (the state table's number).
    pub state: i64,
    /// `SAVEGAME_AREA_PLACEABLE_USEABLE` (16102).
    pub useable: i64,
    /// `SAVEGAME_OBJECT_ACTIVE` (16201).
    pub active: i64,
    /// `SAVEGAME_OBJECT_HEALTH` (16251).
    pub health: Option<i64>,
    /// The facing saved by the original. Earlier Rust files left this field zero.
    pub orientation: Option<[f32; 4]>,
    /// Fields used when this placeable has no native record of its own to merge.
    pub(crate) initial_fields: Record,
    /// The trap has been found (`SAVEGAME_PLACEABLE_TRAP_DETECTED`, 16259). A port save also holds it as the placeable's
    /// `PLC_TRAP_DETECTED` local; this is the label the original reads. The detect and disarm DCs 16260 and 16261 are the
    /// blueprint's (`TrapDisarm`), not saved.
    pub trap_detected: bool,
    /// `OBJECT_POSITION` (4).
    pub position: [f32; 3],
    /// The container's contents (`SAVEGAME_OBJECT_ITEMS`, 16223): item resref, stack size and droppable flag. A
    /// looted container (`useable` 0) has none.
    pub items: Vec<(String, i32, i32)>,
    /// The script variables (locals) the placeable holds, by name (`SCRIPT_VARS`). Restored and saved as a creature's are (pass 479).
    pub variables: Vec<(String, ScriptValue)>,
}

/// A creature's abilities as the stat sheet lists them: the talents (`SAVEGAME_ABILITIES`, 16306), the spells (16305) and the
/// skills (16307), each id in the list of its `AbilityType` (see `save_snapshot`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavedAbilities {
    pub talents: Vec<i32>,
    pub spells: Vec<i32>,
    pub skills: Vec<i32>,
    /// The ids among them that the creature's blueprint lists (`CreatureRules::blueprint_abilities`); not read from a file.
    /// The original keeps an area creature's stat sheet null while it holds only these (pass 799: Slot_2's
    /// `pre100cr_soldier_3`, Slot_8's `urn230cr_*`, Slot_4's `den200cr_gorim` and `den200cr_bear_ambient`, Slot_21's
    /// `epi200cr_gorim` list talents in the blueprint and no sheet in the save; the port's load granted them at
    /// `ensure_creature` and wrote a sheet for them).
    pub listed: Vec<i32>,
}

impl SavedAbilities {
    /// Every id, talents first, as [`ability_list`] reads a sheet.
    pub fn all(&self) -> impl Iterator<Item = i32> + '_ {
        self.talents
            .iter()
            .chain(&self.spells)
            .chain(&self.skills)
            .copied()
    }

    pub fn is_empty(&self) -> bool {
        self.talents.is_empty() && self.spells.is_empty() && self.skills.is_empty()
    }
}

/// The team a creature record holds (`TEAM_ID`). The port wrote 0 for every creature before it wrote the field (pass
/// 486), so a 0 in a port record (one with `ARE_INDEX`) is not taken: the creature keeps its blueprint's team.
/// ponytail: a team a script set to 0 is lost on a port save's reload; real saves always give their value.
fn saved_team(c: &Record) -> Option<i32> {
    let team = int(c, TEAM_ID)? as i32;
    (team != 0 || int(c, ARE_INDEX).is_none()).then_some(team)
}

/// A creature of the current area, as the save holds it (`SAVEGAME_AREA_CREATURES` entry).
///
/// A creature that was killed is not in the list: the save keeps its body bag (a placeable of
/// template `gen_ip_bodybag`) instead. See [`plan_creatures`] and gaps/saves.md, section 20.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatureSave {
    /// The object's id when the save was made (label 23, `OBJECT_ID`).
    pub id: u32,
    pub template: String,
    /// The instance tag (16222). An empty saved tag keeps the authored area or blueprint tag.
    pub tag: String,
    /// `SAVEGAME_OBJECT_ACTIVE` (16201).
    pub active: i64,
    pub importance: Option<i32>,
    /// `SAVEGAME_CREATURE_RANK` (16612) and race (16460). None when the port has none to write (the save's own is kept).
    pub rank: Option<i64>,
    pub race: Option<i64>,
    /// The current value of each depletable stat other than health that the creature has a base for (stat id, current,
    /// and whether the port derived it: no stored current, so the value is the maximum). A derived current is the save's
    /// one when the save holds one (`save_snapshot::merge_stats`). A load sets the saved ones back
    /// (`restore_area_records`).
    pub currents: Vec<(i32, f32, bool)>,
    /// The creature's current health: the value of its health entry (stat 7) in its stat list, 16302. None when the
    /// entry holds no current (`STAT_NO_CURRENT`), which is an untouched creature (full health), and also when the list
    /// has no health entry. A zero is a dead creature, and so is one with a kept death effect that has no health entry
    /// (see `restore_health`). Real saves hold no 16251 here.
    pub current_health: Option<f32>,
    /// The stat bases by stat id (`SAVEGAME_STATPROPERTY_BASE`, 16300) of the creature's stat list, its attributes too.
    /// A restore sets them on the creature, so its maxima are the save's (`restore_area_records`).
    pub stats: Vec<(i32, f32)>,
    /// The modifier of each stat (16301), by stat id: the total the save held, effects and items included.
    pub modifiers: Vec<(i32, f32)>,
    /// `OBJECT_POSITION` (4).
    pub position: [f32; 3],
    /// Saved facing, absent in older port saves which did not write it.
    pub orientation: Option<[f32; 4]>,
    /// The creature's runtime group (`GROUP_ID`, 16451), when the save holds one. A restore puts it back on the object.
    pub group: Option<i32>,
    /// The creature's team (`TEAM_ID`, 16453, -1 for none, as the original writes it). The scripts find a team by it
    /// (`GetTeam`), so a save without it loses every scripted team in the original (the Redcliffe night's village wave,
    /// team 104). None when the save holds none, and when a port save from before the field holds its 0 (`saved_team`).
    pub team: Option<i32>,
    /// The looping animation (`SAVEGAME_OBJECT_LOOPING_ANIMATION`, 16256).
    /// An ordinary death uses 3; a synchronized death advances to the reaction's authored loop.
    pub looping_animation: Option<u32>,
    /// The port's `ARE_INDEX`: the instance's index in the area file, or `SPAWNED_INDEX`. None in a real save, which
    /// does not name it (the restore then matches by template and distance).
    pub are_index: Option<u32>,
    /// The active effects (`EFFECT_LIST`), and the appearance row (`PORT_APPEARANCE`), as for a character.
    pub effects: Vec<SavedEffect>,
    /// The bonuses the worn items give, written after `effects` (`worn_bonus_effects`). Only a creature a left area
    /// caches holds them here: a restore does not put them back, since the items give them again. A creature the save
    /// holds has none here (its list holds them in `effects`, which the restore skips for the worn items).
    pub item_effects: Vec<SavedEffect>,
    /// The script variables (locals) the creature holds, by name (`SCRIPT_VARS`). A restore sets them on the object, and the
    /// save writes the object's own, laid over the loaded table (pass 479).
    pub variables: Vec<(String, ScriptValue)>,
    /// The abilities the creature holds, by the list of their `AbilityType` (the stat sheet's 16306, 16305 and 16307), as for
    /// a character. Empty when the save holds none: a restore then keeps the blueprint's. A non-empty set is the creature's
    /// ability set (pass 481: a script's `AddAbility` on an area creature, the Redcliffe militia's 150005, is in the save).
    pub abilities: SavedAbilities,
    /// The active weapon set the save holds (`SAVEGAME_EQUIPMENT_ACTIVE_SET`, 16218), 0 or 1. None when the port writes
    /// none: the save's own record keeps its set, as it keeps `rank` and `race`. A restore makes it the creature's set
    /// (`restore_area_gear`). A creature the port has live gear for always has one, so the writer writes the gear too.
    pub weapon_set: Option<i32>,
    /// The worn items of the active weapon set, as (slot, template, droppable flag), and the other set's as (slot,
    /// template, stack, droppable flag): the gear the save holds (`equipped_items`). A restore wears these, in place of
    /// the blueprint's (`restore_area_gear`). Empty when the save holds none (the writer then writes an empty list, which
    /// lays over the loaded one).
    pub equipped: Vec<(u32, String, i32)>,
    pub other_set: Vec<(u32, String, i32, i32)>,
    /// The object id (label 23) of each item of `equipped` and `other_set`, by (slot, weapon set). An item with no id is not
    /// listed. The writer gives each item its id, as the real saves hold it.
    pub gear_ids: Vec<(u32, i32, u32)>,
    /// What the save holds of each worn item of the active set (`equipped_item_states`), by slot: its material and its
    /// property list. A restore gives the item these in place of its blueprint's (`restore_area_gear`). Empty when the
    /// port writes none.
    pub item_state: Vec<SavedItem>,
    pub appearance: Option<i32>,
    /// The event script a script gave the creature (`SetEventScript`, the save's 16221 without the extension): the army soldiers'
    /// `cli000cr_army_ds`. None for a creature that keeps its blueprint's (the real saves hold "" for those); a load puts it back.
    pub script: Option<String>,
    /// The state flags of the record (stealth, ghost, statue, modal abilities, time since death): [`CreatureFlags`].
    pub flags: CreatureFlags,
}

/// The labels of a creature record's state flags (audit-saves.md rows 45, 52, 53). Stealth 16454, ghost 16467 and statue
/// 16470 are bytes, 0 for most records (7 stealth, 344 ghost and 66 statue records in the 21 real saves); 16468 lists the
/// modal abilities that are on (ability ids: `[808]`, `[19]` in Slot_5); 16481 is the time since death (0 for a live creature;
/// 97,176 to 99,590 in Slot_5's dead ones). The pool name 16478, pool availability 16479 and no-permanent-death 16480 are not modelled (no script of the
/// port sets them; GUESSED: a port save leaves them at the template default).
pub(crate) const CREATURE_STEALTH: u32 = 16454;
const NON_PARTY_MEMBERS: u32 = 16279;
const CREATURE_TRACKABLE: u32 = 16457;
const CREATURE_INTERACTIVE: u32 = 16459;
pub(crate) const CREATURE_GHOST: u32 = 16467;
pub(crate) const CREATURE_MODALS: u32 = 16468;
pub(crate) const CREATURE_STATUE: u32 = 16470;
const CREATURE_GORE: u32 = 16324;
const CREATURE_DECAPITATED: u32 = 16325;
pub(crate) const CREATURE_TIME_SINCE_DEATH: u32 = 16481;

/// Fields read by combat targeting and party tracking, shared by area and party records.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerceptionFlags {
    pub non_party_follower: bool,
    pub stealth: u8,
    pub trackable: u8,
}

impl Default for PerceptionFlags {
    fn default() -> Self {
        Self {
            non_party_follower: false,
            stealth: 0,
            trackable: 1,
        }
    }
}

impl PerceptionFlags {
    pub(crate) fn write(self, record: &mut Record) {
        record.set(
            NON_PARTY_MEMBERS,
            Value::Uint8(u8::from(self.non_party_follower)),
        );
        record.set(CREATURE_STEALTH, Value::Uint8(self.stealth));
        record.set(CREATURE_TRACKABLE, Value::Uint8(self.trackable));
    }

    fn read(record: &Record) -> Self {
        Self {
            non_party_follower: int(record, NON_PARTY_MEMBERS).is_some_and(|v| v != 0),
            stealth: int(record, CREATURE_STEALTH).unwrap_or(0) as u8,
            trackable: int(record, CREATURE_TRACKABLE).unwrap_or(1) as u8,
        }
    }
}

/// A creature's state flags as a save holds them.
#[derive(Debug, Clone, PartialEq)]
pub struct CreatureFlags {
    pub perception: PerceptionFlags,
    /// None when an older port save did not capture the actual interaction state.
    pub interactive: Option<bool>,
    pub ghost: bool,
    pub statue: bool,
    /// The modal abilities that are on.
    pub modals: Vec<i32>,
    /// The gore level (`SetCreatureGoreLevel`, 0 to 1): the appearance struct's blood level 16324 (3,201 records of
    /// Slot_5's 12,000 hold one).
    pub gore: f32,
    pub decapitated: bool,
    /// Seconds since the creature died (16481); None for a live one, or when the port did not see it die (a record the
    /// loaded save holds keeps its own).
    pub since_death: Option<u32>,
}

impl Default for CreatureFlags {
    fn default() -> Self {
        Self {
            perception: PerceptionFlags::default(),
            interactive: Some(true),
            ghost: false,
            statue: false,
            modals: Vec::new(),
            gore: 0.0,
            decapitated: false,
            since_death: None,
        }
    }
}

impl CreatureFlags {
    /// Write the flags into a creature record. The time since death is written 0 for a live creature (the real saves'
    /// value) and left out for a dead one the port did not see die, so the loaded record's stays.
    pub(crate) fn write(&self, r: &mut Record, dead: bool) {
        self.perception.write(r);
        r.set(
            CREATURE_INTERACTIVE,
            Value::Uint8(u8::from(self.interactive.unwrap_or(true))),
        );
        r.set(CREATURE_GHOST, Value::Uint8(u8::from(self.ghost)));
        r.set(CREATURE_STATUE, Value::Uint8(u8::from(self.statue)));
        // Both values belong to the appearance record of this specific creature.
        let mut appearance = Record::new();
        appearance.set(CREATURE_GORE, Value::Float32(self.gore));
        appearance.set(
            CREATURE_DECAPITATED,
            Value::Uint8(u8::from(self.decapitated)),
        );
        r.set(L::SAVEGAME_APPEARANCE, Value::Struct(appearance));
        let modals = self
            .modals
            .iter()
            .map(|&a| Value::Uint32(a as u32))
            .collect();
        r.set(
            CREATURE_MODALS,
            Value::List(aurora::gff4::FieldType::Uint32, modals),
        );
        match self.since_death {
            Some(s) => r.set(CREATURE_TIME_SINCE_DEATH, Value::Uint32(s)),
            None if !dead => r.set(CREATURE_TIME_SINCE_DEATH, Value::Uint32(0)),
            None => {}
        }
    }

    /// The flags a creature record holds.
    pub(crate) fn read(c: &Record) -> CreatureFlags {
        let modals = match c.get(CREATURE_MODALS) {
            Some(Value::List(_, items)) => items
                .iter()
                .filter_map(|v| int_of(v).map(|a| a as i32))
                .collect(),
            _ => Vec::new(),
        };
        let (gore, decapitated) = match c.get(L::SAVEGAME_APPEARANCE) {
            Some(Value::Struct(a) | Value::Generic(a)) => (
                float_or_int(a.get(CREATURE_GORE)).unwrap_or(0.0),
                int(a, CREATURE_DECAPITATED).is_some_and(|value| value != 0),
            ),
            _ => (0.0, false),
        };
        CreatureFlags {
            perception: PerceptionFlags::read(c),
            interactive: int(c, CREATURE_INTERACTIVE).map(|value| value != 0),
            gore,
            decapitated,
            ghost: int(c, CREATURE_GHOST).is_some_and(|v| v != 0),
            statue: int(c, CREATURE_STATUE).is_some_and(|v| v != 0),
            modals,
            since_death: int(c, CREATURE_TIME_SINCE_DEATH)
                .filter(|&s| s > 0)
                .map(|s| s as u32),
        }
    }
}

/// What a save holds of a worn item beyond its template: the material (16230) and the property ids and powers (1013,
/// 1014). The save is the truth for them: the blueprint the game read when it made the item may differ from the
/// install's (the patches change item powers: Loghain's second ring is power 35 in the save and 5 in `patch003.erf`),
/// and `ScaleEquippedItems` has changed the material of a levelled creature's gear.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedItem {
    /// The slot the item is worn in.
    pub slot: u32,
    pub material: Option<i32>,
    pub base_cost: Option<i32>,
    /// The `(PropertyID, PropertyPower)` pairs, in the save's order. Empty when the record has none.
    pub properties: Vec<(i32, i32)>,
    /// The runes set in it (1019), as blueprint resrefs.
    pub runes: Vec<String>,
    /// The stack size (1002), 1 when the record has none. The ammunition a creature wears keeps its count (98 arrows).
    pub stack: i32,
    /// The current VFX property (16233), 200000 for none. A worn natural weapon holds its on-hit property here.
    pub vfx: i32,
}

/// The current area's record in the area list (16001, keyed by index; each entry names its area in
/// `TAG`, label 1).
pub(crate) fn current_area_entry<'a>(root: &'a Record, area: &str) -> Option<&'a Record> {
    let areas = match root.get(AREA_LIST) {
        Some(Value::Generic(r) | Value::Struct(r)) => r,
        _ => return None,
    };
    areas.fields().iter().find_map(|(_, v)| match v {
        Value::Struct(a) | Value::Generic(a) => match a.get(AREA_TAG) {
            Some(Value::String(t)) if t == area => Some(a),
            _ => None,
        },
        _ => None,
    })
}

/// The equipment records of a creature (`SAVEGAME_EQUIPMENT_ITEMS`), in the layout the real saves use (as the hero's
/// record, `character_record`): the worn items of the active set, then the other set's weapons at their set, each with
/// its template and its object id (`gear_ids`); the stowed weapons carry their stack, a worn item its own (`item_state`:
/// 1 for most, the count of ammunition). Every record holds "none" (200000) as its ability, as the real saves' do
/// (39,260 area creature items of six saves), and its current VFX property: the worn item's (`item_state`, the on-hit
/// property of a natural weapon), else none. The records of the list share one template, and a label left out reads
/// back as 0. The original takes a worn item of stack 0 as used up: it crashed in a fight's gore update (`0x6b19b0`) on
/// such a save.
fn gear_records(c: &CreatureSave, active: i32) -> Vec<Value> {
    let other = 1 - active;
    let id_of = |slot: u32, set: i32| {
        c.gear_ids
            .iter()
            .find(|&&(s, t, _)| s == slot && t == set)
            .map(|&(_, _, id)| id)
    };
    let mut records = Vec::new();
    for (slot, template, droppable) in &c.equipped {
        let mut e = Record::new();
        e.set(
            L::POSITION,
            Value::Vector3f([*slot as f32, active as f32, 0.0]),
        );
        if let Some(id) = id_of(*slot, active) {
            e.set(OBJECT_ID, Value::Sint32(id as i32));
        }
        let state = c.item_state.iter().find(|s| s.slot == *slot);
        e.set(L::TEMPLATERESREF, Value::String(template.clone()));
        e.set(ITEM_STACK, Value::Sint32(state.map_or(1, |s| s.stack)));
        e.set(ITEM_DROPPABLE, Value::Uint8(u8::from(*droppable != 0)));
        e.set(ITEM_ABILITY, Value::Sint32(NO_ITEM_PROPERTY));
        e.set(
            ITEM_VFX_PROPERTY,
            Value::Sint32(state.map_or(NO_ITEM_PROPERTY, |s| s.vfx)),
        );
        records.push(Value::Struct(e));
    }
    for (slot, template, stack, droppable) in &c.other_set {
        let mut e = Record::new();
        e.set(
            L::POSITION,
            Value::Vector3f([*slot as f32, other as f32, 0.0]),
        );
        if let Some(id) = id_of(*slot, other) {
            e.set(OBJECT_ID, Value::Sint32(id as i32));
        }
        e.set(L::TEMPLATERESREF, Value::String(template.clone()));
        e.set(ITEM_STACK, Value::Sint32(*stack));
        e.set(ITEM_DROPPABLE, Value::Uint8(u8::from(*droppable != 0)));
        e.set(ITEM_ABILITY, Value::Sint32(NO_ITEM_PROPERTY));
        e.set(ITEM_VFX_PROPERTY, Value::Sint32(NO_ITEM_PROPERTY));
        records.push(Value::Struct(e));
    }
    records
}

/// An item's ability (`ItemAbilityID`) and its current VFX property (`SAVEGAME_ITEM_CURRENT_VFX_PROPERTY_ID`), and the
/// value both hold for none.
pub(crate) const ITEM_ABILITY: u32 = 1011;
pub(crate) const ITEM_VFX_PROPERTY: u32 = 16233;
pub(crate) const NO_ITEM_PROPERTY: i32 = 200_000;

/// The tag a placeable record holds: empty when it is the template's name, the tag otherwise. The original writes it so:
/// across the 21 real saves 60,947 placeables hold "" and 15,154 a tag other than their template, none their template.
fn saved_tag<'a>(tag: &'a str, template: &str) -> &'a str {
    if tag.eq_ignore_ascii_case(template) {
        ""
    } else {
        tag
    }
}

/// The save's record of the current area (one entry of `AREA_LIST`): its placeables and creatures, shaped as
/// [`area_objects`] reads them. Written from the world on save, so a load matches the area's objects to it.
pub(crate) fn area_record(
    area: &str,
    placeables: &[PlaceableSave],
    creatures: &[CreatureSave],
) -> Record {
    let mut entry = Record::new();
    entry.set(AREA_TAG, Value::String(area.into()));
    // `MinCreatureImportance`: every one of the 2,423 area records of the 21 real saves holds a non-zero value (1 in all 61
    // of Slot_5). The exe's area reader (0x683820) creates the saved creatures by it, and for 0 also spawns each area-file
    // creature with `Importance` 1 again, on top of the saved ones (duplicates, killed creatures back; audit-saves row 66).
    entry.set(AREA_MIN_CREATURE_IMPORTANCE, Value::Sint32(1));
    let placeable_items: Vec<Value> = placeables
        .iter()
        .map(|p| {
            let mut r = p.initial_fields.clone();
            r.set(OBJECT_ID, Value::Sint32(p.id as i32));
            r.set(
                PLACEABLE_TAG,
                Value::String(saved_tag(&p.tag, &p.template).into()),
            );
            r.set(TEMPLATE, Value::String(p.template.clone()));
            r.set(PLACEABLE_STATE, Value::Sint32(p.state as i32));
            r.set(PLACEABLE_USEABLE, Value::Sint32(p.useable as i32));
            r.set(OBJECT_ACTIVE, Value::Sint32(p.active as i32));
            if let Some(health) = p.health {
                r.set(OBJECT_HEALTH, Value::Sint32(health as i32));
            }
            if let Some(rotation) = p.orientation {
                r.set(L::ORIENTATION, Value::Quaternionf(rotation));
            }
            r.set(
                PLACEABLE_TRAP_DETECTED,
                Value::Uint8(u8::from(p.trap_detected)),
            );
            r.set(L::POSITION, Value::Vector3f(p.position));
            let items: Vec<Value> = p
                .items
                .iter()
                .map(|(template, stack, droppable)| {
                    let mut item = Record::new();
                    item.set(ITEM_TEMPLATE, Value::String(template.clone()));
                    item.set(ITEM_STACK, Value::Sint32(*stack));
                    item.set(ITEM_DROPPABLE, Value::Uint8(u8::from(*droppable != 0)));
                    Value::Struct(item)
                })
                .collect();
            r.set(
                CONTAINER_ITEMS,
                Value::List(aurora::gff4::FieldType::Struct, items),
            );
            if !p.variables.is_empty() {
                r.set(
                    SCRIPT_VARS,
                    Value::Generic(script_variables_table(&p.variables)),
                );
            }
            Value::Struct(r)
        })
        .collect();
    entry.set(
        AREA_PLACEABLES,
        Value::List(aurora::gff4::FieldType::Struct, placeable_items),
    );
    let creature_items: Vec<Value> = creatures
        .iter()
        .map(|c| {
            let mut r = Record::new();
            r.set(OBJECT_ID, Value::Sint32(c.id as i32));
            r.set(TEMPLATE, Value::String(c.template.clone()));
            r.set(
                PLACEABLE_TAG,
                Value::String(saved_tag(&c.tag, &c.template).into()),
            );
            r.set(OBJECT_ACTIVE, Value::Sint32(c.active as i32));
            if let Some(rotation) = c.orientation {
                r.set(L::ORIENTATION, Value::Quaternionf(rotation));
            }
            if let Some(value) = c.importance {
                r.set(OBJECT_IMPORTANCE, Value::Sint32(value));
            }
            if let Some(rank) = c.rank {
                r.set(CREATURE_RANK, Value::Sint32(rank as i32));
            }
            if let Some(race) = c.race {
                r.set(CREATURE_RACE, Value::Sint32(race as i32));
            }
            // The gear the creature holds, in the layout the hero's record uses (`character_record`): a creature with a
            // weapon set has its items written, the empty list too (the loaded items it had are then gone)
            if let Some(active) = c.weapon_set {
                r.set(
                    EQUIPMENT_ITEMS,
                    Value::List(aurora::gff4::FieldType::Struct, gear_records(c, active)),
                );
                r.set(EQUIPMENT_ACTIVE_SET, Value::Uint32(active as u32));
            }
            let entries = creature_stat_list(c);
            // The original writes a creature's stat sheet when it granted abilities (other than 150000, which the port grants
            // every creature and 22 of the 5,034 sheets of slots 1 to 3, 5, 7, 10, 12 and 14 list), or a stat holds a stored
            // current (the 266 sheets without abilities hold a health of 0), else the sheet is null (22,632 records of the 21 saves).
            // GUESSED as the whole rule: it holds the 63 camp creatures of Slot_2 that the original keeps null at null.
            let stored =
                c.current_health.is_some() || c.currents.iter().any(|&(_, _, derived)| !derived);
            if (!entries.is_empty() && stored)
                || c.abilities
                    .all()
                    .any(|a| a != DEFAULT_ABILITY && !c.abilities.listed.contains(&a))
            {
                let mut sheet = Record::new();
                if !entries.is_empty() {
                    sheet.set(
                        L::SAVEGAME_STATLIST,
                        Value::List(aurora::gff4::FieldType::Struct, entries),
                    );
                }
                // The abilities, each in the list of its type (a list is written only when it holds something)
                for (label, ids) in [
                    (L::SAVEGAME_ABILITIES, &c.abilities.talents),
                    (L::SAVEGAME_SPELLS, &c.abilities.spells),
                    (L::SAVEGAME_SKILLS, &c.abilities.skills),
                ] {
                    if !ids.is_empty() {
                        let values = ids.iter().map(|&a| Value::Uint32(a as u32)).collect();
                        sheet.set(label, Value::List(aurora::gff4::FieldType::Uint32, values));
                    }
                }
                r.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
            }
            r.set(L::POSITION, Value::Vector3f(c.position));
            if !c.variables.is_empty() {
                r.set(
                    SCRIPT_VARS,
                    Value::Generic(script_variables_table(&c.variables)),
                );
            }
            if let Some(script) = &c.script {
                r.set(EVENT_SCRIPT, Value::String(script.clone()));
            }
            if let Some(group) = c.group {
                r.set(GROUP_ID, Value::Sint32(group));
            }
            if let Some(team) = c.team {
                r.set(TEAM_ID, Value::Sint32(team));
            }
            if let Some(animation) = c.looping_animation {
                r.set(LOOPING_ANIMATION, Value::Uint32(animation));
            }
            if let Some(index) = c.are_index {
                r.set(ARE_INDEX, Value::Uint32(index));
            }
            let effects: Vec<SavedEffect> =
                c.effects.iter().chain(&c.item_effects).cloned().collect();
            if !effects.is_empty() {
                r.set(EFFECT_LIST, effect_list(&effects));
            }
            // Always written, 0 for none: the records of the list share one template (see `saved_appearance`)
            r.set(PORT_APPEARANCE, Value::Sint32(c.appearance.unwrap_or(0)));
            c.flags.write(&mut r, c.looping_animation.is_some());
            Value::Struct(r)
        })
        .collect();
    entry.set(
        AREA_CREATURES,
        Value::List(aurora::gff4::FieldType::Struct, creature_items),
    );
    entry
}

/// The current area's placeables (16010) and creatures (16011).
/// The placeables and creatures of one area of the area list.
pub type AreaObjects = (Vec<PlaceableSave>, Vec<CreatureSave>);

fn area_objects(root: &Record, area: &str) -> AreaObjects {
    current_area_entry(root, area)
        .map(|entry| saved_entry_objects(entry, has_legacy_creature_interaction(root)))
        .unwrap_or_default()
}

fn has_legacy_creature_interaction(root: &Record) -> bool {
    match root.get(PORT_STATE) {
        Some(Value::Struct(port) | Value::Generic(port)) => {
            int(port, PORT_VERSION).unwrap_or(0) < i64::from(PORT_AREA_CREATURE_INTERACTION)
        }
        _ => false,
    }
}

fn saved_entry_objects(entry: &Record, legacy_creature_interaction: bool) -> AreaObjects {
    let (placeables, mut creatures) = entry_objects(entry);
    // The earlier port writer supplied no runtime value. Its shared GFF template
    // emitted zero even for ordinary interactable NPCs in a newly saved area.
    if legacy_creature_interaction
        && creatures.iter().all(|c| c.flags.interactive != Some(true))
        && list(entry, AREA_CREATURES)
            .iter()
            .any(|value| matches!(value, Value::Struct(row) if row.get(PORT_APPEARANCE).is_some()))
    {
        for creature in &mut creatures {
            creature.flags.interactive = None;
        }
    }
    (placeables, creatures)
}

/// Every area of the save's area list that has a tag, by area resref, with its placeables and creatures.
pub(crate) fn saved_areas(root: &Record) -> std::collections::BTreeMap<String, AreaObjects> {
    let mut areas = std::collections::BTreeMap::new();
    let Some(Value::Generic(list) | Value::Struct(list)) = root.get(AREA_LIST) else {
        return areas;
    };
    let legacy_creature_interaction = has_legacy_creature_interaction(root);
    for (_, value) in list.fields() {
        if let Value::Struct(entry) | Value::Generic(entry) = value {
            if let Some(Value::String(tag)) = entry.get(AREA_TAG) {
                areas.insert(
                    tag.clone(),
                    saved_entry_objects(entry, legacy_creature_interaction),
                );
            }
        }
    }
    areas
}

/// The script variables of every area of the save's area list that has a tag, by area resref (its VarTable).
pub(crate) fn saved_area_variables(
    root: &Record,
) -> std::collections::BTreeMap<String, Vec<(String, ScriptValue)>> {
    let mut areas = std::collections::BTreeMap::new();
    let Some(Value::Generic(list) | Value::Struct(list)) = root.get(AREA_LIST) else {
        return areas;
    };
    for (_, value) in list.fields() {
        if let Value::Struct(entry) | Value::Generic(entry) = value {
            if let Some(Value::String(tag)) = entry.get(AREA_TAG) {
                areas.insert(tag.clone(), script_variables(entry).unwrap_or_default());
            }
        }
    }
    areas
}

/// Every area of the save's area list that has a tag, by area resref, with its triggers (see [`TriggerSave`]).
pub(crate) fn saved_area_triggers(
    root: &Record,
) -> std::collections::BTreeMap<String, Vec<TriggerSave>> {
    let mut areas = std::collections::BTreeMap::new();
    let Some(Value::Generic(list) | Value::Struct(list)) = root.get(AREA_LIST) else {
        return areas;
    };
    for (_, value) in list.fields() {
        if let Value::Struct(entry) | Value::Generic(entry) = value {
            if let Some(Value::String(tag)) = entry.get(AREA_TAG) {
                areas.insert(tag.clone(), trigger_list(entry));
            }
        }
    }
    areas
}

/// The triggers an area record holds (`AREA_TRIGGERS`). The real saves hold them as a struct keyed by index (one
/// record per trigger); a list is read too. An entry with no `OBJECT_ACTIVE` is active (the area file's default).
pub(crate) fn trigger_list(entry: &Record) -> Vec<TriggerSave> {
    let records: Vec<&Record> = match entry.get(AREA_TRIGGERS) {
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
    records
        .into_iter()
        .map(|t| TriggerSave {
            template: text(t, TEMPLATE, "trigger template").unwrap_or_default(),
            tag: text(t, PLACEABLE_TAG, "trigger tag").unwrap_or_default(),
            position: vector(t),
            orientation: match t.get(L::ORIENTATION) {
                Some(Value::Quaternionf(value)) => *value,
                _ => [0.0, 0.0, 0.0, 1.0],
            },
            geometry: list(t, TRIGGER_GEOMETRY)
                .iter()
                .filter_map(|vertex| match vertex {
                    Value::Vector3f(value) => Some(*value),
                    _ => None,
                })
                .collect(),
            active: int(t, OBJECT_ACTIVE).unwrap_or(1),
            variables: script_variables(t).unwrap_or_default(),
        })
        .collect()
}

/// Writes an area record's trigger list (`AREA_TRIGGERS`), keyed by index as the real saves key it: the states
/// [`trigger_list`] reads back.
pub(crate) fn set_area_triggers(entry: &mut Record, triggers: &[TriggerSave]) {
    // An area with no trigger has a null trigger list in the original's saves (71 of the 21 fixtures' areas)
    if triggers.is_empty() {
        return;
    }
    let mut table = Record::new();
    for (i, t) in triggers.iter().enumerate() {
        let mut r = Record::new();
        r.set(TEMPLATE, Value::String(t.template.clone()));
        if !t.tag.is_empty() {
            r.set(PLACEABLE_TAG, Value::String(t.tag.clone()));
        }
        r.set(L::POSITION, Value::Vector3f(t.position));
        let orientation = if t.orientation.iter().any(|&component| component != 0.0) {
            t.orientation
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        r.set(L::ORIENTATION, Value::Quaternionf(orientation));
        r.set(
            TRIGGER_GEOMETRY,
            Value::List(
                aurora::gff4::FieldType::Vector3f,
                t.geometry.iter().copied().map(Value::Vector3f).collect(),
            ),
        );
        r.set(OBJECT_ACTIVE, Value::Sint32(t.active as i32));
        if !t.variables.is_empty() {
            r.set(
                SCRIPT_VARS,
                Value::Generic(script_variables_table(&t.variables)),
            );
        }
        table.set(i as u32, Value::Struct(r));
    }
    entry.set(AREA_TRIGGERS, Value::Struct(table));
}

/// The health stat's index in a stat list (`SAVEGAME_STATPROPERTY_INDEX`, 7).
pub(crate) const HEALTH_STAT: i32 = 7;

/// The entries of a creature record's stat list (`SAVEGAME_CREATURE_STATS` 16209, then `SAVEGAME_STATLIST` 16350),
/// each with its stat id (`SAVEGAME_STATPROPERTY_INDEX`).
fn stat_entries(c: &Record) -> Vec<(i32, &Record)> {
    let Some(Value::Struct(sheet)) = c.get(L::SAVEGAME_CREATURE_STATS) else {
        return Vec::new();
    };
    let entries: Vec<&Value> = match sheet.get(L::SAVEGAME_STATLIST) {
        Some(Value::Struct(list) | Value::Generic(list)) => {
            list.fields().iter().map(|(_, v)| v).collect()
        }
        Some(Value::List(_, items)) => items.iter().collect(),
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            Value::Struct(e) => {
                int(e, L::SAVEGAME_STATPROPERTY_INDEX).map(|index| (index as i32, e))
            }
            _ => None,
        })
        .collect()
}

/// Stat ids with a value (a base, a current or a modifier).
type StatPairs = Vec<(i32, f32)>;

/// The flags of a stat entry (`STAT_FLAGS`): none for a real save's entry.
fn stat_flags(entry: &Record) -> u8 {
    int(entry, STAT_FLAGS).unwrap_or(0) as u8
}

/// The stat bases, current values and modifiers of a creature record's stat list, by stat id. An entry's base and its
/// current are left out when its flags say it has none (`STAT_FLAGS`); a real save's entries have both.
fn stat_values(c: &Record) -> (StatPairs, StatPairs, StatPairs) {
    let (mut stats, mut currents, mut modifiers) = (Vec::new(), Vec::new(), Vec::new());
    for (index, entry) in stat_entries(c) {
        let flags = stat_flags(entry);
        if flags & STAT_NO_BASE == 0 {
            if let Some(base) = float_or_int(entry.get(L::SAVEGAME_STATPROPERTY_BASE)) {
                stats.push((index, base));
            }
        }
        if flags & STAT_NO_CURRENT == 0 {
            if let Some(current) = float_or_int(entry.get(L::SAVEGAME_STATPROPERTY_CURRENT)) {
                currents.push((index, current));
            }
        }
        if let Some(modifier) = float_or_int(entry.get(L::SAVEGAME_STATPROPERTY_MODIFIER)) {
            modifiers.push((index, modifier));
        }
    }
    (stats, currents, modifiers)
}

/// The current value of stat `stat` in a creature record's stat list, when the list has an entry for it with a current
/// value (`SAVEGAME_STATPROPERTY_CURRENT`). The entry needs no base: a health current with none is kept.
fn stat_current(c: &Record, stat: i32) -> Option<f32> {
    stat_entries(c)
        .into_iter()
        .filter(|&(index, entry)| index == stat && stat_flags(entry) & STAT_NO_CURRENT == 0)
        .find_map(|(_, entry)| float_or_int(entry.get(L::SAVEGAME_STATPROPERTY_CURRENT)))
}

/// The stat list in an area creature record (16350), including stats with only a current or modifier. Every entry
/// holds its base, its current and its flags (`STAT_FLAGS`), whatever it has: a list's entries share one template, so a
/// value only some of them hold would read back as 0 in the rest (gaps/playthrough-blockers.md, pass 149).
fn creature_stat_list(c: &CreatureSave) -> Vec<Value> {
    // A depletable stat's current (other than health's): the port's, with whether it is derived
    let other_current = |stat: i32| {
        c.currents
            .iter()
            .find(|(s, _, _)| *s == stat)
            .map(|&(_, value, derived)| (value, derived))
    };
    let current_of = |stat: i32| {
        if stat == HEALTH_STAT {
            (c.current_health, false)
        } else {
            other_current(stat).map_or((None, false), |(value, derived)| (Some(value), derived))
        }
    };
    let entry = |stat: i32, base: Option<f32>, (current, derived): (Option<f32>, bool)| {
        let mut flags = 0u8;
        if base.is_none() {
            flags |= STAT_NO_BASE;
        }
        if current.is_none() {
            flags |= STAT_NO_CURRENT;
        }
        if derived {
            flags |= STAT_DERIVED;
        }
        let mut e = Record::new();
        e.set(
            L::SAVEGAME_STATPROPERTY_BASE,
            Value::Float32(base.unwrap_or(0.0)),
        );
        e.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(stat as u16));
        if let Some(&(_, modifier)) = c.modifiers.iter().find(|(s, _)| *s == stat) {
            e.set(L::SAVEGAME_STATPROPERTY_MODIFIER, Value::Float32(modifier));
        }
        e.set(
            L::SAVEGAME_STATPROPERTY_CURRENT,
            Value::Float32(current.unwrap_or(0.0)),
        );
        e.set(STAT_FLAGS, Value::Uint8(flags));
        Value::Struct(e)
    };
    let bases: std::collections::BTreeMap<_, _> = c.stats.iter().copied().collect();
    let ids: std::collections::BTreeSet<_> = bases
        .keys()
        .copied()
        .chain(c.modifiers.iter().map(|&(id, _)| id))
        .chain(c.currents.iter().map(|&(id, _, _)| id))
        .chain(c.current_health.map(|_| HEALTH_STAT))
        .collect();
    ids.into_iter()
        .map(|id| entry(id, bases.get(&id).copied(), current_of(id)))
        .collect()
}

/// Older Rust area saves omitted the placeable's facing and initial data. The
/// fixed-width PLC1 template emitted zeros for all four of these fields. None
/// of 76,102 placeable records in the original 21-slot control has this shape.
pub(crate) fn legacy_placeable(record: &Record) -> bool {
    matches!(record.get(L::ORIENTATION), Some(Value::Quaternionf(q)) if *q == [0.0; 4])
        && int(record, CAPACITY) == Some(0)
        && int(record, OBJECT_HEALTH) == Some(0)
        && int(record, 16602) == Some(0)
}

/// The placeables and creatures an area record holds (`AREA_PLACEABLES`, `AREA_CREATURES`).
pub(crate) fn entry_objects(entry: &Record) -> AreaObjects {
    let placeables = list(entry, AREA_PLACEABLES)
        .iter()
        .filter_map(|v| match v {
            Value::Struct(p) => Some(PlaceableSave {
                id: int(p, OBJECT_ID).unwrap_or(0) as u32,
                // An empty tag is the template's name (see `saved_tag`)
                tag: text(p, PLACEABLE_TAG, "placeable tag")
                    .ok()
                    .filter(|t| !t.is_empty())
                    .or_else(|| text(p, TEMPLATE, "placeable template").ok())
                    .unwrap_or_default(),
                template: text(p, TEMPLATE, "placeable template").unwrap_or_default(),
                state: int(p, PLACEABLE_STATE).unwrap_or(0),
                useable: int(p, PLACEABLE_USEABLE).unwrap_or(0),
                active: int(p, OBJECT_ACTIVE).unwrap_or(0),
                health: if legacy_placeable(p) {
                    None
                } else {
                    int(p, OBJECT_HEALTH)
                },
                initial_fields: {
                    let mut fields = Record::new();
                    if !legacy_placeable(p) {
                        for key in INITIAL_PLACEABLE_FIELDS
                            .into_iter()
                            .chain([OBJECT_MAX_HEALTH])
                        {
                            if let Some(value) = p.get(key) {
                                fields.set(key, value.clone());
                            }
                        }
                    }
                    fields
                },
                orientation: match p.get(L::ORIENTATION) {
                    Some(Value::Quaternionf(rotation)) if rotation.iter().any(|&c| c != 0.0) => {
                        Some(*rotation)
                    }
                    _ => None,
                },
                trap_detected: int(p, PLACEABLE_TRAP_DETECTED).is_some_and(|v| v != 0),
                position: vector(p),
                items: container_items(p),
                // A table the reader does not take is no locals, as the loaded object has none it can read back
                variables: script_variables(p).unwrap_or_default(),
            }),
            _ => None,
        })
        .collect();
    let creatures = list(entry, AREA_CREATURES)
        .iter()
        .filter_map(|v| match v {
            Value::Struct(c) => {
                let (stats, saved_currents, modifiers) = stat_values(c);
                Some(CreatureSave {
                    flags: CreatureFlags::read(c),
                    id: int(c, OBJECT_ID).unwrap_or(0) as u32,
                    template: text(c, TEMPLATE, "creature template").unwrap_or_default(),
                    tag: text(c, PLACEABLE_TAG, "creature tag").unwrap_or_default(),
                    active: int(c, OBJECT_ACTIVE).unwrap_or(0),
                    importance: int(c, OBJECT_IMPORTANCE).map(|v| v as i32),
                    rank: int(c, CREATURE_RANK),
                    race: int(c, CREATURE_RACE),
                    // The saved currents of the stats other than health (mana or stamina): what the creature has left
                    currents: saved_currents
                        .into_iter()
                        .filter(|&(stat, _)| stat != HEALTH_STAT)
                        .map(|(stat, value)| (stat, value, false))
                        .collect(),
                    current_health: stat_current(c, HEALTH_STAT),
                    stats,
                    modifiers,
                    position: vector(c),
                    orientation: match c.get(L::ORIENTATION) {
                        Some(Value::Quaternionf(rotation)) if rotation.iter().any(|&v| v != 0.0) => Some(*rotation),
                        _ => None,
                    },
                    group: int(c, GROUP_ID).map(|g| g as i32),
                    team: saved_team(c),
                    looping_animation: int(c, LOOPING_ANIMATION)
                        .and_then(|value| u32::try_from(value).ok()),
                    are_index: int(c, ARE_INDEX).map(|index| index as u32),
                    effects: read_effect_list(c),
                    item_effects: Vec::new(),
                    weapon_set: int(c, EQUIPMENT_ACTIVE_SET).map(|set| set as i32),
                    equipped: equipped_items(c).0,
                    other_set: equipped_items(c).1,
                    gear_ids: gear_ids(c),
                    item_state: equipped_item_states(c),
                    appearance: saved_appearance(c),
                    script: text(c, EVENT_SCRIPT, "creature script")
                        .ok()
                        .filter(|s| !s.is_empty()),
                    variables: script_variables(c).unwrap_or_default(),
                    abilities: ability_lists(c),
                })
            }
            _ => None,
        })
        .collect();
    (placeables, creatures)
}

pub(crate) const AREA_LIST: u32 = 16001;
pub(crate) const AREA_TAG: u32 = 1;
pub(crate) const AREA_PLACEABLES: u32 = 16010;
pub(crate) const AREA_CREATURES: u32 = 16011;
/// `SAVEGAME_AREA_TRIGGERS` (16012): the area's triggers, each with its state (`OBJECT_ACTIVE`) and VarTable.
pub(crate) const AREA_TRIGGERS: u32 = 16012;
pub(crate) const TEMPLATE: u32 = 3;
pub(crate) const PLACEABLE_TAG: u32 = 16222;
pub(crate) const PLACEABLE_STATE: u32 = 16100;
const TRIGGER_GEOMETRY: u32 = 16101;
const PLACEABLE_TRAP_DETECTED: u32 = 16259;
pub(crate) const PLACEABLE_USEABLE: u32 = 16102;
pub(crate) const OBJECT_ACTIVE: u32 = 16201;
/// The engine object id of a record (kGFF4ObjectID, label 23). The real saves' queue names objects by it.
pub(crate) const OBJECT_ID: u32 = 23;
/// `OBJECT_EVENT_SCRIPT` (16221): the script that runs an object's events, when a script set it (else "").
pub(crate) const EVENT_SCRIPT: u32 = 16221;
pub(crate) const OBJECT_HEALTH: u32 = 16251;
pub(crate) const OBJECT_MAX_HEALTH: u32 = 16252;
// Properties written at creation whose native representations the snapshot carries forward.
pub(crate) const INITIAL_PLACEABLE_FIELDS: [u32; 6] = [
    CAPACITY,
    TEAM_ID,
    16250,
    16258,
    L::SAVEGAME_OBJECT_NAME,
    16602,
];
pub(crate) const OBJECT_IMPORTANCE: u32 = 16263;
pub(crate) const CREATURE_RANK: u32 = 16612;
/// `SavegameAreaMinCreatureImportance` of an area record (see [`area_record`]).
pub(crate) const AREA_MIN_CREATURE_IMPORTANCE: u32 = 16020;
/// `SAVEGAME_GROUP_LIST` (16450, under the campaign): the hostile pairs of groups. Each entry is a group
/// (`GROUP_ID`, 16451) and the list of the smaller groups it is hostile to (`GROUP_HOSTILE`, 16452). The real
/// saves hold it (31 entries in Slot_1); the engine keeps each pair under its larger group only (see
/// `group_list`). A creature record's `GROUP_ID` is its runtime group (SetGroupId; 44 templates differ from
/// their blueprint in the real saves).
pub(crate) const GROUP_LIST: u32 = 16450;
pub(crate) const GROUP_ID: u32 = 16451;
pub(crate) const GROUP_HOSTILE: u32 = 16452;
pub(crate) const TEAM_ID: u32 = 16453;
const LOOPING_ANIMATION: u32 = 16256;
/// The looping animation of a dead creature's record (see [`CreatureSave::looping_animation`]).
pub(crate) const DEAD_LOOPING_ANIMATION: u32 = 3;
pub(crate) const CREATURE_RACE: u32 = 16460;
/// The port's own field of a creature record (90003, not in the real saves): the creature's index in the area
/// file's `CreatureList`, or `SPAWNED_INDEX` for a creature a script made at run time. See `plan_creatures`.
pub(crate) const ARE_INDEX: u32 = 90003;
/// The ability every port creature is granted and the saves seldom list (see `area_record`).
const DEFAULT_ABILITY: i32 = 150000;
/// `ARE_INDEX` of a creature made at run time (not an instance of the area file).
pub(crate) const SPAWNED_INDEX: u32 = u32::MAX;
/// The port's flags on a stat entry (`STAT_FLAGS`, 90005, Uint8, not in the real saves): which of the entry's values are
/// absent. The port writes every label on every entry of a stat list, since a list's entries share one template (see
/// `creature_stat_list`), so a value one entry lacks is a flag and not a 0 another entry gave it. A real save's entry
/// has no flags, and all of its values are present.
pub(crate) const STAT_FLAGS: u32 = 90005;
/// The entry has no base (`SAVEGAME_STATPROPERTY_BASE`): the stat's base is derived, and a load sets none.
pub(crate) const STAT_NO_BASE: u8 = 1;
/// The entry has no current (`SAVEGAME_STATPROPERTY_CURRENT`): a load stores none for the stat.
pub(crate) const STAT_NO_CURRENT: u8 = 2;
/// The entry's current is the port's derived value (the maximum, no stored current): a loaded save's current is kept
/// over it (`save_snapshot::merge_stats`).
pub(crate) const STAT_DERIVED: u8 = 4;
/// `SAVEGAME_OBJECT_ITEMS` (16223): a container's items (a list of item records).
pub(crate) const CONTAINER_ITEMS: u32 = 16223;
/// The item's blueprint resref (label 3) and stack size (1002) in a container's list.
pub(crate) const ITEM_TEMPLATE: u32 = 3;
pub(crate) const ITEM_STACK: u32 = 1002;
/// The item's droppable flag (`ItemDroppable`; a Uint8 of 0 or 1 in the real saves, 1 when unset). The body bags take
/// only the droppable items (`death.rs`).
pub(crate) const ITEM_DROPPABLE: u32 = 16224;

/// A position field (`OBJECT_POSITION`, label 4); the origin when the object has none.
fn vector(r: &Record) -> [f32; 3] {
    match r.get(L::POSITION) {
        Some(Value::Vector3f(v)) => *v,
        _ => [0.0; 3],
    }
}

/// A container's items: each item's blueprint, stack size and droppable flag.
fn container_items(r: &Record) -> Vec<(String, i32, i32)> {
    item_stacks(r, CONTAINER_ITEMS)
}

/// The items of the list `label`, each as its blueprint, stack size and droppable flag (a stack of 1 when the record has
/// none).
fn item_stacks(r: &Record, label: u32) -> Vec<(String, i32, i32)> {
    saved_items(r, label)
        .into_iter()
        .map(|(template, stack, _, droppable)| (template, stack, droppable))
        .collect()
}

/// The items of the list `label` with the saved object id of each (label 23; 0 when the record has none) and the
/// droppable flag (16224; 1 when the record has none): the blueprint, the stack size, the id and the flag, in the save's
/// order.
fn saved_items(r: &Record, label: u32) -> Vec<(String, i32, u32, i32)> {
    list(r, label)
        .iter()
        .filter_map(|v| match v {
            Value::Struct(item) => {
                let template = text(item, ITEM_TEMPLATE, "item template").ok()?;
                // An empty template is an empty slot, not an item (a blueprint-less item is nothing the game holds)
                if template.is_empty() {
                    return None;
                }
                let stack = int(item, ITEM_STACK).unwrap_or(1) as i32;
                let id = int(item, OBJECT_ID).unwrap_or(0) as u32;
                let droppable = int(item, ITEM_DROPPABLE).unwrap_or(1) as i32;
                Some((template, stack, id, droppable))
            }
            _ => None,
        })
        .collect()
}

/// The blueprint of a body bag: the placeable the game makes where a creature dies (SpawnBodyBag).
pub const BODY_BAG: &str = "gen_ip_bodybag";

/// Pairs of an area's objects with the saved records of the same template. `pairs` are
/// (object index, saved index); the rest are on either side with no partner.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Matching {
    pub pairs: Vec<(usize, usize)>,
    pub objects_left: Vec<usize>,
    pub saved_left: Vec<usize>,
}

/// Whether two template resrefs name one blueprint, as the save and the port write them: the save's `genlock_axe.utc`
/// and the port's `genlock_axe` (the port's object drops the extension), and resrefs without case. The one compare of
/// templates on the save side, the writer's pairing (`save_snapshot`) and the load's (`match_records`, `plan_creatures`).
pub(crate) fn same_template(a: &str, b: &str) -> bool {
    fn bare(template: &str) -> String {
        let lower = template.to_ascii_lowercase();
        lower
            .strip_suffix(".utc")
            .unwrap_or(lower.as_str())
            .to_string()
    }
    bare(a) == bare(b)
}

/// Match objects (template, position) to saved records (template, position) of the same template (`same_template`),
/// nearest pair first, within `max_dist` metres. Each object and each record is used once.
pub fn match_records(
    objects: &[(&str, [f32; 3])],
    saved: &[(&str, [f32; 3])],
    max_dist: f32,
) -> Matching {
    let mut candidates: Vec<(f32, usize, usize)> = Vec::new();
    for (i, (ot, op)) in objects.iter().enumerate() {
        for (j, (st, sp)) in saved.iter().enumerate() {
            if !same_template(ot, st) {
                continue;
            }
            let d = ((op[0] - sp[0]).powi(2) + (op[1] - sp[1]).powi(2) + (op[2] - sp[2]).powi(2))
                .sqrt();
            if d <= max_dist {
                candidates.push((d, i, j));
            }
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
    let mut object_used = vec![false; objects.len()];
    let mut saved_used = vec![false; saved.len()];
    let mut out = Matching::default();
    for (_, i, j) in candidates {
        if !object_used[i] && !saved_used[j] {
            object_used[i] = true;
            saved_used[j] = true;
            out.pairs.push((i, j));
        }
    }
    out.pairs.sort_unstable();
    out.objects_left = (0..objects.len()).filter(|&i| !object_used[i]).collect();
    out.saved_left = (0..saved.len()).filter(|&j| !saved_used[j]).collect();
    out
}

/// The plan for an area's creatures: which instance is which saved creature, and which instances
/// the save does not have.
///
/// An instance of a template with no saved record left is gone: a killed creature leaves the creature
/// list (its body bag is a placeable, but not every removed creature leaves one). Checked on the real
/// saves: the Ostagar save before its night fight (Slot_2, 127 instances of the area file) and the
/// save after it (Slot_3, 109 records) differ by 20 creatures, and the per-template surplus is exactly
/// those 20 (gaps/saves.md section 20). The match is by template only, so an instance that moved is
/// still matched to its record; the position comes from the record.
///
/// A save of the port names each instance (`ARE_INDEX`), and then the match is exact: the instance with the
/// record's index is that creature, and an instance with no record is gone. Without it, the nearest record of the
/// template wins, and a killed instance that lies nearer to a living creature's saved place takes its record:
/// the dead thug came back alive on a load (see `a_creature_killed_before_the_save_is_not_alive_after_the_load`).
/// The objects are (template, position, index), the index None for a creature made at run time.
pub fn plan_creatures(
    objects: &[(&str, [f32; 3], Option<usize>)],
    saved: &[CreatureSave],
) -> Matching {
    if !saved.iter().any(|c| c.are_index.is_some()) {
        let objects: Vec<(&str, [f32; 3])> = objects.iter().map(|&(t, p, _)| (t, p)).collect();
        let saved: Vec<(&str, [f32; 3])> = saved
            .iter()
            .map(|c| (c.template.as_str(), c.position))
            .collect();
        return match_records(&objects, &saved, f32::INFINITY);
    }
    let mut out = Matching::default();
    let mut object_used = vec![false; objects.len()];
    let mut saved_used = vec![false; saved.len()];
    // The instances of the area file, by their index
    for (j, record) in saved.iter().enumerate() {
        let Some(index) = record.are_index.filter(|&i| i != SPAWNED_INDEX) else {
            continue;
        };
        let found = (0..objects.len()).find(|&i| {
            !object_used[i]
                && objects[i].2 == Some(index as usize)
                && same_template(objects[i].0, &record.template)
        });
        if let Some(i) = found {
            object_used[i] = true;
            saved_used[j] = true;
            out.pairs.push((i, j));
        }
    }
    // The creatures made at run time, by template and distance (no index to name them)
    let free_objects: Vec<usize> = (0..objects.len())
        .filter(|&i| objects[i].2.is_none())
        .collect();
    let free_saved: Vec<usize> = (0..saved.len())
        .filter(|&j| saved[j].are_index == Some(SPAWNED_INDEX))
        .collect();
    let object_refs: Vec<(&str, [f32; 3])> = free_objects
        .iter()
        .map(|&i| (objects[i].0, objects[i].1))
        .collect();
    let saved_refs: Vec<(&str, [f32; 3])> = free_saved
        .iter()
        .map(|&j| (saved[j].template.as_str(), saved[j].position))
        .collect();
    for (a, b) in match_records(&object_refs, &saved_refs, f32::INFINITY).pairs {
        let (i, j) = (free_objects[a], free_saved[b]);
        object_used[i] = true;
        saved_used[j] = true;
        out.pairs.push((i, j));
    }
    out.pairs.sort_unstable();
    out.objects_left = (0..objects.len()).filter(|&i| !object_used[i]).collect();
    out.saved_left = (0..saved.len()).filter(|&j| !saved_used[j]).collect();
    out
}

/// A campaign script variable's value. An object local is `Object`: the save holds it as a Uint32 (the object's id, or
/// 0xFFFFFFFF for OBJECT_INVALID, as `PARTY_STORE_SLOT_*` hold it in the real saves).
#[derive(Debug, Clone, PartialEq)]
pub enum ScriptValue {
    Int(i32),
    Float(f32),
    Str(String),
    Object(u32),
}

/// The save's value of an object local: the object's id, OBJECT_INVALID as 0xFFFFFFFF (the save's form, not 0x7F000000).
pub(crate) fn saved_object_value(id: nwscript::ObjectId) -> u32 {
    if id == nwscript::ObjectId::INVALID {
        u32::MAX
    } else {
        id.0
    }
}

/// The script variables of an object as the save writes them (the same table `script_variables` reads): the
/// int, float, string and object variables, by name. Vectors, locations and the other types have no entry in the
/// save's table and are not written.
pub(crate) fn script_variables_of(
    vars: &nwscript::VariableContainer,
) -> Vec<(String, ScriptValue)> {
    let mut out: Vec<(String, ScriptValue)> = vars
        .entries()
        .into_iter()
        .filter_map(|(name, value)| {
            let value = match value {
                nwscript::Variable::Int(v) => ScriptValue::Int(*v),
                nwscript::Variable::Float(v) => ScriptValue::Float(*v),
                nwscript::Variable::String(s) => ScriptValue::Str(s.clone()),
                nwscript::Variable::Object(id) => ScriptValue::Object(saved_object_value(*id)),
                _ => return None,
            };
            Some((name.to_string(), value))
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The locals a save holds for an object, set on it (`set_var`): a load gives the object the values the save has. A value
/// set this way is saved by the next save even at the blueprint's default (pass 473), as the save held it.
fn set_saved_locals(object: &mut crate::world::Object, vars: &[(String, ScriptValue)]) {
    for (name, value) in vars {
        object.set_var(name.clone(), script_variable(value));
    }
}

/// The script variables as the save's table (`SCRIPT_VARS`, 17000): a struct of entries keyed by index, each a
/// record of its name (17001) and its value (17003). The reader is [`script_variables`].
pub(crate) fn script_variables_table(vars: &[(String, ScriptValue)]) -> Record {
    let mut table = Record::new();
    for (i, (name, value)) in vars.iter().enumerate() {
        let mut entry = Record::new();
        entry.set(SCRIPT_VAR_NAME, Value::String(name.clone()));
        let value = match value {
            ScriptValue::Int(v) => Value::Sint32(*v),
            ScriptValue::Float(v) => Value::Float32(*v),
            ScriptValue::Str(s) => Value::String(s.clone()),
            ScriptValue::Object(v) => Value::Uint32(*v),
        };
        entry.set(SCRIPT_VAR_VALUE, value);
        table.set(i as u32, Value::Struct(entry));
    }
    table
}

/// The campaign's script variables: a generic of entries, each a record of its name (17001) and its
/// value (17003: an integer, a float or a string).
fn script_variables(campaign: &Record) -> Result<Vec<(String, ScriptValue)>> {
    let table = match campaign.get(SCRIPT_VARS) {
        Some(Value::Generic(t) | Value::Struct(t)) => t,
        Some(_) => {
            return Err(Error::Format(
                "save: the script variables are not a table".into(),
            ))
        }
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for (_, entry) in table.fields() {
        let Value::Struct(entry) = entry else {
            return Err(Error::Format(
                "save: a script variable is not a record".into(),
            ));
        };
        let name = text(entry, SCRIPT_VAR_NAME, "script variable name")?;
        let value = match entry.get(SCRIPT_VAR_VALUE) {
            Some(Value::Sint32(v)) => ScriptValue::Int(*v),
            Some(Value::Uint32(v)) => ScriptValue::Object(*v),
            Some(Value::Float32(v)) => ScriptValue::Float(*v),
            Some(Value::String(s)) => ScriptValue::Str(s.clone()),
            other => {
                return Err(Error::Format(format!(
                    "save: script variable {name} has value {other:?}"
                )))
            }
        };
        out.push((name, value));
    }
    Ok(out)
}

/// The number of plot records in the plot store (16400 in the party list).
fn plot_entry_count(party: &Record) -> usize {
    match party.get(PLOT_MANAGER) {
        Some(Value::Struct(manager)) => list(manager, PLOT_LIST).len(),
        _ => 0,
    }
}

/// `SCRIPTVARTABLE` (17000) and its entries' name and value labels.
pub(crate) const SCRIPT_VARS: u32 = 17000;
pub(crate) const SCRIPT_VAR_NAME: u32 = 17001;
pub(crate) const SCRIPT_VAR_VALUE: u32 = 17003;

/// Read what a save puts into the session.
pub fn restore_from_tree(root: &Record) -> Result<Restore> {
    let campaign = record(root, L::SAVEGAME_CAMPAIGN, "SAVEGAME_CAMPAIGN")?;
    let area = text(campaign, CURRENT_AREA, "CAMPAIGN_CIF_ENTRY_AREA")?;

    let player = record(root, L::SAVEGAME_PLAYERCHAR, "SAVEGAME_PLAYERCHAR")?;
    let hero_record = record(player, L::SAVEGAME_PLAYERCHAR_CHAR, "PLAYERCHAR_CHAR")?;
    let hero = member(hero_record, "hero")?;

    let party = record(root, L::SAVEGAME_PARTYLIST, "SAVEGAME_PARTYLIST")?;
    let mut companions = Vec::new();
    let mut summons = Vec::new();
    let mut in_camp = Vec::new();
    let mut pooled = Vec::new();
    let approvals = approval_list(party);
    let with_approval = |record: &Record, path: &str| -> Result<Member> {
        let mut m = member(record, path)?;
        if let Some(&(approval, description)) = approvals.get(&m.id) {
            m.approval = Some(approval);
            m.approval_description = description;
        }
        Ok(m)
    };
    for item in list(party, POOL) {
        let Value::Struct(record) = item else {
            return Err(Error::Format("save: a pool member is not a record".into()));
        };
        // The active party: status 1 (ACTIVE) and 7 (LOCKEDACTIVE, Oghren at the Anvil, Alistair at the
        // Landsmeet). 2 is the camp (`CAMP_STATUS`); 3 is neither, a pool member (`POOL_STATUS`).
        match int(record, PARTY_MEMBER) {
            Some(s) if ACTIVE_STATUS.contains(&s) => {
                let m = with_approval(record, "companion")?;
                if m.summoner.is_some() {
                    summons.push(m);
                } else {
                    companions.push(m);
                }
            }
            Some(CAMP_STATUS) => in_camp.push(with_approval(record, "camp companion")?),
            Some(POOL_STATUS) => pooled.push(with_approval(record, "pool member")?),
            _ => {}
        }
    }

    let stores = saved_stores(root, &area);
    let waypoint_notes = saved_waypoint_notes(root, &area);
    let money = int(party, L::SAVEGAME_MONEY)
        .ok_or_else(|| Error::Format("save: money is not an integer".into()))?;
    // The plot items are a list of their own (16211); they come back as backpack items (the port's model), after the
    // backpack's, so the new items (16290) that name them map to the items the load made.
    let mut saved_backpack = saved_items(party, L::SAVEGAME_BACKPACK);
    let plot_items = saved_items(party, L::SAVEGAME_PLOTITEMS);
    let plot_ids: Vec<u32> = plot_items.iter().map(|&(_, _, id, _)| id).collect();
    saved_backpack.extend(plot_items);
    let backpack: Vec<(String, i32, i32)> = saved_backpack
        .iter()
        .map(|(template, stack, _, droppable)| (template.clone(), *stack, *droppable))
        .collect();
    let backpack_ids: Vec<u32> = saved_backpack.iter().map(|&(_, _, id, _)| id).collect();
    let new_items: Vec<u32> = list(party, PARTY_NEW_ITEM_LIST)
        .iter()
        .filter_map(|v| match v {
            Value::Struct(entry) => int(entry, NEW_ITEM_ID).map(|id| id as u32),
            _ => None,
        })
        .collect();
    let equipment = templates(hero_record, EQUIPMENT_ITEMS);
    let plots = plot_flags(party)?;
    let plot_entries = plot_entry_count(party);
    let variables = script_variables(campaign)?;
    let (placeables, creatures) = area_objects(root, &area);
    let area_variables = current_area_entry(root, &area)
        .map(script_variables)
        .transpose()?
        .unwrap_or_default();
    // The world map is a field of the campaign record (SAVEGAME_CAMPAIGN, as the real saves lay it out)
    let mut world_map_gui_status = 0;
    let mut world_map_paths = std::collections::BTreeMap::new();
    let mut world_map_last_pin = None;
    let mut world_map_primary_tag = None;
    let mut world_map_secondary = None;
    let mut world_map_history = std::collections::BTreeMap::new();
    let mut world_map_recent = std::collections::BTreeSet::new();
    let mut world_map_object_ids = Vec::new();
    let mut world_map_other_states = Vec::new();
    let mut world_map_locations = std::collections::BTreeMap::new();
    if let Some(Value::Struct(world_map) | Value::Generic(world_map)) =
        campaign.get(L::SAVEGAME_WORLDMAP)
    {
        world_map_last_pin = int(world_map, L::SAVEGAME_WORLDMAP_LAST_PIN).map(|i| i as u32);
        world_map_gui_status = int(world_map, L::SAVEGAME_WORLDMAP_GUI_STATUS).unwrap_or(0) as i32;
        if let Some(Value::String(tag)) = world_map.get(L::SAVEGAME_WORLDMAP_PRIMARY) {
            world_map_primary_tag = Some(tag.clone());
        }
        if let Some(Value::String(tag)) = world_map.get(L::SAVEGAME_WORLDMAP_SECONDARY) {
            world_map_secondary = Some(tag.clone());
        }
        for entry in list(world_map, L::SAVEGAME_WORLDMAP_MAPS) {
            let (Value::Struct(map) | Value::Generic(map)) = entry else {
                continue;
            };
            let Some(Value::String(tag)) = map.get(L::SAVEGAME_WORLDMAP_MAP_NAME) else {
                continue;
            };
            if map.get(L::SAVEGAME_WORLDMAP_TRAVEL_PATH).is_some()
                || map.get(L::SAVEGAME_WORLDMAP_POINTS).is_some()
            {
                let points = |field| {
                    list(map, field)
                        .iter()
                        .filter_map(|v| {
                            let (Value::Struct(p) | Value::Generic(p)) = v else {
                                return None;
                            };
                            let x = float_or_int(p.get(L::SAVEGAME_WORLDMAP_POINT_X))?;
                            let y = float_or_int(p.get(L::SAVEGAME_WORLDMAP_POINT_Y))?;
                            Some((f64::from(x), f64::from(y)))
                        })
                        .collect::<Vec<_>>()
                };
                let mut path = points(L::SAVEGAME_WORLDMAP_TRAVEL_PATH);
                let before = path.len();
                path.extend(points(L::SAVEGAME_WORLDMAP_POINTS));
                world_map_paths.insert(
                    tag.clone(),
                    crate::world_map::TravelPath {
                        points: path,
                        before,
                    },
                );
            }
            if let Some(Value::String(area)) = map.get(L::SAVEGAME_WORLDMAP_MAP_AREA) {
                world_map_locations.insert(tag.clone(), area.clone());
            }
            if let Some(id) = int(map, OBJECT_ID).filter(|&id| id > 0) {
                world_map_object_ids.push((tag.clone(), id as u32));
            }
            for pin in list(map, L::SAVEGAME_WORLDMAP_PINS) {
                let (Value::Struct(pin) | Value::Generic(pin)) = pin else {
                    continue;
                };
                let Some(Value::String(pin_tag)) = pin.get(L::SAVEGAME_WORLDMAP_PIN_TAG) else {
                    continue;
                };
                if let Some(last) = int(pin, L::SAVEGAME_WORLDMAP_PIN_LAST_STATE) {
                    let activated = int(pin, L::SAVEGAME_WORLDMAP_PIN_SEEN).unwrap_or(0) != 0;
                    world_map_history.insert(
                        pin_tag.to_ascii_lowercase(),
                        crate::world_map::PinHistory {
                            last_state: last as i32,
                            activated,
                        },
                    );
                }
                if int(pin, L::SAVEGAME_WORLDMAP_PIN_RECENT).unwrap_or(0) != 0 {
                    world_map_recent.insert(pin_tag.to_ascii_lowercase());
                }
                if let Some(id) = int(pin, OBJECT_ID).filter(|&id| id > 0) {
                    world_map_object_ids.push((pin_tag.clone(), id as u32));
                }
                if tag != crate::world_map::WIDE_OPEN_WORLD_MAP {
                    if let Some(state) = int(pin, L::SAVEGAME_WORLDMAP_PIN_STATE) {
                        world_map_other_states.push((pin_tag.to_ascii_lowercase(), state as i32));
                    }
                }
            }
        }
    }
    let world_map_states = world_map_states(campaign);
    let world_map_primary = world_map_primary(campaign);
    let hostile_pairs = hostile_pairs_of(campaign);

    let area_saved = current_area_entry(root, &area).is_some();
    let area_id = current_area_entry(root, &area)
        .and_then(|a| int(a, OBJECT_ID))
        .map(|id| id as u32);
    let mut other_areas = saved_areas(root);
    other_areas.remove(&area);
    let mut other_area_variables = saved_area_variables(root);
    other_area_variables.remove(&area);
    let mut other_area_triggers = saved_area_triggers(root);
    let triggers = other_area_triggers.remove(&area).unwrap_or_default();
    let bearers = std::iter::once(&hero)
        .chain(&companions)
        .chain(&summons)
        .map(|m| (m.id, &m.effects))
        .chain(creatures.iter().map(|c| (c.id, &c.effects)))
        .flat_map(|(bearer, effects)| {
            effects
                .iter()
                .filter(|e| e.kind == 5)
                .filter_map(move |e| e.objects.first().map(|zone| (zone.0, bearer)))
        })
        .collect();
    let zones = current_area_entry(root, &area)
        .map(|entry| crate::save_aoe::zones_of_area(entry, &bearers))
        .unwrap_or_default();
    let party_leader = int(party, L::SAVEGAME_PARTY_LEADER)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|&id| id != 0);
    let selected_character = int(party, 16270)
        .and_then(|id| u32::try_from(id).ok())
        .filter(|&id| id != 0);
    let mut raw = RawRecords {
        player: Some(player.clone()),
        party: Some(party.clone()),
        characters: std::collections::BTreeMap::new(),
        tree: Some(root.clone()),
    };
    raw.characters.insert(hero.id, hero_record.clone());
    for item in list(party, POOL) {
        if let Value::Struct(record) = item {
            if let Some(id) = int(record, OBJECT_ID) {
                raw.characters.insert(id as u32, record.clone());
            }
        }
    }
    Ok(Restore {
        played_seconds: int(player, L::SAVEGAME_PLAYER_TIME_PLAYED),
        campaign_resource: match campaign.get(L::SAVEGAME_CAMPAIGN_RESOURCE) {
            Some(Value::String(uid)) => uid.clone(),
            _ => String::new(),
        },
        area,
        party_leader,
        selected_character,
        raw,
        events: save_events::read_queue(root),
        saved_clock_ms: saved_clock(root),
        other_areas,
        other_area_variables,
        hero,
        companions,
        summons,
        in_camp,
        pooled,
        money: money as i32,
        backpack,
        backpack_ids,
        plot_ids,
        new_items,
        equipment,
        plots,
        plot_entries,
        variables,
        area_variables,
        placeables,
        creatures,
        area_saved,
        area_id,
        world_map_states,
        world_map_history,
        world_map_recent,
        world_map_object_ids,
        world_map_other_states,
        world_map_gui_status,
        world_map_paths,
        world_map_last_pin,
        world_map_primary_tag,
        world_map_secondary,
        world_map_locations,
        world_map_primary,
        hostile_pairs,
        triggers,
        other_area_triggers,
        zones,
        approval_order: approval_entries(party),
        heard_lines: list(party, PARTY_SEEN_LINES)
            .iter()
            .filter_map(|v| int_of(v).and_then(|n| u32::try_from(n).ok()))
            .collect(),
        unread_codex: match party.get(PLOT_MANAGER) {
            Some(Value::Struct(manager)) => list(manager, PLOT_UNREAD)
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        },
        recipes: list(party, PARTY_RECIPES)
            .iter()
            .filter_map(|v| int_of(v).and_then(|n| i32::try_from(n).ok()))
            .collect(),
        stores,
        waypoint_notes,
    })
}

/// The hostile pairs of groups, as the campaign's `SAVEGAME_GROUP_LIST` holds them: each pair is listed under its larger
/// group, as the smaller one, in that group's entry. The engine orders the groups as unsigned ints, so group -1
/// (0xFFFFFFFF) is the largest and a pair with -1 is listed under -1 (the real saves: entry 4294967295 lists [4]). The
/// group ids and the lists are Uint32, as the real saves hold them. An entry per larger group, in order. `known` are
/// the groups the loaded save listed: a group with no hostile pair keeps its entry with an empty list, as the real
/// saves hold them (Slot_5: groups 0 and 52, `SavegameGroupHostiles` `[]`; pass 667 found the writer dropped them).
pub(crate) fn group_list(pairs: &[(i32, i32)], known: &[u32]) -> Value {
    let mut under: std::collections::BTreeMap<u32, Vec<u32>> = std::collections::BTreeMap::new();
    for &group in known {
        under.entry(group).or_default();
    }
    for &(a, b) in pairs {
        let (a, b) = (a as u32, b as u32);
        under.entry(a.max(b)).or_default().push(a.min(b));
    }
    let entries = under
        .into_iter()
        .map(|(group, hostile)| {
            let mut entry = Record::new();
            entry.set(GROUP_ID, Value::Uint32(group));
            let items = hostile.into_iter().map(Value::Uint32).collect();
            entry.set(
                GROUP_HOSTILE,
                Value::List(aurora::gff4::FieldType::Uint32, items),
            );
            Value::Struct(entry)
        })
        .collect();
    Value::List(aurora::gff4::FieldType::Struct, entries)
}

/// The group ids the campaign's group list has an entry for (see [`group_list`]), hostile pairs or not.
pub(crate) fn group_ids_of(campaign: &Record) -> Vec<u32> {
    list(campaign, GROUP_LIST)
        .iter()
        .filter_map(|item| match item {
            Value::Struct(entry) => int(entry, GROUP_ID).map(|g| g as u32),
            _ => None,
        })
        .collect()
}

/// The hostile pairs the campaign's group list holds (see [`group_list`]). Empty for a save without one.
fn hostile_pairs_of(campaign: &Record) -> Vec<(i32, i32)> {
    let mut pairs = Vec::new();
    for item in list(campaign, GROUP_LIST) {
        let Value::Struct(entry) = item else {
            continue;
        };
        let Some(group) = int(entry, GROUP_ID) else {
            continue;
        };
        if let Some(Value::List(_, items)) = entry.get(GROUP_HOSTILE) {
            for hostile in items.iter().filter_map(int_of) {
                pairs.push((hostile as i32, group as i32));
            }
        }
    }
    pairs
}

/// The pin states of the Wide Open World (`wide_open_world`) in the save's world map (`SAVEGAME_WORLDMAP`):
/// one entry per pin tag. Empty when the save has no world map (a save before the map was opened).
fn world_map_states(root: &Record) -> Vec<(String, i32)> {
    let Some(Value::Struct(world_map) | Value::Generic(world_map)) = root.get(L::SAVEGAME_WORLDMAP)
    else {
        return Vec::new();
    };
    world_map_pins(world_map, "wide_open_world")
}

/// The alternate map the save's world map has as primary (label 16781, `SAVEGAME_WORLDMAP_PRIMARY`) with its pin states.
fn world_map_primary(root: &Record) -> Option<(crate::world_map::AltMap, Vec<(String, i32)>)> {
    let (Value::Struct(world_map) | Value::Generic(world_map)) = root.get(L::SAVEGAME_WORLDMAP)?
    else {
        return None;
    };
    let Some(Value::String(name)) = world_map.get(L::SAVEGAME_WORLDMAP_PRIMARY) else {
        return None;
    };
    Some((
        crate::world_map::AltMap::from_tag(name)?,
        world_map_pins(world_map, name),
    ))
}

/// The pin states by tag of the map `name` in a world map record.
fn world_map_pins(world_map: &Record, name: &str) -> Vec<(String, i32)> {
    let mut states = Vec::new();
    for item in list(world_map, L::SAVEGAME_WORLDMAP_MAPS) {
        let (Value::Struct(map) | Value::Generic(map)) = item else {
            continue;
        };
        if !matches!(map.get(L::SAVEGAME_WORLDMAP_MAP_NAME), Some(Value::String(n)) if n == name) {
            continue;
        }
        for pin in list(map, L::SAVEGAME_WORLDMAP_PINS) {
            let (Value::Struct(pin) | Value::Generic(pin)) = pin else {
                continue;
            };
            let (Some(Value::String(tag)), Some(state)) = (
                pin.get(L::SAVEGAME_WORLDMAP_PIN_TAG),
                int(pin, L::SAVEGAME_WORLDMAP_PIN_STATE),
            ) else {
                continue;
            };
            states.push((tag.clone(), state as i32));
        }
    }
    states
}

/// The set plot flags of the party's plot manager (16400): one record per plot, with its GUID
/// (16402) and four flag words (16403..16406). See [`Restore::plots`].
fn plot_flags(party: &Record) -> Result<Vec<(String, Vec<i64>)>> {
    let Some(Value::Struct(manager)) = party.get(PLOT_MANAGER) else {
        return Ok(Vec::new());
    };
    let mut plots = Vec::new();
    for item in list(manager, PLOT_LIST) {
        let Value::Struct(plot) = item else {
            return Err(Error::Format("save: a plot record is not a record".into()));
        };
        let guid = text(plot, PLOT_GUID, "plot GUID")?;
        let mut bits = Vec::new();
        for (word, label) in [16403u32, 16404, 16405, 16406].into_iter().enumerate() {
            let value = int(plot, label).unwrap_or(0) as u32;
            for bit in 0..32 {
                if value >> bit & 1 != 0 {
                    bits.push((word * 32 + bit) as i64);
                }
            }
        }
        if !bits.is_empty() {
            plots.push((guid, bits));
        }
    }
    Ok(plots)
}

/// A stat value as a float: a float field, or an integer one (some saves store whole numbers as integers).
fn float_or_int(value: Option<&Value>) -> Option<f32> {
    match value? {
        Value::Float32(v) => Some(*v),
        other => int_of(other).map(|v| v as f32),
    }
}

pub(crate) fn member(r: &Record, path: &str) -> Result<Member> {
    let template = text(r, L::TEMPLATERESREF, &format!("{path}.TEMPLATERESREF"))?;
    let position = match r.get(L::POSITION) {
        Some(Value::Vector3f(v)) => *v,
        _ => return Err(Error::Format(format!("save: {path} has no position"))),
    };
    let orientation = match r.get(L::ORIENTATION) {
        Some(Value::Vector4f(v) | Value::Quaternionf(v)) => *v,
        _ => return Err(Error::Format(format!("save: {path} has no orientation"))),
    };
    let (stats, currents, modifiers) = stat_values(r);
    let (equipped, other_set) = equipped_items(r);
    let active = int(r, EQUIPMENT_ACTIVE_SET).unwrap_or(0);
    let mut equipped_ids = Vec::new();
    let mut other_set_ids = Vec::new();
    for (slot, set, id) in gear_ids(r) {
        if is_worn(slot, i64::from(set), active) {
            equipped_ids.push((slot, id));
        } else {
            other_set_ids.push((slot, id));
        }
    }
    let (carried, carried_ids) = saved_items(r, PORT_CARRIED)
        .into_iter()
        .map(|(template, stack, id, droppable)| ((template, stack, droppable), id))
        .unzip();
    let id = int(r, OBJECT_ID).unwrap_or(0) as u32;
    let effects = read_effect_list(r);
    Ok(Member {
        id,
        follower_state: int(r, PARTY_MEMBER).map(|state| state as i32),
        follower_substate: int(r, PARTY_MEMBER_SUBSTATE).unwrap_or(0) as i32,
        follower_locked: int(r, PARTY_MEMBER_LOCKED).unwrap_or(0) != 0,
        follow_party_leader: int(r, PARTY_MEMBER_FOLLOW).unwrap_or(1) != 0,
        summoner: summoner_of(id, &effects),
        template,
        position,
        orientation,
        stats,
        current: currents,
        modifiers,
        abilities: ability_list(r),
        quickslots: quickslots_of(r),
        heroic: heroic_list(r, crate::das::label::SAVEGAME_HEROIC_STATS),
        heroic_party: heroic_list(r, crate::das::label::SAVEGAME_HEROIC_PARTY_STATS),
        name: object_name(r),
        head_morph: byte_list(r, L::SAVEGAME_HEAD_MORPH),
        equipped,
        equipped_ids,
        other_set_ids,
        worn_visuals: worn_visual_rows(r),
        worn_item_rows: worn_item_visual_rows(r),
        item_state: equipped_item_states(r),
        weapon_set: int(r, EQUIPMENT_ACTIVE_SET).unwrap_or(0) as i32,
        carried,
        carried_ids,
        other_set,
        tactics: tactics_of(r),
        tactic_presets: tactic_presets_of(r),
        variables: script_variables(r)?,
        gender: match r.get(L::SAVEGAME_APPEARANCE) {
            Some(Value::Struct(look)) => int(look, L::SAVEGAME_APPEARANCE_GENDER).map(|g| g as u32),
            _ => None,
        },
        race: int(r, L::CREATURE_RACE).map(|v| v as u32),
        rank: int(r, CREATURE_RANK).map(|v| v as i32),
        effects,
        appearance: saved_appearance(r),
        approval: None,
        approval_description: None,
    })
}

/// The party's approval list as object id -> (approval, talk string StringRef); the entries without an id or a value
/// are left out.
fn approval_list(party: &Record) -> std::collections::BTreeMap<u32, (i32, Option<u32>)> {
    approval_entries(party)
        .into_iter()
        .map(|e| (e.id, (e.approval, e.description)))
        .collect()
}

/// The party's approval list in the save's order (see [`SavedApproval`]); an entry without an id or a value is left out.
pub(crate) fn approval_entries(party: &Record) -> Vec<SavedApproval> {
    list(party, PARTY_APPROVAL_LIST)
        .iter()
        .filter_map(|entry| match entry {
            Value::Struct(entry) => {
                let id = int(entry, APPROVAL_OBJECT)?;
                let approval = int(entry, APPROVAL_VALUE)? as i32;
                let description = match entry.get(APPROVAL_TEXT) {
                    Some(Value::TlkString(strref, _)) if *strref != 0 => Some(*strref),
                    _ => None,
                };
                Some(SavedApproval {
                    id: u32::try_from(id).ok()?,
                    approval,
                    description,
                })
            }
            _ => None,
        })
        .collect()
}

/// The appearance row a record holds (`PORT_APPEARANCE`). The port writes the label on every record of a creature list,
/// 0 where there is no row (a row is above 0, as `SetAppearanceType` gives one), so a record with none reads as None.
pub(crate) fn saved_appearance(r: &Record) -> Option<i32> {
    int(r, PORT_APPEARANCE)
        .filter(|&row| row > 0)
        .map(|row| row as i32)
}

/// The worn items of a creature record, as (slot, template, droppable), and the other weapon set's, as (slot, template,
/// stack, droppable).
type EquippedSplit = (Vec<(u32, String, i32)>, Vec<(u32, String, i32, i32)>);

/// Whether an item of a creature record is worn, given its `POSITION` (slot, set): the items of the active set are, and
/// so is any item outside the weapon slots (the armour and the accessories are shared, and the real saves hold them in
/// the active set: 706 of 706 in the 21 saves).
fn is_worn(slot: u32, set: i64, active: i64) -> bool {
    set == active || !slot::WEAPON_SET.contains(&slot)
}

/// The object ids of a creature record's equipment items, as (slot, weapon set, id) (`CreatureSave::gear_ids`). An item with
/// no id (or id 0) is not listed.
fn gear_ids(r: &Record) -> Vec<(u32, i32, u32)> {
    list(r, EQUIPMENT_ITEMS)
        .iter()
        .filter_map(|item| {
            let Value::Struct(item) = item else {
                return None;
            };
            let Some(Value::Vector3f(at)) = item.get(L::POSITION) else {
                return None;
            };
            let id = int(item, OBJECT_ID)? as u32;
            (id != 0).then_some((at[0].max(0.0) as u32, at[1].round() as i32, id))
        })
        .collect()
}

/// The equipped items of a creature record (`SAVEGAME_EQUIPMENT_ITEMS`, each with a template and a position), split by
/// weapon set. An item's `POSITION` is (slot, set, 0): the real saves keep the second weapon set's weapons beside the
/// first's (Slot_12's hero has a bow in set 1 beside a sword in set 0, and Leliana her bow beside her daggers). The worn
/// items are the active set's (`SAVEGAME_EQUIPMENT_ACTIVE_SET`, 0 when none) and the armour; the weapons of the other set
/// come back as the other set's, at their slots, with their stack size (see [`is_worn`]). Each carries its droppable flag
/// (16224, 1 when the record has none).
fn equipped_items(r: &Record) -> EquippedSplit {
    let active = int(r, EQUIPMENT_ACTIVE_SET).unwrap_or(0);
    let mut worn = Vec::new();
    let mut other = Vec::new();
    for item in list(r, EQUIPMENT_ITEMS) {
        let Value::Struct(item) = item else {
            continue;
        };
        let Some(Value::String(template)) = item.get(L::TEMPLATERESREF) else {
            continue;
        };
        let Some(Value::Vector3f(at)) = item.get(L::POSITION) else {
            continue;
        };
        let slot = at[0].max(0.0) as u32;
        let set = at[1].round() as i64;
        let droppable = int(item, ITEM_DROPPABLE).unwrap_or(1) as i32;
        if is_worn(slot, set, active) {
            worn.push((slot, template.clone(), droppable));
        } else {
            let stack = int(item, ITEM_STACK).unwrap_or(1) as i32;
            other.push((slot, template.clone(), stack, droppable));
        }
    }
    (worn, other)
}

/// An item's material (16230) and its property ids and powers (1013 and 1014, parallel lists) in a save.
pub(crate) const ITEM_MATERIAL: u32 = 16230;
pub(crate) const ITEM_PROPERTY_IDS: u32 = 1013;
pub(crate) const ITEM_PROPERTY_POWERS: u32 = 1014;
pub(crate) const ITEM_SUBITEMS: u32 = 1019;

/// What the record of a creature holds of its worn items of the active weapon set and its armour (see [`SavedItem`]),
/// in the order of the equipment list.
pub(crate) fn equipped_item_states(r: &Record) -> Vec<SavedItem> {
    let active = int(r, EQUIPMENT_ACTIVE_SET).unwrap_or(0);
    let mut states = Vec::new();
    for item in list(r, EQUIPMENT_ITEMS) {
        let Value::Struct(item) = item else {
            continue;
        };
        let Some(Value::Vector3f(at)) = item.get(L::POSITION) else {
            continue;
        };
        let slot = at[0].max(0.0) as u32;
        if !is_worn(slot, at[1].round() as i64, active) {
            continue;
        }
        states.push(item_state(item, slot));
    }
    states
}

fn item_state(item: &Record, slot: u32) -> SavedItem {
    let numbers = |item: &Record, label: u32| -> Vec<i32> {
        list(item, label)
            .iter()
            .filter_map(int_of)
            .map(|n| n as i32)
            .collect()
    };
    let ids = numbers(item, ITEM_PROPERTY_IDS);
    let powers = numbers(item, ITEM_PROPERTY_POWERS);
    SavedItem {
        slot,
        base_cost: int(item, 1021).map(|cost| cost as i32),
        material: int(item, ITEM_MATERIAL).map(|m| m as i32),
        properties: ids.into_iter().zip(powers).collect(),
        runes: list(item, ITEM_SUBITEMS)
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        stack: int(item, ITEM_STACK).unwrap_or(1) as i32,
        vfx: int(item, ITEM_VFX_PROPERTY).map_or(NO_ITEM_PROPERTY, |v| v as i32),
    }
}

/// The `vfx_base` rows of the visual effects (`EFFECT_TYPE_VISUALEFFECT`, 4) that a creature record's worn items hold.
/// An item's effect list is the one a creature has (`EFFECT_LIST`, 16623, the same label): the item applies it while it
/// is worn, and the save records it there with the item as its creator (a flaming axe, Slot_4: row 1067 from its
/// crystal upgrade's on-hit ability 4001). The worn items are the active set's (see [`equipped_items`]), so a stowed or
/// carried item's visual is not in the list; nor is an item with no visual.
pub(crate) fn worn_visual_rows(r: &Record) -> Vec<i32> {
    worn_item_visual_rows(r)
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect()
}

/// The visual rows of each worn item of the active weapon set, by its slot (`POSITION` x), for the items that hold
/// one (see [`worn_visual_rows`]).
pub(crate) fn worn_item_visual_rows(r: &Record) -> Vec<(u32, Vec<i32>)> {
    let active = int(r, EQUIPMENT_ACTIVE_SET).unwrap_or(0);
    let mut items = Vec::new();
    for item in list(r, EQUIPMENT_ITEMS) {
        let Value::Struct(item) = item else {
            continue;
        };
        let Some(Value::Vector3f(at)) = item.get(L::POSITION) else {
            continue;
        };
        if !is_worn(at[0].max(0.0) as u32, at[1].round() as i64, active) {
            continue;
        }
        let rows: Vec<i32> = read_effect_list(item)
            .into_iter()
            .filter(|effect| effect.kind == VISUAL_EFFECT)
            .filter_map(|effect| effect.integers.first().copied().filter(|&row| row > 0))
            .collect();
        if !rows.is_empty() {
            items.push((at[0].round() as u32, rows));
        }
    }
    items
}

/// The tactics block of a creature record (see [`TACTICS`]) for `list`, as `tactics_of` reads it back.
///
/// The field types are the real saves' (pass 712, Slot_5): the enabled flag and the target a byte, the condition a Uint16, the
/// command and its ability Sint32, and the entry's two unused ints and two strings. The block holds its enabled switch
/// (16823, 1 in all 182 tactics blocks of the 21 real saves): without it, and with the character's has-a-table flag at 0, the
/// original dropped the port's table and wrote its own default one (the new companions and the hero of the origin chains).
fn tactic_entries(rows: &[Tactic], previous: Option<&Record>) -> Value {
    let saved = previous.map_or(&[][..], |record| list(record, TACTIC_LIST));
    let entries: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if let Some(Value::Struct(entry)) = saved.get(i) {
                if read_tactic_entry(entry) == *t {
                    return Value::Struct(entry.clone());
                }
            }
            let mut e = Record::new();
            e.set(TACTIC_UNUSED_A, Value::Uint32(0));
            e.set(TACTIC_UNUSED_B, Value::Uint32(0));
            e.set(TACTIC_ENABLED, Value::Uint8(t.enabled as u8));
            e.set(TACTIC_TARGET, Value::Uint8(t.target_type as u8));
            e.set(TACTIC_CONDITION, Value::Uint16(t.condition as u16));
            e.set(TACTIC_COMMAND, Value::Sint32(t.command));
            e.set(TACTIC_ABILITY, Value::Sint32(t.command_param));
            e.set(TACTIC_TEXT_A, Value::String(String::new()));
            e.set(TACTIC_TEXT_B, Value::String(String::new()));
            Value::Struct(e)
        })
        .collect();
    Value::List(aurora::gff4::FieldType::Struct, entries)
}

pub(crate) fn tactics_block(
    rows: &[Tactic],
    presets: Option<&TacticPresets>,
    previous: Option<&Record>,
) -> Record {
    let mut block = Record::new();
    block.set(
        TACTICS_ENABLED,
        Value::Uint8(u8::from(presets.is_none_or(|p| p.enabled))),
    );
    block.set(TACTIC_LIST, tactic_entries(rows, previous));
    if let Some(preset) = presets {
        block.set(TACTIC_MODIFIED, Value::Uint8(u8::from(preset.modified)));
        block.set(TACTIC_PRESET_KIND, Value::Uint8(preset.kind as u8));
        block.set(TACTIC_PRESET_INDEX, Value::Uint8(preset.index as u8));
        if let Some(ids) = &preset.available {
            block.set(
                TACTIC_PRESET_IDS,
                Value::List(
                    aurora::gff4::FieldType::Uint8,
                    ids.iter().map(|&id| Value::Uint8(id as u8)).collect(),
                ),
            );
        }
        let previous_slots = previous.map_or(&[][..], |old| list(old, TACTIC_CUSTOM_SLOTS));
        let custom = preset
            .custom
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let previous = match previous_slots.get(i) {
                    Some(Value::Struct(r)) => Some(r),
                    _ => None,
                };
                let mut entry = previous.cloned().unwrap_or_else(Record::new);
                entry.set(TACTIC_LIST, tactic_entries(slot, previous));
                Value::Struct(entry)
            })
            .collect();
        block.set(
            TACTIC_CUSTOM_SLOTS,
            Value::List(aurora::gff4::FieldType::Struct, custom),
        );
    }
    block
}

/// The tactic entries of a creature record (see [`TACTICS`]), in the save's order. An entry missing
/// a field reads it as 0.
pub(crate) fn tactics_of(r: &Record) -> Vec<Tactic> {
    let Some(Value::Struct(block)) = r.get(TACTICS) else {
        return Vec::new();
    };
    read_tactic_entries(block)
}

pub(crate) fn tactic_presets_of(r: &Record) -> Option<TacticPresets> {
    let Value::Struct(block) = r.get(TACTICS)? else {
        return None;
    };
    let mut preset = TacticPresets {
        enabled: int(block, TACTICS_ENABLED).unwrap_or(1) != 0,
        ..Default::default()
    };
    if block.get(TACTIC_PRESET_IDS).is_some() {
        preset.available = Some(
            byte_list(block, TACTIC_PRESET_IDS)
                .into_iter()
                .map(i32::from)
                .collect(),
        );
    }
    if block.get(TACTIC_MODIFIED).is_some() {
        preset.modified = int(block, TACTIC_MODIFIED) != Some(0);
        preset.kind = int(block, TACTIC_PRESET_KIND).unwrap_or(0) as i32;
        preset.index = int(block, TACTIC_PRESET_INDEX).unwrap_or(0) as usize;
        preset.custom = list(block, TACTIC_CUSTOM_SLOTS)
            .iter()
            .filter_map(|v| match v {
                Value::Struct(slot) => Some(read_tactic_entries(slot)),
                _ => None,
            })
            .collect();
    }
    Some(preset)
}

fn read_tactic_entries(block: &Record) -> Vec<Tactic> {
    list(block, TACTIC_LIST)
        .iter()
        .filter_map(|entry| {
            let Value::Struct(entry) = entry else {
                return None;
            };
            Some(read_tactic_entry(entry))
        })
        .collect()
}

fn read_tactic_entry(entry: &Record) -> Tactic {
    let field = |label| int(entry, label).unwrap_or(0) as i32;
    Tactic {
        enabled: field(TACTIC_ENABLED) == 1,
        target_type: field(TACTIC_TARGET),
        condition: field(TACTIC_CONDITION),
        command: field(TACTIC_COMMAND),
        command_param: field(TACTIC_ABILITY),
        ..Default::default()
    }
}

/// The bytes of a list field of unsigned bytes (empty when absent or of another kind).
fn byte_list(r: &Record, label: u32) -> Vec<u8> {
    match r.get(label) {
        Some(Value::List(_, items)) => items
            .iter()
            .filter_map(|v| match v {
                Value::Uint8(b) => Some(*b),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Put the head a save holds into `data` (the appearance of the hero's blueprint): its head parts and
/// tints are the morph's, which replace the blueprint's default head. A `MORP` that does not parse
/// leaves the appearance as it is. Returns whether the head was set.
pub fn apply_head_morph(data: &mut AppearanceData, morph: &[u8]) -> bool {
    let Ok(head) = crate::morph::HeadMorph::parse(morph) else {
        return false;
    };
    data.head_nodes = head.styled_nodes();
    data.head_parts = head.parts;
    data.head_tints = head.tint_files;
    data.head_morph.clear();
    true
}

/// `SAVEGAME_OBJECT_NAME` (16255): the name the creature was given. The real saves store it as a
/// talk string (a reference and its cached text), so the text is the name. A string is taken too.
fn object_name(r: &Record) -> Option<String> {
    match r.get(L::SAVEGAME_OBJECT_NAME)? {
        Value::TlkString(_, text) | Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

/// The `TEMPLATERESREF` of each record in a list.
fn templates(r: &Record, label: u32) -> Vec<String> {
    list(r, label)
        .iter()
        .filter_map(|item| match item {
            Value::Struct(item) => match item.get(L::TEMPLATERESREF) {
                Some(Value::String(s)) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn list(r: &Record, label: u32) -> &[Value] {
    match r.get(label) {
        Some(Value::List(_, items)) => items,
        _ => &[],
    }
}

fn record<'a>(r: &'a Record, label: u32, path: &str) -> Result<&'a Record> {
    match r.get(label) {
        Some(Value::Struct(s) | Value::Generic(s)) => Ok(s),
        _ => Err(Error::Format(format!(
            "save: {path} ({label}) is missing or not a record"
        ))),
    }
}

fn text(r: &Record, label: u32, path: &str) -> Result<String> {
    match r.get(label) {
        Some(Value::String(s)) => Ok(s.clone()),
        _ => Err(Error::Format(format!(
            "save: {path} ({label}) is missing or not a string"
        ))),
    }
}

pub(crate) fn int_of(value: &Value) -> Option<i64> {
    Some(match value {
        Value::Uint8(v) => i64::from(*v),
        Value::Sint8(v) => i64::from(*v),
        Value::Uint16(v) => i64::from(*v),
        Value::Sint16(v) => i64::from(*v),
        Value::Uint32(v) => i64::from(*v),
        Value::Sint32(v) => i64::from(*v),
        Value::Uint64(v) => i64::try_from(*v).ok()?,
        Value::Sint64(v) => *v,
        _ => return None,
    })
}

fn int(r: &Record, label: u32) -> Option<i64> {
    int_of(r.get(label)?)
}

/// The ability ids of a creature record: the talents (`SAVEGAME_ABILITIES`, 16306), the spells (`SAVEGAME_SPELLS`,
/// 16305) and the skills (`SAVEGAME_SKILLS`, 16307) of its stat sheet (16209), each in the save's order. The lists
/// follow the ability's AbilityType (see `save_snapshot`): a mage has its abilities in the spell list and no talents.
fn ability_list(r: &Record) -> Vec<i32> {
    ability_lists(r).all().collect()
}

/// The three ability lists of a creature record's stat sheet, as they are saved.
pub(crate) fn ability_lists(r: &Record) -> SavedAbilities {
    let Some(Value::Struct(sheet)) = r.get(L::SAVEGAME_CREATURE_STATS) else {
        return SavedAbilities::default();
    };
    let ids = |label: u32| -> Vec<i32> {
        match sheet.get(label) {
            Some(Value::List(_, items)) => items
                .iter()
                .filter_map(int_of)
                .map(|id| id as i32)
                .collect(),
            _ => Vec::new(),
        }
    };
    SavedAbilities {
        talents: ids(L::SAVEGAME_ABILITIES),
        spells: ids(L::SAVEGAME_SPELLS),
        skills: ids(L::SAVEGAME_SKILLS),
        listed: Vec::new(),
    }
}

/// A heroic accomplishment list of a creature record's stat sheet (`16351` or `16352`): each entry's index (`16353`, the row of
/// `heroicstats.gda` / `heroicpartystats.gda`) and value (`16300`).
fn heroic_list(r: &Record, label: u32) -> Vec<(usize, f32)> {
    let Some(Value::Struct(sheet)) = r.get(L::SAVEGAME_CREATURE_STATS) else {
        return Vec::new();
    };
    let entries: Vec<&Value> = match sheet.get(label) {
        Some(Value::List(_, items)) => items.iter().collect(),
        Some(Value::Struct(list) | Value::Generic(list)) => {
            list.fields().iter().map(|(_, v)| v).collect()
        }
        _ => return Vec::new(),
    };
    entries
        .into_iter()
        .filter_map(|entry| match entry {
            Value::Struct(e) => Some((
                int(e, L::SAVEGAME_STATPROPERTY_INDEX)? as usize,
                float_or_int(e.get(L::SAVEGAME_STATPROPERTY_BASE))?,
            )),
            _ => None,
        })
        .collect()
}

/// The quickbar of a creature record (`SAVEGAME_QUICKSLOTS` in its stat sheet, pass 447): the slot (`SAVEGAME_QUICKSLOT_NUMBER`,
/// 0-based), the ability and the item's template (`SAVEGAME_QUICKSLOT_ITEM_TAG`, empty for an ability) of each entry. None
/// when the record has no list.
fn quickslots_of(r: &Record) -> Option<Vec<SavedSlot>> {
    let Some(Value::Struct(sheet)) = r.get(L::SAVEGAME_CREATURE_STATS) else {
        return None;
    };
    let entries: Vec<&Value> = match sheet.get(L::SAVEGAME_QUICKSLOTS)? {
        Value::List(_, items) => items.iter().collect(),
        Value::Generic(table) => table.fields().iter().map(|(_, v)| v).collect(),
        _ => return None,
    };
    let slots = entries
        .into_iter()
        .filter_map(|entry| {
            let Value::Struct(e) = entry else {
                return None;
            };
            let slot = int(e, L::SAVEGAME_QUICKSLOT_NUMBER)? as i32;
            let item = match e.get(L::SAVEGAME_QUICKSLOT_ITEM_TAG) {
                Some(Value::String(tag)) => tag.clone(),
                _ => String::new(),
            };
            let ability = int(e, L::SAVEGAME_QUICKSLOT_ABILITY).unwrap_or(0) as i32;
            Some(SavedSlot {
                slot,
                ability,
                item,
            })
        })
        .collect();
    Some(slots)
}

impl World {
    /// The creature loader restores the member state then the three follower entry fields
    /// (0x6bebd1 to 0x6bec8e). Older port saves can lack the entry fields.
    fn restore_follower_settings(&mut self, id: ObjectId, member: &Member, raw: &RawRecords) {
        if let Some(active) = raw
            .characters
            .get(&member.id)
            .and_then(|r| int(r, OBJECT_ACTIVE))
        {
            if let Some(object) = self.object_mut(id) {
                object.active = active != 0;
            }
        }
        if let (Some(name), Some(object)) = (&member.name, self.object_mut(id)) {
            object.name.clone_from(name);
        }
        if let Some(rank) = member.rank {
            self.game.set_int(id, "Rank", rank);
        }
        if let Some(state) = member.follower_state {
            self.game.set_int(id, "FollowerState", state);
        }
        self.game
            .set_int(id, "FollowerSubState", member.follower_substate);
        self.game
            .set_int(id, "FollowerLocked", i32::from(member.follower_locked));
        self.game.set_int(
            id,
            "FollowPartyLeader",
            i32::from(member.follow_party_leader),
        );
    }

    /// Put a restored save into the session. `pc` is the hero object, which the module has
    /// created; the companions are added to the party by template. Money is set to the save's
    /// amount, and the backpack and equipment are created from their templates. The hero and companions
    /// resume at their saved transforms, including a companion selected as the party leader.
    ///
    /// Returns a warning for each companion that could not be added (summoned creatures, which
    /// are saved as party members too, have no companion blueprint). Those do not stop the load.
    pub fn apply_restore(&mut self, pc: ObjectId, restore: &Restore) -> Result<Vec<String>> {
        self.play_clock =
            crate::events::GameClock::from_seconds(restore.played_seconds.unwrap_or(0));
        let mut warnings = Vec::new();
        self.ensure_creature(pc);
        self.restore_follower_settings(pc, &restore.hero, &restore.raw);
        if let Some(hero) = self.object_mut(pc) {
            hero.position = restore.hero.position;
            hero.orientation = restore.hero.orientation;
        }
        if restore.hero.id != 0 {
            self.saved_ids.insert(restore.hero.id, pc);
        }
        // The records the save held: the next save carries the fields the port has no model of through them
        // (`save_snapshot::over_base`). Each character's is kept by its world id once it is restored (below).
        self.loaded = crate::save_snapshot::Loaded {
            player: restore.raw.player.clone(),
            party: restore.raw.party.clone(),
            characters: Default::default(),
            movements: Default::default(),
            waiting_abilities: Default::default(),
            tree: restore.raw.tree.clone(),
            modeled_zones: Default::default(),
            pending_effect_creators: Some(Vec::new()),
        };
        // The loaded version record already carries this flag. Discard any pending script
        // write from the previous session when another save is opened in this world.
        self.game.set_int(crate::game_state::GLOBAL, "CheatUsed", 0);
        self.game.journal.loading_records = None;
        self.restore_exploration_map();
        // The look goes back into the next save written from this session (save_snapshot)
        self.hero_look = crate::save_snapshot::HeroLook {
            head_morph: restore.hero.head_morph.clone(),
            gender: restore.hero.gender,
            race: restore.hero.race,
        };
        // The hero is built from `default_player`, whose race is not the save's: the scripts' GetCreatureRacialType
        // must answer the race the save holds (the elf and dwarf lines, pass 415)
        if let (Some(race), Some(record)) = (restore.hero.race, self.rules.creatures.get_mut(&pc)) {
            record.race = race as i32;
        }
        // Early Rust saves omitted class-derived combat rows. The original restores an absent
        // attack or defense base as zero even for a hero whose class has a nonzero starting base.
        for stat in [crate::rules::tables::ATTACK, crate::rules::tables::DEFENSE] {
            if !restore.hero.stats.iter().any(|&(id, _)| id == stat) {
                self.rules.set_base(pc, stat, 0.0);
            }
        }
        for &(stat, base) in &restore.hero.stats {
            // An attribute cannot have a negative base: a save that holds one was written by an older port build,
            // whose UpdateCreatureProperty wrote the stun's -1000 into the base. It is kept as saved, not patched.
            if crate::rules::tables::ATTRIBUTES.contains(&stat) && base < 0.0 {
                warnings.push(format!(
                    "saved base of attribute {stat} is {base}: corrupt data from an older port build (not patched)"
                ));
            }
            self.rules.set_base(pc, stat, base);
        }
        for &(stat, current) in &restore.hero.current {
            self.rules.restore_current(pc, stat, current);
        }
        for &ability in &restore.hero.abilities {
            self.grant_ability(pc, ability);
        }
        // The quickbar the save holds (pass 447): the slots it names, not a bar built from the abilities
        if let Some(slots) = &restore.hero.quickslots {
            self.restore_quickbar(pc, slots);
        }
        self.restore_heroic(pc, &restore.hero.heroic, &restore.hero.heroic_party);
        // The party's approval list as the save held it: the next save writes its entries in this order, and keeps those
        // of companions the party is not holding (see `save_snapshot`).
        self.approvals.clone_from(&restore.approval_order);
        // The other areas' records are kept, so that the next save writes them too
        self.visited_areas = restore.other_areas.clone();
        self.saved_keyed_areas = restore.other_areas.keys().cloned().collect();
        self.visited_triggers = restore.other_area_triggers.clone();
        self.visited_area_vars = restore
            .other_area_variables
            .iter()
            .map(|(name, vars)| {
                let vars = vars
                    .iter()
                    .map(|(n, v)| (n.clone(), script_variable(v)))
                    .collect();
                (name.clone(), vars)
            })
            .collect();
        // The save's primary map (the city gates' Denerim climax map, the Deep Roads' underground map) is the primary again:
        // the area's load event that sets it does not run on a load. Its pin states, like the Wide Open World's, replace
        // the ones the scripts set when the area loaded (the save is the later state)
        let primary = restore.world_map_primary.as_ref();
        if let Some((alt, _)) = primary {
            let resources = self.resources.clone();
            crate::world_map::set_primary_map_for_scripts(
                self.world_map_mut(),
                &resources,
                Some(*alt),
            );
        }
        if restore
            .world_map_primary_tag
            .as_deref()
            .unwrap_or("")
            .is_empty()
            && self.variant == crate::da2::GameVariant::Origins
            && self
                .campaign_resource
                .eq_ignore_ascii_case(self.variant.campaign_uid())
            && restore.world_map_locations.is_empty()
        {
            // Old Rust saves could omit the entire map manager. Retail rebuilds its maps
            // from MAPO definitions, initially with no primary or secondary selected.
            self.script.ui.world_map.register_base_maps(&self.resources);
        } else {
            self.world_map_mut()
                .selected_primary
                .clone_from(&restore.world_map_primary_tag);
        }
        self.script.ui.world_map.gui_status = restore.world_map_gui_status;
        self.script.ui.world_map_gui = restore.world_map_gui_status != 0;
        if let Some(tag) = restore.world_map_secondary.as_deref() {
            self.world_map_mut().secondary =
                crate::world_map::map_handle(tag).and_then(crate::world_map::map_tag_of_handle);
        }
        self.world_map_mut()
            .player_locations
            .clone_from(&restore.world_map_locations);
        self.world_map_mut().restore_saved_states(
            &restore.world_map_states,
            primary.map_or(&[][..], |(_, pins)| &pins[..]),
        );
        let world_map = &mut self.script.ui.world_map;
        world_map.history.clone_from(&restore.world_map_history);
        world_map.paths.clone_from(&restore.world_map_paths);
        world_map.last_pin = restore.world_map_last_pin;
        world_map.selected_pin = None;
        world_map.recent.clone_from(&restore.world_map_recent);
        world_map
            .saved_alt
            .extend(restore.world_map_other_states.iter().cloned());
        if !restore.world_map_object_ids.is_empty() {
            crate::world_map::load_primary_for_scripts(world_map, &self.resources);
            for (tag, saved) in &restore.world_map_object_ids {
                if let Some(id) =
                    crate::world_map::map_handle(tag).or_else(|| world_map.script_pin(tag))
                {
                    self.saved_ids.insert(*saved, id);
                }
            }
        }
        if let Some(preset) = &restore.hero.tactic_presets {
            self.ai.presets.insert(pc, preset.clone());
        }
        self.ai.set_tactics(pc, restore.hero.tactics.clone());
        if crate::tactics::tactics_log_enabled() {
            eprintln!(
                "[tactics] restored hero {pc:?} entries {}: {}",
                restore.hero.tactics.len(),
                restore
                    .hero
                    .tactics
                    .iter()
                    .map(|t| format!(
                        "{}:{}:{}:{}:{}",
                        t.enabled as i32, t.target_type, t.condition, t.command, t.command_param
                    ))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        let have = self.party_gold();
        if restore.money >= have {
            self.give_party_gold(restore.money - have);
        } else {
            self.spend_party_gold(have - restore.money);
        }
        let area_entry = restore
            .raw
            .tree
            .as_ref()
            .and_then(|tree| current_area_entry(tree, &restore.area));
        let bindings = self.waypoint_id_bindings(area_entry);
        self.saved_ids.extend(bindings);
        self.restore_waypoint_notes(&restore.waypoint_notes);
        let additional_creatures = self.restore_area_objects(restore, &mut warnings);
        // The backpack's items come back with new ids, so the saved ones are mapped to them: the party's new items
        // are the mapped ones. A restore marks nothing new by itself (`put_in_backpack`), so the saved list decides.
        for (index, (template, stack, droppable)) in restore.backpack.iter().enumerate() {
            if let Some(item) = self.create_saved_item(pc, template, *stack, *droppable) {
                self.put_in_backpack(item);
                if let Some(&saved) = restore.backpack_ids.get(index).filter(|&&id| id != 0) {
                    self.saved_ids.insert(saved, item);
                    // A plot item the save listed in 16211 stays one (its blueprint may not say so).
                    if restore.plot_ids.contains(&saved) {
                        if let Some(object) = self.object_mut(item) {
                            object.overrides.plot = Some(true);
                        }
                    }
                }
            }
        }
        // The worn items keep their saved slots (the hero's, and each companion's below)
        self.clear_inventory(pc);
        self.set_weapon_set(pc, restore.hero.weapon_set);
        // Wearing an item queues its blueprint's visual (`worn_visuals_changed`); the restore plays the saved list's
        // instead (`restore_item_visuals`), so what the wear queued is dropped
        let queued = self.worn_visual_changes.len();
        for (slot, template, droppable) in &restore.hero.equipped {
            match self.restore_worn_item(pc, template, *slot, *droppable) {
                Some(item) => {
                    self.keep_worn_rows(item, &restore.hero.worn_item_rows, *slot);
                    self.map_worn_item(&restore.hero.equipped_ids, *slot, item);
                    if let Some(state) = restore.hero.item_state.iter().find(|s| s.slot == *slot) {
                        self.restore_item_state(item, state);
                    }
                }
                None => warnings.push(format!("equipment {template} is not worn")),
            }
        }
        self.worn_visual_changes.truncate(queued);
        self.restore_member_other_set(pc, &restore.hero, &mut warnings);
        // The carried items go back to their holder, not to the backpack (the hero's, and each companion's below)
        self.restore_carried_items(pc, &restore.hero, &mut warnings);
        let active = restore.companions.iter().map(|c| (c, Join::Active));
        let camp = restore.in_camp.iter().map(|c| (c, Join::Camp));
        let pooled = restore.pooled.iter().map(|c| (c, Join::Pool));
        // The summons come after the companions, so that the creature that made one is restored first (its id is mapped)
        let summons = restore.summons.iter().map(|c| (c, Join::Summon));
        let mut characters: Vec<(ObjectId, &Member)> = Vec::new();
        for (companion, join) in active.chain(camp).chain(pooled).chain(summons) {
            let added = match join {
                Join::Active => self.add_follower(&companion.template),
                Join::Camp => self.add_in_camp_follower(&companion.template),
                Join::Pool => self.add_to_pool(&companion.template),
                Join::Summon => {
                    // A summoner the save does not name (or one that was not restored) makes it the hero's
                    let summoner = companion
                        .summoner
                        .and_then(|s| self.saved_ids.get(&s).copied())
                        .unwrap_or(pc);
                    self.add_summon(&companion.template, summoner)
                }
            };
            let id = match added {
                Ok(id) => id,
                Err(e) => {
                    warnings.push(format!("companion {}: {e}", companion.template));
                    continue;
                }
            };
            self.restore_follower_settings(id, companion, &restore.raw);
            self.ensure_creature(id);
            self.clear_inventory(id);
            self.set_weapon_set(id, companion.weapon_set);
            if companion.id != 0 {
                self.saved_ids.insert(companion.id, id);
            }
            // The companion's locals as the save held them (pass 476): the object is the one the scripts read, and the
            // next save writes what it holds (`save_snapshot::character_record`)
            if let Some(object) = self.object_mut(id) {
                for (name, value) in &companion.variables {
                    object.set_var(name.clone(), script_variable(value));
                }
            }

            let queued = self.worn_visual_changes.len();
            for (slot, template, droppable) in &companion.equipped {
                if let Some(item) = self.restore_worn_item(id, template, *slot, *droppable) {
                    self.keep_worn_rows(item, &companion.worn_item_rows, *slot);
                    self.map_worn_item(&companion.equipped_ids, *slot, item);
                    if let Some(state) = companion.item_state.iter().find(|s| s.slot == *slot) {
                        self.restore_item_state(item, state);
                    }
                }
            }
            self.worn_visual_changes.truncate(queued);
            self.restore_member_other_set(id, companion, &mut warnings);
            self.restore_carried_items(id, companion, &mut warnings);
            for &(stat, base) in &companion.stats {
                self.rules.set_base(id, stat, base);
            }
            for &(stat, current) in &companion.current {
                self.rules.restore_current(id, stat, current);
            }
            // In five original F5 controls the restored Animate Dead summon starts with both
            // UTC talents, followed by the extra saved talents. Spawn-script additions are lost.
            if !companion.abilities.is_empty() {
                if let Some(creature) = self.rules.creatures.get_mut(&id) {
                    creature.abilities.clear();
                    if matches!(join, Join::Summon) {
                        creature
                            .abilities
                            .extend_from_slice(&creature.blueprint_abilities);
                    }
                }
            }
            for &ability in &companion.abilities {
                self.grant_ability(id, ability);
            }
            if let Some(slots) = &companion.quickslots {
                self.restore_quickbar(id, slots);
            }
            self.restore_heroic(id, &companion.heroic, &companion.heroic_party);
            // A save with no tactics for the companion keeps the list its AI package gave it when it joined
            // (`join_party`), instead of overwriting it with an empty list. The saved list wins when there is one.
            if let Some(preset) = &companion.tactic_presets {
                self.ai.presets.insert(id, preset.clone());
            }
            if !companion.tactics.is_empty() {
                self.ai.set_tactics(id, companion.tactics.clone());
            }
            if crate::tactics::tactics_log_enabled() {
                let list = self.ai.tactics(id);
                eprintln!(
                    "[tactics] restored companion {id:?} {} preset {} entries {} (saved {}): {}",
                    companion.template,
                    self.ai.preset_id(id),
                    list.len(),
                    companion.tactics.len(),
                    list.iter()
                        .map(|t| format!(
                            "{}:{}:{}:{}:{}",
                            t.enabled as i32,
                            t.target_type,
                            t.condition,
                            t.command,
                            t.command_param
                        ))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            // The companion's blueprint gives it creature_core, the script the engine gives a creature that is never
            // hired. The save holds no script name for it, so the hire's script is set again: a saved companion was
            // hired, and its events go to player_core (see `party::HIRED_SCRIPT`).
            if let Some(object) = self.object_mut(id) {
                object.position = companion.position;
                object.orientation = companion.orientation;
                object.script = Some(HIRED_SCRIPT.to_string());
            }
            characters.push((id, companion));
        }
        // The effects come back once every character of the save is in place, so a creator among them is found
        // (`saved_ids`): the hero, then the companions.
        self.restore_effects(pc, &restore.hero.effects, restore.hero.appearance);
        self.restore_visuals(pc, &restore.hero.effects);
        self.restore_item_visuals(pc, &restore.hero.worn_visuals);
        // The saved modifiers come after them: each is the save's total less what the effects and items give now.
        for stat in [
            crate::rules::tables::ATTACK,
            crate::rules::tables::DEFENSE,
            crate::rules::tables::SPELL_POWER,
        ] {
            if !restore.hero.modifiers.iter().any(|&(id, _)| id == stat) {
                self.rules.restore_modifier(pc, stat, 0.0);
            }
        }
        for &(stat, modifier) in &restore.hero.modifiers {
            self.rules.restore_modifier(pc, stat, modifier);
        }
        for &(id, companion) in &characters {
            self.restore_effects(id, &companion.effects, companion.appearance);
            self.restore_visuals(id, &companion.effects);
            self.restore_item_visuals(id, &companion.worn_visuals);
            for &(stat, modifier) in &companion.modifiers {
                self.rules.restore_modifier(id, stat, modifier);
            }
        }
        // The leader cell (0x636180 in the engine's restore) holds the object the save named, once that
        // object is restored: the hero, or a companion added above.
        if let Some(leader) = restore.party_leader {
            if let Some(&id) = self.saved_ids.get(&leader) {
                self.script.party_leader = Some(id);
            }
        }
        // The controlled character is the selection (`party_leader`, the camera's and the followers' lead)
        if let Some(&id) = restore
            .selected_character
            .and_then(|saved| self.saved_ids.get(&saved))
        {
            self.select_members(&[id]);
        }
        // The saved area object (the queue's 50009 loop targets it) is the area entered now
        if let (Some(saved), Some(area)) = (restore.area_id, self.current_area) {
            self.saved_ids.insert(saved, area);
        }
        // The party's new items, by their saved ids (`saved_ids`: the backpack's and the worn items' new objects). A new
        // item that the hero or a companion wears keeps its mark too.
        self.rules.new_items = restore
            .new_items
            .iter()
            .filter_map(|saved| self.saved_ids.get(saved).copied())
            .collect();
        // Each character's record is kept by its world id (the companions have one now), for the next save
        let active = self.party();
        for (saved, record) in &restore.raw.characters {
            if let Some(&id) = self.saved_ids.get(saved) {
                if active.contains(&id) {
                    self.restore_saved_commands(id, record);
                }
                self.restore_perception_flags(id, PerceptionFlags::read(record));
                self.loaded.characters.insert(id, record.clone());
            }
        }
        // The party's backpack capacity (16226) is the leader's MaxInventory, which the scripts set and the port's
        // backpack reads (`inventory::max_backpack`): the save's value goes back to the leader (else the hero).
        let owner = self.script.party_leader.unwrap_or(pc);
        if let Some(capacity) = restore.raw.party.as_ref().and_then(|p| int(p, CAPACITY)) {
            if capacity > 0 {
                self.game.set_int(owner, "MaxInventory", capacity as i32);
            }
        }
        // Party UI flags (exe reader 0x637d50, each only when present): the picker's GUI status 16274 (what
        // `SetPartyPickerGUIStatus` set), the quickbar lock 16292 and the backpack sort 16299.
        if let Some(party) = restore.raw.party.as_ref() {
            if let Some(status) = int(party, PARTY_PICKER_STATUS) {
                self.set_party_picker_status(status as i32);
            }
            if let Some(locked) = int(party, QUICKBAR_LOCKED) {
                self.script.ui.quickbar_locked = locked != 0;
            }
            if let Some(sort) = int(party, BACKPACK_SORT) {
                self.set_backpack_sort(sort);
            }
        }
        self.restore_zones(&restore.zones, (pc, restore.hero.position), &mut warnings);
        self.relink_saved_effect_creators();
        // Object locals hold save-file IDs. Resolve them after the creatures, companions, items
        // and zones are all present, including an enemy's AI_THREAT_TARGET and the module's leader.
        let module = self.ensure_module();
        self.relink_saved_object_locals(module, &restore.variables);
        if let Some(area) = self.current_area() {
            self.relink_saved_object_locals(area, &restore.area_variables);
        }
        let roster = std::iter::once(&restore.hero)
            .chain(&restore.companions)
            .chain(&restore.summons)
            .chain(&restore.in_camp)
            .chain(&restore.pooled);
        for (id, vars) in roster
            .map(|m| (m.id, &m.variables))
            .chain(restore.creatures.iter().map(|c| (c.id, &c.variables)))
            .chain(restore.placeables.iter().map(|p| (p.id, &p.variables)))
        {
            if let Some(&owner) = self.saved_ids.get(&id) {
                self.relink_saved_object_locals(owner, vars);
            }
        }
        // The native area loader spawns the higher-detail supplement from the ARE.
        // Those creatures have no incoming event records; their SPAWN handlers already
        // queued their own work while the area was built.
        let now = self.now();
        let new_events: Vec<_> = if additional_creatures.is_empty() {
            Vec::new()
        } else {
            self.queue
                .delayed_entries()
                .into_iter()
                .filter(|(_, p)| {
                    additional_creatures.contains(&p.event.recipient())
                        || additional_creatures.contains(&p.event.caller)
                })
                .map(|(due, p)| (due.saturating_sub(now), p.clone()))
                .collect()
        };
        self.requeue_saved_events(&restore.events, restore.saved_clock_ms, &mut warnings);
        for (remaining, pending) in new_events {
            self.queue
                .push_delayed(self.now().saturating_add(remaining), pending);
        }
        self.restore_army_hud();
        if let Some(tree) = &restore.raw.tree {
            self.restore_item_fields(tree);
        }
        // Default projectiles are absent from the save but present in the original
        // equipment repository on load, even on the inactive bow in Denerim.
        // Include reserves and summons whose gear was restored above.
        for owner in std::iter::once(pc).chain(characters.iter().map(|&(id, _)| id)) {
            self.restore_default_ammunition(owner);
        }
        // Early writers saved the full outfit without its set bonus. The original
        // reconstructs both effects on loading the Vigil's Keep Warden. An owner
        // EQUIP callback makes player_core evaluate every occupied slot together.
        // Keep valid saved effects (including their original creators and IDs).
        if !restore
            .hero
            .effects
            .iter()
            .any(|effect| effect.ability == 200253)
        {
            let set_piece = self.equipped_of(pc).into_iter().find(|&(_, item)| {
                matches!(
                    self.object(item).and_then(|o| o.vars.get("ITEM_SET")),
                    Some(Variable::Int(set)) if *set > 0
                )
            });
            if let Some((slot, item)) = set_piece {
                self.fire_equipment_at_owner(EventType::EQUIP, pc, item, slot as i32);
            }
        }
        Ok(warnings)
    }

    fn restore_carried_items(
        &mut self,
        owner: ObjectId,
        member: &Member,
        warnings: &mut Vec<String>,
    ) {
        for (index, (template, stack, droppable)) in member.carried.iter().enumerate() {
            if let Some(item) = self.create_saved_item(owner, template, *stack, *droppable) {
                if let Some(&saved) = member.carried_ids.get(index).filter(|&&id| id != 0) {
                    self.saved_ids.insert(saved, item);
                }
            } else {
                warnings.push(format!("carried item {template} is not made"));
            }
        }
    }

    fn restore_member_other_set(
        &mut self,
        owner: ObjectId,
        member: &Member,
        warnings: &mut Vec<String>,
    ) {
        self.restore_other_set(owner, &member.other_set, warnings);
        for (slot, item) in self.other_set_of(owner) {
            self.map_worn_item(&member.other_set_ids, slot, item);
        }
    }

    /// Map the saved identity of an item in the indicated equipment set and slot.
    fn map_worn_item(&mut self, equipped_ids: &[(u32, u32)], slot: u32, item: ObjectId) {
        if let Some(&(_, saved)) = equipped_ids.iter().find(|(s, _)| *s == slot) {
            self.saved_ids.insert(saved, item);
        }
    }

    /// Give a restored worn item the visual rows its saved record holds (the item in `slot`), set after it is worn so
    /// that wearing it queues nothing: the restored visual (`restore_item_visuals`) plays it.
    fn keep_worn_rows(&mut self, item: ObjectId, rows: &[(u32, Vec<i32>)], slot: u32) {
        // The save's list is the truth for a worn item (an upgrade's on-hit property replaces the blueprint's), so an
        // item the save records no visual for keeps none of its blueprint's
        let kept = rows
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default();
        self.set_item_visual_rows(item, kept);
    }

    /// The creature's active weapon set, as the save holds it (`SAVEGAME_EQUIPMENT_ACTIVE_SET`). The worn items are
    /// restored by slot already; this keeps `GetActiveWeaponSet` and the next save's set the same as the save's.
    fn set_weapon_set(&mut self, owner: ObjectId, set: i32) {
        if let Some(creature) = self.rules.creatures.get_mut(&owner) {
            creature.weapon_set = Some(set);
        }
    }

    /// The gear an area creature holds as its save records it (`equipped`, `other_set`, `weapon_set`): the worn items and
    /// the other set's weapons are the saved ones, and the saved set is the one in use. An item the spawn gave that the
    /// save holds in the same slot, with the same template, stays (with its own properties and id); the rest of the
    /// spawn's gear comes off, and the saved items the spawn did not give are made in their slots (the worn ones) or
    /// stowed in theirs (the other set's). The carried items stay (the save's carried list is not restored for an area
    /// creature). The visuals the wears queue stay, as the spawn's do: no saved worn rows are played for an area creature.
    fn restore_area_gear(
        &mut self,
        owner: ObjectId,
        saved: &CreatureSave,
        ids: Option<&std::collections::HashMap<u32, u32>>,
        warnings: &mut Vec<String>,
    ) {
        let mut spawned_worn = self.equipped_of(owner);
        let mut spawned_other = self.other_set_of(owner);
        let mut worn_to_make: Vec<(u32, String, i32)> = Vec::new();
        for (slot, template, droppable) in &saved.equipped {
            match spawned_worn
                .iter()
                .position(|&(s, item)| s == *slot && self.resref_of(item) == template.as_str())
            {
                Some(i) => {
                    let (_, kept) = spawned_worn.remove(i);
                    self.game.set_int(kept, "ItemDroppable", *droppable);
                }
                None => worn_to_make.push((*slot, template.clone(), *droppable)),
            }
        }
        let mut stowed_to_make: Vec<(u32, String, i32, i32)> = Vec::new();
        for (slot, template, stack, droppable) in &saved.other_set {
            match spawned_other
                .iter()
                .position(|&(s, item)| s == *slot && self.resref_of(item) == template.as_str())
            {
                Some(i) => {
                    let (_, kept) = spawned_other.remove(i);
                    self.set_item_stack(kept, *stack);
                    self.game.set_int(kept, "ItemDroppable", *droppable);
                }
                None => stowed_to_make.push((*slot, template.clone(), *stack, *droppable)),
            }
        }
        for (_, item) in spawned_worn.into_iter().chain(spawned_other) {
            if let Some(inventory) = self.inventory_mut(owner) {
                inventory.take(item);
            }
            self.remove(item);
        }
        for (slot, template, droppable) in &worn_to_make {
            if self
                .restore_worn_item(owner, template, *slot, *droppable)
                .is_none()
            {
                warnings.push(format!("equipment {template} is not worn"));
            }
        }
        // Each worn item, kept from the spawn or made, takes what the save holds of it (material, property powers, stack,
        // the VFX property the save shows: the port's own `ItemCurrentVFX`, which the writer reads before the on-hit one)
        for (slot, item) in self.equipped_of(owner) {
            if let Some(state) = saved.item_state.iter().find(|s| s.slot == slot) {
                self.restore_item_state(item, state);
                self.set_item_stack(item, state.stack);
                self.game.set_int(item, "ItemCurrentVFX", state.vfx);
            }
        }
        self.restore_other_set(owner, &stowed_to_make, warnings);
        if let Some(set) = saved.weapon_set {
            self.set_weapon_set(owner, set);
        }
        let active = self.active_weapon_set_of(owner) as i64;
        let worn = self.equipped_of(owner);
        let stowed = self.other_set_of(owner);
        for &(slot, set, id) in &saved.gear_ids {
            let items = if is_worn(slot, i64::from(set), active) {
                &worn
            } else {
                &stowed
            };
            if let (Some(saved_id), Some((_, item))) =
                (saved_id_of(ids, id), items.iter().find(|(s, _)| *s == slot))
            {
                self.saved_ids.insert(saved_id, *item);
            }
        }
        // The writer omits generated projectiles from both sets. Recreate them
        // after matching saved items, on first load and on area revisits.
        self.restore_default_ammunition(owner);
    }

    /// Match the saved objects that scripts and effects can refer to, even when
    /// the area loader instantiated them in a different order.
    fn waypoint_id_bindings(&self, area: Option<&Record>) -> Vec<(u32, ObjectId)> {
        let Some(area) = area else {
            return Vec::new();
        };
        let mut used = std::collections::HashSet::new();
        let mut bindings = Vec::new();
        for value in list(area, AREA_WAYPOINTS) {
            let Value::Struct(wp) = value else {
                continue;
            };
            let (Some(saved), Some(Value::String(tag))) =
                (int(wp, OBJECT_ID), wp.get(PLACEABLE_TAG))
            else {
                continue;
            };
            if saved <= 0 || saved as u32 == ObjectId::INVALID.0 {
                continue;
            }
            let position = match wp.get(L::POSITION) {
                Some(Value::Vector3f(at)) => *at,
                _ => [0.0; 3],
            };
            let matched = self
                .objects_with_tag(tag)
                .iter()
                .copied()
                .filter(|id| self.waypoint_notes.contains_key(id) && !used.contains(id))
                .filter_map(|id| {
                    let at = self.object(id)?.position;
                    let distance = (at[0] - position[0]).powi(2)
                        + (at[1] - position[1]).powi(2)
                        + (at[2] - position[2]).powi(2);
                    Some((id, distance))
                })
                .min_by(|(a, da), (b, db)| da.total_cmp(db).then_with(|| a.0.cmp(&b.0)));
            if let Some((id, _)) = matched {
                used.insert(id);
                bindings.push((saved as u32, id));
            }
        }
        bindings
    }

    /// The blueprint resref of an item the port holds ("" for one it does not).
    fn resref_of(&self, item: ObjectId) -> &str {
        self.rules
            .items
            .get(&item)
            .map_or("", |record| record.resref.as_str())
    }

    pub(crate) fn restore_store_records(&mut self, records: Vec<Record>) {
        for mut record in records {
            let Some(Value::String(resref)) = record.get(TEMPLATE) else {
                continue;
            };
            let def = self
                .store_blueprint(resref)
                .unwrap_or_else(|| crate::store::StoreDef {
                    resref: resref.clone(),
                    ..Default::default()
                });
            let tag = text(&record, PLACEABLE_TAG, "merchant tag").ok();
            let store = self.insert_store(def, tag.as_deref());
            if let Some(Value::Vector3f(at)) = record.get(L::POSITION) {
                self.object_mut(store).unwrap().position = *at;
            }
            if let Some(id) = int(&record, OBJECT_ID).filter(|&id| id > 0) {
                self.saved_ids.insert(id as u32, store);
            }
            for (label, key) in [
                (STORE_MARK_UP, "StoreMarkUp"),
                (STORE_MARK_DOWN, "StoreMarkDown"),
                (STORE_GOLD, "StoreMoney"),
                (STORE_MAX_BUY, "StoreMaxBuyPrice"),
            ] {
                if let Some(percent) = int(&record, label) {
                    self.game.set_int(store, key, percent as i32);
                }
            }
            for value in list(&record, STORE_ITEMS) {
                let Value::Struct(item) = value else { continue };
                let Some(Value::String(resref)) = item.get(TEMPLATE) else {
                    continue;
                };
                let stack = int(item, ITEM_STACK).unwrap_or(1) as i32;
                let droppable = int(item, ITEM_DROPPABLE).unwrap_or(1) as i32;
                if let Some(id) = self.create_saved_item(store, resref, stack, droppable) {
                    self.game
                        .set_int(id, "InfiniteStock", int(item, 16232).unwrap_or(0) as i32);
                    let state = item_state(item, 0);
                    self.restore_item_state(id, &state);
                    if let Some(saved) = int(item, OBJECT_ID).filter(|&id| id > 0) {
                        self.saved_ids.insert(saved as u32, id);
                    }
                    self.store_templates.insert(id, item.clone());
                }
            }
            record.remove(STORE_ITEMS);
            self.store_templates.insert(store, record);
        }
    }

    /// Make a saved item (`create_item`) with the droppable flag its record holds (`ItemDroppable`, 16224).
    fn create_saved_item(
        &mut self,
        owner: ObjectId,
        template: &str,
        stack: i32,
        droppable: i32,
    ) -> Option<ObjectId> {
        let item = self.create_item(owner, template, "", stack)?;
        self.set_item_stack(item, stack);
        self.game.set_int(item, "ItemDroppable", droppable);
        Some(item)
    }

    /// A saved equipment slot keeps the item even when its add-in blueprint is unavailable.
    /// In that case the saved item record supplies its material, properties and identity.
    fn restore_worn_item(
        &mut self,
        owner: ObjectId,
        template: &str,
        slot: u32,
        droppable: i32,
    ) -> Option<ObjectId> {
        let item = self.create_saved_item(owner, template, 1, droppable)?;
        let equipped = if self.fits_slot(item, slot) {
            self.equip_carried_item(owner, item, slot)
        } else if slot < 32 && self.blueprint(template, "uti", b"UTI ").is_none() {
            self.inventory_mut(owner)
                .is_some_and(|inventory| inventory.equip(item, slot))
        } else {
            self.first_fitting_slot(item)
                .is_some_and(|slot| self.equip_carried_item(owner, item, slot))
        };
        if equipped {
            Some(item)
        } else {
            self.destroy_object(item);
            None
        }
    }

    /// A weapon taken out of an equipment slot keeps its instance material,
    /// costs and properties when the next save writes it in another inventory.
    pub(crate) fn keep_worn_item_template(&mut self, item: ObjectId) {
        if self.store_templates.contains_key(&item) {
            return;
        }
        let original = self
            .loaded
            .characters
            .values()
            .flat_map(|character| list(character, EQUIPMENT_ITEMS))
            .find_map(|value| {
                let Value::Struct(row) = value else {
                    return None;
                };
                let saved = int(row, OBJECT_ID)? as u32;
                (self.saved_ids.get(&saved) == Some(&item)).then_some(row)
            });
        if let Some(row) = original {
            let mut template = row.clone();
            template.remove(L::POSITION);
            self.store_templates.insert(item, template);
        }
    }

    pub(crate) fn restore_socket_item(&mut self, item: ObjectId, row: &Record) {
        self.restore_item_state(item, &item_state(row, 0));
        self.store_templates
            .entry(item)
            .or_insert_with(|| row.clone());
    }

    /// Give a restored worn item what its save holds (see [`SavedItem`]): the material, and the property list. The saved
    /// list keeps the blueprint's bonus and restriction properties that it names, with the saved powers, and adds the
    /// bonuses the blueprint lacks; the on-hit property (the save lists it among the others, the port keeps it apart)
    /// and a property the save lacks are left out.
    fn restore_item_state(&mut self, item: ObjectId, state: &SavedItem) {
        self.restore_runes(item, &state.runes);
        if let Some(info) = self.creation.items.get_mut(&item) {
            // A restored item keeps its raw stack even on a later weapon-set switch.
            // The native writer preserves zero on equipment imported from older port saves.
            info.stack = state.stack;
            // A saved resref grants its bonuses. Native recalculation only adds subitem values
            // for resolved live object IDs (0x75568d). Slot 1 restores the three-rune axe at
            // exactly its intrinsic 877000 even when the serialized ItemCost was changed.
            info.rune_value = 0;
            if let Some(cost) = state.base_cost {
                info.cost = cost;
            }
        }
        let Some(record) = self.rules.items.get_mut(&item) else {
            return;
        };
        if let Some(material) = state.material {
            record.material = material;
        }
        if state.properties.is_empty() {
            return;
        }
        let defs = &self.rules.tables.item_properties;
        let known = |id: i32| record.properties.iter().any(|p| p.property_id == id);
        let (entries, other): (Vec<_>, Vec<_>) =
            state.properties.iter().copied().partition(|&(id, _)| {
                known(id)
                    || defs
                        .get(&id)
                        .is_some_and(|d| d.effect == crate::rules::effects::MODIFY_PROPERTY)
            });
        if let Some(info) = self.creation.items.get_mut(&item) {
            info.other_price_properties = other;
        }
        record.properties = crate::rules::items::decode_properties(defs, &entries);
    }

    /// The other weapon set's weapons of a restored creature: each is made as its carried item and then put in its slot
    /// of the other set (see `World::stow_in_other_set`), so the next switch of the set wears it.
    fn restore_other_set(
        &mut self,
        owner: ObjectId,
        items: &[(u32, String, i32, i32)],
        warnings: &mut Vec<String>,
    ) {
        for (slot, template, stack, droppable) in items {
            match self.create_saved_item(owner, template, *stack, *droppable) {
                Some(item) => {
                    if !self.stow_in_other_set(owner, item, *slot) {
                        warnings.push(format!(
                            "other weapon set item {template} is not kept in slot {slot}"
                        ));
                    }
                }
                None => warnings.push(format!("other weapon set item {template} is not made")),
            }
        }
    }

    /// Remove what `owner` holds, carried and worn: the gear its blueprint made when the load built it. The save's
    /// inventory replaces it. Without this, a saved worn item put in a slot the blueprint filled sends the blueprint's
    /// item back to the carried list, and the blueprint's kit comes back on every load.
    fn clear_inventory(&mut self, owner: ObjectId) {
        let items: Vec<ObjectId> = self
            .inventory_of(owner)
            .map(|inventory| inventory.all().collect())
            .unwrap_or_default();
        for item in items {
            self.remove(item);
        }
        // The visuals the blueprint's worn gear queued go with it
        self.worn_visual_changes.retain(|c| c.target != owner);
        if let Some(creature) = self.rules.creatures.get_mut(&owner) {
            creature.inventory.carried.clear();
            creature.inventory.equipped.clear();
            creature.inventory.other_set.clear();
        }
    }

    /// The gate defence's army HUD after a load (pass 709: a save of `cli410ar_city_gates_defend` holds no plot-action
    /// state, and `cli400pt_city_gates` sets the army set only on the trip into the area, never on a load). The original
    /// keeps the manager's set in memory, so a save loaded in the area draws the cluster: set 1, enabled (GUESSED, not
    /// seen in the original). A set a script already chose is kept.
    fn restore_army_hud(&mut self) {
        let in_defence = self
            .current_area
            .and_then(|a| self.object(a))
            .is_some_and(|o| {
                o.resref.eq_ignore_ascii_case("cli410ar_city_gates_defend")
                    || o.tag.eq_ignore_ascii_case("cli410ar_city_gates_defend")
            });
        let g = crate::game_state::GLOBAL;
        let has_saved_actions = self
            .loaded
            .part(L::SAVEGAME_CAMPAIGN)
            .is_some_and(|campaign| {
                campaign
                    .get(crate::save_plot_actions::PLOT_ACTIONS)
                    .is_some()
            });
        if in_defence && !has_saved_actions && self.game.int(g, "PlotActionSet") == 0 {
            self.select_plot_action_set(1);
            self.game.set_int(g, "PlotActionsEnabled", 1);
        }
    }

    /// Re-queue the save's pending events on this session's clock. Each keeps its remaining delay: its saved due
    /// time less the saved clock, from now. The event is delivered to its recipient: the queue entry's TargetID
    /// (16634), which the port's `Event::recipient` is written from. Its own target (16672) may be OBJECT_INVALID
    /// (the army's 50006 entries: no target, delivered to the creature); that is kept as the event's target, not
    /// looked up. Creator (16671) and caller (16633) are independent.
    ///
    /// The save's queue replaces the queue: whatever the load queued before this (the area's ENTER and load events,
    /// and each creature's SPAWN, which for a cheering army creature queues its 50006 and 50007) is the work the save
    /// already holds, so it is dropped (Pass 467: Slot_14 read 260 where its save holds 132). An event whose recipient
    /// has no restored object is kept under the saved id, with a warning: nothing receives it, but the save holds it,
    /// so the next save writes it (a zone the port does not make again, such as Slot_14's Inferno, keeps its pulses).
    pub(crate) fn requeue_saved_events(
        &mut self,
        events: &[SavedEvent],
        saved_clock_ms: Option<i64>,
        warnings: &mut Vec<String>,
    ) {
        self.queue.clear();
        let saved_now = saved_clock_ms.unwrap_or(0);
        // The clock starts at 0 for a load in a fresh run, so an entry due before the load (overdue) would be due before
        // the clock's start: the clock moves on by the latest entry's lateness first (Pass 507). Game time moves by it
        // without a frame run, and no timer reads it at a load.
        let latest = events
            .iter()
            .map(|e| saved_now - (e.day * DAY_MS as i64 + e.time))
            .max()
            .unwrap_or(0)
            .max(0);
        self.clock.advance(latest as f32 / 1000.0);
        let at = self.clock.now();
        self.world_timer_base = saved_clock_ms.map(|ms| (ms, at));
        for e in events {
            let recipient = match self.saved_ids.get(&e.recipient) {
                Some(&id) => id,
                None => {
                    warnings.push(format!(
                        "event queue: type {} for object {} has no restored object; kept, nothing receives it",
                        e.event_type, e.recipient
                    ));
                    ObjectId(e.recipient)
                }
            };
            let resolve = |raw: u32| {
                if raw == u32::MAX {
                    ObjectId::INVALID
                } else {
                    self.saved_ids.get(&raw).copied().unwrap_or(ObjectId(raw))
                }
            };
            let creator = resolve(e.creator);
            let target = resolve(e.target);
            // An entry due before the load keeps its lateness below the load's clock, so the save writes its time back
            // as it was (Pass 507: it was written at the load's instant)
            let relative_ms = e.day * DAY_MS as i64 + e.time - saved_now;
            let due = if relative_ms < 0 {
                at.saturating_sub(std::time::Duration::from_millis(relative_ms.unsigned_abs()))
            } else {
                at + std::time::Duration::from_millis(relative_ms as u64)
            };
            let mut event = crate::events::Event::new(
                crate::events::EventType(e.event_type as i32),
                creator,
                target,
            );
            event.caller = resolve(e.caller);
            event.receiver = recipient;
            event.object_array_known = true;
            event.queue_class = e.priority as u32;
            for (i, v) in e.ints.iter().enumerate() {
                event
                    .variables
                    .set(format!("event:i:{i}"), Variable::Int(*v));
            }
            for (i, v) in e.floats.iter().enumerate() {
                event
                    .variables
                    .set(format!("event:f:{i}"), Variable::Float(*v));
            }
            event.orientations = e.orientations.clone();
            for (i, &v) in e.vectors.iter().enumerate() {
                event
                    .variables
                    .set(format!("location:{i}"), Variable::Vector(v));
            }
            for (i, &v) in e.booleans.iter().enumerate() {
                event
                    .variables
                    .set(format!("event:b:{i}"), Variable::Int(i32::from(v)));
            }
            for (i, v) in e.resources.iter().enumerate() {
                event
                    .variables
                    .set(format!("event:r:{i}"), Variable::String(v.clone()));
            }
            for (i, v) in e.strings.iter().enumerate() {
                event
                    .variables
                    .set(format!("event:s:{i}"), Variable::String(v.clone()));
            }
            // An object the event names is mapped as the save's ids are (a pulse names its zone, which is made again under a
            // new id); one the save did not restore keeps its saved id.
            for (i, v) in e.objects.iter().enumerate() {
                let object = resolve(*v);
                event
                    .variables
                    .set(format!("event:o:{i}"), Variable::Object(object));
            }
            let script = (!e.script.is_empty()).then(|| e.script.clone());
            self.queue
                .push_delayed(due, crate::events::PendingEvent { event, script });
        }
    }
}

/// Placeables are matched within this many metres (they do not move).
const PLACEABLE_MATCH_METRES: f32 = 0.5;

/// Triggers are matched within this many metres (they do not move; the saved place is the area file's).
pub(crate) const TRIGGER_MATCH_METRES: f32 = 0.5;

/// A saved script variable as the world holds it. The save's OBJECT_INVALID (0xFFFFFFFF) is the world's.
fn script_variable(value: &ScriptValue) -> nwscript::Variable {
    match value {
        ScriptValue::Int(v) => nwscript::Variable::Int(*v),
        ScriptValue::Float(v) => nwscript::Variable::Float(*v),
        ScriptValue::Str(s) => nwscript::Variable::String(s.clone()),
        ScriptValue::Object(v) if *v == u32::MAX => {
            nwscript::Variable::Object(nwscript::ObjectId::INVALID)
        }
        ScriptValue::Object(v) => nwscript::Variable::Object(nwscript::ObjectId(*v)),
    }
}

/// The saved id a record's object id stands for: the id itself when `ids` is None (the save's own ids, an area the session
/// did not enter), else the id the map gives. None for an object the map has no entry for, which the session made: no
/// saved id comes back to it (a port id is not a save id).
fn saved_id_of(ids: Option<&std::collections::HashMap<u32, u32>>, id: u32) -> Option<u32> {
    match ids {
        None => Some(id),
        Some(map) => map.get(&id).copied(),
    }
}

impl World {
    fn relink_saved_object_locals(&mut self, owner: ObjectId, vars: &[(String, ScriptValue)]) {
        for (name, value) in vars {
            if let ScriptValue::Object(saved) = value {
                if let Some(&target) = self.saved_ids.get(saved) {
                    if let Some(object) = self.object_mut(owner) {
                        object.set_var(name, nwscript::Variable::Object(target));
                    }
                }
            }
        }
    }

    /// The current area's placeables and creatures (see the module doc and [`plan_creatures`]).
    ///
    /// Placeables are matched by template and position. A matched placeable takes the saved state
    /// (`placeable_state`) and, when the save says it is looted (useable 0), loses its usable flag;
    /// its items are the saved ones. A saved body bag with no object in the area is made. A creature
    /// matched by template goes to the saved place. An area creature with no saved record is gone
    /// (killed or removed before the save): destroyed, with no death events.
    fn restore_area_objects(
        &mut self,
        restore: &Restore,
        warnings: &mut Vec<String>,
    ) -> std::collections::HashSet<ObjectId> {
        if !restore.area_saved {
            warnings.push(format!(
                "the save has no record of {}: its creatures and placeables keep their places",
                restore.area
            ));
            return Default::default();
        }
        let added =
            self.restore_area_records(&restore.placeables, &restore.creatures, None, warnings);
        self.restore_trigger_states(&restore.triggers);
        added
    }

    /// The saved triggers' states onto the area's triggers: `Active` and the locals the scripts set. A trigger's script
    /// turns it off when it fires (`SetObjectActive`), and the save holds it off; the area file holds it on, so a load
    /// without this fires it again on the hero's next step in. Matched by template and place (the nearest of the same
    /// template within `TRIGGER_MATCH_METRES`, each used once). A saved trigger the area does not have is left out. A
    /// trigger of the area the save does not hold was destroyed before the save (an autosave trigger destroys itself when
    /// it fires: Slot_7's lair holds 27 of the area file's 28; in the 21 real saves the 20 such triggers all have scripts
    /// that call DestroyObject), so it is destroyed again; a save with no trigger list
    /// (none written) leaves them all.
    pub(crate) fn restore_trigger_states(&mut self, saved: &[TriggerSave]) {
        let ids: Vec<ObjectId> = self
            .area_instances()
            .into_iter()
            .filter(|&id| {
                self.object(id)
                    .is_some_and(|o| o.object_type == crate::world::object_type::TRIGGER)
            })
            .collect();
        let objects: Vec<(String, [f32; 3])> = ids
            .iter()
            .filter_map(|&id| self.object(id).map(|o| (o.resref.clone(), o.position)))
            .collect();
        let object_refs: Vec<(&str, [f32; 3])> =
            objects.iter().map(|(t, p)| (t.as_str(), *p)).collect();
        let saved_refs: Vec<(&str, [f32; 3])> = saved
            .iter()
            .map(|t| (t.template.as_str(), t.position))
            .collect();
        let matching = match_records(&object_refs, &saved_refs, TRIGGER_MATCH_METRES);
        for &(i, j) in &matching.pairs {
            let trigger = &saved[j];
            let id = ids[i];
            // Earlier port saves left the instance tag blank. The ARE already supplies it.
            if !trigger.tag.is_empty() {
                self.set_tag(id, &trigger.tag);
            }
            if let Some(object) = self.object_mut(id) {
                object.active = trigger.active != 0;
                if !trigger.geometry.is_empty() {
                    object.position = trigger.position;
                    object.orientation = trigger.orientation;
                }
                for (name, value) in &trigger.variables {
                    object.vars.set(name.clone(), script_variable(value));
                }
            }
            // Older port saves omitted the polygon. Keep the ARE's footprint for them.
            if !trigger.geometry.is_empty() {
                self.triggers.add(
                    id,
                    crate::trigger::Volume::new(
                        trigger.position,
                        trigger.orientation,
                        &trigger.geometry,
                    ),
                );
            }
        }
        if !saved.is_empty() {
            for &i in &matching.objects_left {
                self.destroy(ids[i]);
            }
        }
    }

    /// The current area's objects set to a record: the save's (`restore_area_objects`), or the one
    /// `leave_area` cached for an area entered again (`restore_visited_area`). Same matching for both.
    /// `ids` maps the records' object ids to the saved ids (`saved_id_of`): None when they are the save's own.
    pub(crate) fn restore_area_records(
        &mut self,
        placeables: &[PlaceableSave],
        creatures: &[CreatureSave],
        ids: Option<&std::collections::HashMap<u32, u32>>,
        warnings: &mut Vec<String>,
    ) -> std::collections::HashSet<ObjectId> {
        let mut additional = std::collections::HashSet::new();
        let ids_of = |world: &World, kind: u32| -> Vec<ObjectId> {
            world
                .area_instances()
                .into_iter()
                .filter(|&id| world.object(id).is_some_and(|o| o.object_type == kind))
                .collect()
        };
        let placeable_ids = ids_of(self, crate::world::object_type::PLACEABLE);
        let creature_ids = ids_of(self, crate::world::object_type::CREATURE);

        let objects: Vec<(String, [f32; 3])> = placeable_ids
            .iter()
            .filter_map(|&id| self.object(id).map(|o| (o.resref.clone(), o.position)))
            .collect();
        let object_refs: Vec<(&str, [f32; 3])> =
            objects.iter().map(|(t, p)| (t.as_str(), *p)).collect();
        let saved: Vec<(&str, [f32; 3])> = placeables
            .iter()
            .map(|p| (p.template.as_str(), p.position))
            .collect();
        let matching = match_records(&object_refs, &saved, PLACEABLE_MATCH_METRES);
        for &(i, j) in &matching.pairs {
            if let Some(saved) = saved_id_of(ids, placeables[j].id) {
                self.saved_ids.insert(saved, placeable_ids[i]);
            }
            self.restore_placeable(placeable_ids[i], &placeables[j]);
        }
        let area = self.current_area();
        for &j in &matching.saved_left {
            let p = &placeables[j];
            // A placeable of a template the area file has none of was made at run time (a body bag, a treasure drop): it is
            // made again at its place, as a body bag is. One of a template the file does have, but not near, is not: it may
            // be the file's own, moved, and would be made twice.
            let bare = |t: &str| t.to_ascii_lowercase().trim_end_matches(".utp").to_string();
            let in_file = objects.iter().any(|(t, _)| bare(t) == bare(&p.template));
            if p.template != BODY_BAG && in_file {
                warnings.push(format!(
                    "placeable {} ({}) is not in the area",
                    p.tag, p.template
                ));
                continue;
            }
            let at = crate::spawn::Placement {
                area,
                position: p.position,
                orientation: [0.0, 0.0, 0.0, 1.0],
            };
            let (blueprint, tag) = if p.template == BODY_BAG {
                (BODY_BAG.to_string(), "")
            } else {
                (bare(&p.template), p.tag.as_str())
            };
            match self.spawn(crate::world::object_type::PLACEABLE, &blueprint, tag, at) {
                Ok(id) => {
                    // Its saved id is the new object's own, so the next save finds the record it came from
                    if let Some(saved) = saved_id_of(ids, p.id) {
                        self.saved_ids.insert(saved, id);
                    }
                    self.restore_placeable(id, p);
                }
                Err(e) => warnings.push(format!(
                    "placeable {} ({}) is not in the area, and not made: {e}",
                    p.tag, p.template
                )),
            }
        }

        let area_creatures: Vec<(String, [f32; 3], Option<usize>)> = creature_ids
            .iter()
            .filter_map(|&id| {
                self.object(id)
                    .map(|o| (o.resref.clone(), o.position, o.are_index))
            })
            .collect();
        let creature_refs: Vec<(&str, [f32; 3], Option<usize>)> = area_creatures
            .iter()
            .map(|(t, p, index)| (t.as_str(), *p, *index))
            .collect();
        let file_class = self
            .current_area()
            .and_then(|area| self.object(area))
            .and_then(|area| {
                self.visited_detail_classes
                    .get(&area.resref)
                    .map(|&v| i64::from(v))
                    .or_else(|| {
                        int(
                            current_area_entry(self.loaded.tree.as_ref()?, &area.resref)?,
                            AREA_MIN_CREATURE_IMPORTANCE,
                        )
                    })
            });
        let class = self.creature_detail_class();
        if let (Some(area), Some(class)) = (
            self.current_area(),
            class.or_else(|| file_class.map(|n| n as i32)),
        ) {
            self.game.set_int(area, "LoadedCreatureDetail", class);
        }
        // 0x683820 / 0x67a170. Old saves without a population class restore both tiers.
        // A low-detail save opened at high detail supplements its saved tier from the ARE.
        let saved_ceiling = match (file_class, class) {
            (Some(1), Some(class)) => Some(class),
            (Some(0), Some(_)) => Some(0),
            _ => None,
        };
        let accepts = |c: &CreatureSave| match (c.importance, saved_ceiling) {
            (Some(importance), Some(ceiling)) if importance != -1 => {
                (0..=ceiling).contains(&importance)
            }
            _ => true,
        };
        let matching = plan_creatures(&creature_refs, creatures);
        // The creatures whose effects come back, once every creature of the area has its id (a creator among them)
        let mut restored: Vec<(ObjectId, usize)> = Vec::new();
        for &(i, j) in &matching.pairs {
            if !accepts(&creatures[j]) {
                self.destroy(creature_ids[i]);
                continue;
            }
            if let Some(saved) = saved_id_of(ids, creatures[j].id) {
                self.saved_ids.insert(saved, creature_ids[i]);
            }
            restored.push((creature_ids[i], j));
            // The runtime group the save holds (SetGroupId): the area's first entry set it, and a load does not run that.
            if let Some(group) = creatures[j].group {
                self.script.state.cache_group(creature_ids[i], group);
            }
            if let Some(object) = self.object_mut(creature_ids[i]) {
                object.importance = creatures[j].importance.or(object.importance);
                if let Some(team) = creatures[j].team {
                    object.team = (team != -1).then_some(team);
                }
                object.position = creatures[j].position;
                if let Some(rotation) = creatures[j].orientation {
                    object.orientation = rotation;
                }
                set_saved_locals(object, &creatures[j].variables);
                if let Some(script) = &creatures[j].script {
                    object.script = Some(script.clone());
                    object.script_set = true;
                }
                // The first entry's scripts activate the area's creatures (`SetObjectActive`, the
                // docks' scholars and archers). The save holds the result (16201), so a load applies
                // it instead of leaving the ARE's state. SetObjectActive sets the static flag with it
                // (an inactive creature neither perceives nor fights), so the restore does too.
                object.active = creatures[j].active != 0;
                object.static_creature = !object.active;
            }
        }
        // Gone: the save has no record of it, so it was killed or removed before the save. Its
        // death events do not run again (the loot is in the body bags, which the save restores).
        for &i in &matching.objects_left {
            if file_class == Some(0)
                && class == Some(1)
                && self
                    .object(creature_ids[i])
                    .is_some_and(|o| o.importance == Some(1))
            {
                additional.insert(creature_ids[i]);
                continue;
            }
            self.destroy(creature_ids[i]);
        }
        // A creature the save holds and the area does not was made at run time (a script's CreateObject, such as
        // the army's undead): it is made again from its template at its saved place, with its id mapped, so the
        // scripts that count it (the deployment's counters) find it. Its saved activity and group are set, and it is
        // not a party member: the restore never puts it in the party. Made with no SPAWN event (`spawn_saved_creature`),
        // so no script rescales its stats; its saved health (a wound, or a death) is set after, by `restore_health`.
        // One line per template for the ones that fail.
        let mut missing: std::collections::BTreeMap<&str, usize> =
            std::collections::BTreeMap::new();
        for &j in &matching.saved_left {
            let saved = &creatures[j];
            if !accepts(saved) {
                continue;
            }
            let at = crate::spawn::Placement {
                area,
                position: saved.position,
                orientation: saved.orientation.unwrap_or([0.0, 0.0, 0.0, 1.0]),
            };
            match self.spawn_saved_creature(&saved.template, at) {
                Ok(id) => {
                    if let Some(object) = self.object_mut(id) {
                        object.spawned = true;
                        set_saved_locals(object, &saved.variables);
                        if let Some(script) = &saved.script {
                            object.script = Some(script.clone());
                            object.script_set = true;
                        }
                        if let Some(team) = saved.team {
                            object.team = (team != -1).then_some(team);
                        }
                        object.importance = saved.importance.or(object.importance);
                        object.active = saved.active != 0;
                        object.static_creature = !object.active;
                    }
                    if let Some(saved_id) = saved_id_of(ids, saved.id) {
                        self.saved_ids.insert(saved_id, id);
                    }
                    restored.push((id, j));
                    if let Some(group) = saved.group {
                        self.script.state.cache_group(id, group);
                    }
                }
                Err(_) => *missing.entry(saved.template.as_str()).or_default() += 1,
            }
        }
        if !missing.is_empty() {
            let list: Vec<String> = missing
                .iter()
                .map(|(template, n)| format!("{template} x{n}"))
                .collect();
            warnings.push(format!(
                "saved creatures that could not be made again: {}",
                list.join(", ")
            ));
        }
        // Every creature the save holds gets its saved stats, matched or made again: the bases (attributes too), then the
        // health (a wound and a death are kept, `restore_health`), then the effects. The saved modifiers come last, as
        // for the party: each is the save's total less what the effects and items give now.
        for (id, j) in restored {
            let saved = &creatures[j];
            if !saved.tag.is_empty() {
                self.set_tag(id, &saved.tag);
            }
            // The gear the save holds first (the spawn gave the blueprint's): a worn item's bonus is given only while its set
            // is the one in use (`worn_bonus_effects`). A record with no gear keeps the blueprint's (3,566 such records in the
            // 21 saves, 2,550 of them active and placed, Gorim among them: an empty list is not a naked creature), in the set
            // the save names.
            if !saved.equipped.is_empty() || !saved.other_set.is_empty() {
                self.restore_area_gear(id, saved, ids, warnings);
            } else {
                if let Some(set) = saved.weapon_set {
                    self.switch_weapon_set(id, set);
                }
                let gear = self.gear_templates(id);
                self.blueprint_gear.insert(id, gear);
            }
            for &(stat, base) in &saved.stats {
                self.rules.set_base(id, stat, base);
            }
            // The abilities the save holds are the creature's (a script's AddAbility during play is in them); a record
            // with none keeps the blueprint's. An empty list reads the same as an absent one, so it is not a removal.
            if !saved.abilities.is_empty() {
                if let Some(creature) = self.rules.creatures.get_mut(&id) {
                    creature.abilities = saved.abilities.all().collect();
                }
            }
            self.restore_health(id, saved.current_health, &saved.effects);
            if let Some(object) = self.object_mut(id) {
                object.looping_animation = saved.looping_animation;
            }
            self.replace_effects(id, &saved.effects, saved.appearance);
            self.restore_creature_flags(id, &saved.flags);
            if self.is_dead(id) {
                self.leave_blood_pool(id);
            }
            for &(stat, modifier) in &saved.modifiers {
                self.rules.restore_modifier(id, stat, modifier);
            }
            // The mana or stamina the creature has left, as the save holds it. Without it the creature kept what its spawn
            // stored, worked out before the save's attributes were set: Slot_2's ballista soldiers (Willpower 14, maximum
            // 102.5) were saved again with 93.75, their blueprint Willpower's maximum, where the original keeps 102.5.
            // The rank the save holds: the area file's entry rank or a script's (SetCreatureRank). Before, the creature kept
            // its blueprint's, and the save was written with it (Slot_17's Cauthrien guards, saved 1, written 3)
            if let Some(rank) = saved.rank {
                self.game.set_int(id, "Rank", rank as i32);
            }
            for &(stat, current, derived) in &saved.currents {
                if !derived {
                    self.rules.restore_current(id, stat, current);
                }
            }
        }
        additional
    }

    /// An area entered again (`World::enter_area`): its objects, as the ARE made them, take the state
    /// `leave_area` cached when the area was left (kills, moves, opened containers). An area never
    /// left has no cache and keeps its ARE state. Returns the warnings of the matching.
    pub(crate) fn restore_visited_area(&mut self) -> Vec<String> {
        let Some(area) = self.current_area else {
            return Vec::new();
        };
        let resref = self
            .object(area)
            .map(|o| o.resref.clone())
            .unwrap_or_default();
        let area_entry = self
            .loaded
            .tree
            .as_ref()
            .and_then(|tree| current_area_entry(tree, &resref));
        let bindings = self.waypoint_id_bindings(area_entry);
        self.saved_ids.extend(bindings);
        let notes = if let Some(waypoints) = self.visited_waypoints.get(&resref) {
            waypoint_notes(waypoints.iter())
        } else if let Some(tree) = &self.loaded.tree {
            saved_waypoint_notes(tree, &resref)
        } else {
            Vec::new()
        };
        self.restore_waypoint_notes(&notes);
        // The area object's own variables come first: its do-once guards (AREA_DO_ONCE_A) are read by the Enter
        // and load scripts, which run after this. A new area object has none of them.
        if let Some(vars) = self.visited_area_vars.get(&resref).cloned() {
            if let Some(object) = self.object_mut(area) {
                for (name, value) in vars {
                    object.set_var(name, value);
                }
            }
        }
        let triggers = self
            .visited_triggers
            .get(&resref)
            .cloned()
            .unwrap_or_default();
        self.restore_trigger_states(&triggers);
        let Some((placeables, creatures)) = self.visited_areas.get(&resref).cloned() else {
            return Vec::new();
        };
        let mut warnings = Vec::new();
        // The cached records hold the port ids the objects had when the area was left: they map to the saved ids through
        // the translation made then (`leave_area`). An area the load put there keeps the save's own ids.
        let ids = if self.saved_keyed_areas.contains(&resref) {
            None
        } else {
            Some(
                self.visited_saved_ids
                    .get(&resref)
                    .cloned()
                    .unwrap_or_default(),
            )
        };
        self.restore_area_records(&placeables, &creatures, ids.as_ref(), &mut warnings);
        warnings
    }

    /// One saved placeable onto its object: the state, the looted flag and the items.
    fn restore_placeable(&mut self, id: ObjectId, p: &PlaceableSave) {
        if let Some(inventory) = self.inventory_mut(id) {
            inventory.carried.clear();
            inventory.equipped.clear();
            inventory.other_set.clear();
        }
        for (template, stack, droppable) in &p.items {
            self.create_saved_item(id, template, *stack, *droppable);
        }
        // A script-set or damaged placeable retains its hit points. Keeping the
        // blueprint default separate also preserves the scripted one-HP targets.
        if let Some(maximum) = int(&p.initial_fields, OBJECT_MAX_HEALTH) {
            self.creation
                .placeable_max_health
                .insert(id, maximum as i32);
        }
        if let Some(health) = p.health {
            let health = health as i32;
            let default = crate::script::funcs_query::blueprint_int_opt(self, id, "Health");
            if default == Some(health) {
                self.creation.placeable_health.remove(&id);
            } else {
                self.creation.placeable_health.insert(id, health);
            }
        }
        if let Some(object) = self.object_mut(id) {
            if let Some(rotation) = p.orientation {
                object.orientation = rotation;
            }
            if let Some(team) = int(&p.initial_fields, TEAM_ID) {
                object.team = Some(team as i32);
            }
            if let Some(plot) = int(&p.initial_fields, 16250) {
                object.overrides.plot = Some(plot != 0);
            }
            if let Some(lock) = int(&p.initial_fields, 16258) {
                object.overrides.placeable_fields.pick_lock = Some(lock as i32);
            }
            set_saved_locals(object, &p.variables);
            object.trap_detected = p.trap_detected;
            object.overrides.placeable_state = Some(p.state as i32);
            object.active = p.active != 0;
            // The usable flag is the placeable's interactive state, set by the area's scripts
            // (`SetObjectInteractive`, funcs_state.rs). The save holds its result (16102), so a load
            // applies it both ways. Before, only a 0 was applied: the market's house doors (Slot_4,
            // `den200ip_to_goldanas_house`, saved usable) stayed unusable after a load.
            object.usable = p.useable != 0;
        }
    }
}

impl World {
    /// A new game's journal baseline: no quest, so the next save writes every quest the flags give into the journal lists
    /// (the original reads its journal from the save and rebuilds nothing, exe 0x6f7290). A session that began from a save
    /// already has its baseline (`restore_plots_and_variables`). Parses every plot once, so it runs at the first save.
    pub fn ensure_journal_baseline(&mut self) {
        if self.journal_at_load.is_none() {
            self.load_talk_tables();
            let plots = self.script.plots.all_plots(&self.resources);
            self.game.journal.include_installed_groups(&plots);
            self.journal_at_load = Some((plots, Default::default()));
        }
    }

    /// Awakening's Warden import: the hero of an Origins save goes onto `pc` (the hero the creation made in this world).
    /// What carries over (GUESSED as a whole: the exe's import is unread, the scripts' reads decide it): the stat bases
    /// (level, XP, attributes, class, skills), the abilities and the quickbar, the tactics, the worn gear, the other weapon
    /// set, the carried and backpack items (a plot item stays behind), the gold, and EVERY plot flag of the save by GUID.
    /// The last is read off `gxa000pt_dao_import` (the add-in's derived `GXA_DAO_IMPORT_*` flags test the Origins plots'
    /// GUIDs: `26FDFC02...` and others, events 256 to 271), so those plots have to be in the store; the companions, the
    /// area, the journal, the map and the script variables of the save stay behind. Returns a warning per item not made.
    pub fn import_origins_hero(&mut self, pc: ObjectId, restore: &Restore) -> Vec<String> {
        let mut warnings = Vec::new();
        let hero = &restore.hero;
        // Retail saves omit empty pools. Clear the character creation points
        // before applying the Warden's stored bases.
        for pool in [
            crate::chargen::POOL_ATTRIBUTES,
            crate::chargen::POOL_SKILLS,
            crate::chargen::POOL_TALENTS,
            crate::chargen::POOL_SPECIALIZATION,
        ] {
            self.rules.set_base(pc, pool, 0.0);
        }
        for &(stat, base) in &hero.stats {
            self.rules.set_base(pc, stat, base);
        }
        for &ability in &hero.abilities {
            self.grant_ability(pc, ability);
        }
        if let Some(slots) = &hero.quickslots {
            self.restore_quickbar(pc, slots);
        }
        if let Some(rank) = hero.rank {
            self.game.set_int(pc, "Rank", rank);
        }
        if let Some(preset) = &hero.tactic_presets {
            self.ai.presets.insert(pc, preset.clone());
        }
        self.ai.set_tactics(pc, hero.tactics.clone());
        // The class script's starting gear gives way to the Warden's own
        self.clear_inventory(pc);
        self.set_weapon_set(pc, hero.weapon_set);
        let queued = self.worn_visual_changes.len();
        for (slot, template, droppable) in &hero.equipped {
            match self.restore_worn_item(pc, template, *slot, *droppable) {
                Some(item) => {
                    self.keep_worn_rows(item, &hero.worn_item_rows, *slot);
                    if let Some(state) = hero.item_state.iter().find(|s| s.slot == *slot) {
                        self.restore_item_state(item, state);
                    }
                }
                None => warnings.push(format!("equipment {template} is not worn")),
            }
        }
        self.worn_visual_changes.truncate(queued);
        self.restore_other_set(pc, &hero.other_set, &mut warnings);
        self.restore_default_ammunition(pc);
        self.restore_carried_items(pc, hero, &mut warnings);
        // The original keeps the learned recipe list before adding Awakening's grants.
        self.game.learned_recipes.clear();
        for &recipe in &restore.recipes {
            self.learn_recipe(recipe);
        }
        for (index, (template, stack, droppable)) in restore.backpack.iter().enumerate() {
            let saved = restore.backpack_ids.get(index).copied().unwrap_or(0);
            if saved != 0 && restore.plot_ids.contains(&saved) {
                continue;
            }
            match self.create_saved_item(pc, template, *stack, *droppable) {
                Some(item) => {
                    self.put_in_backpack(item);
                }
                None => warnings.push(format!("backpack item {template} is not made")),
            }
        }
        // The gold goes on the hero itself: the creation's world has no party yet to take it
        self.game.set_int(pc, "Money", restore.money);
        if let Some(capacity) = restore
            .raw
            .party
            .as_ref()
            .and_then(|party| int(party, CAPACITY))
        {
            if capacity > 0 || capacity == -1 {
                self.game.set_int(pc, "MaxInventory", capacity as i32);
            }
        }
        for (key, bits) in &restore.plots {
            let guid = self.script.plots.canonical_guid(&self.resources, key);
            for &bit in bits {
                self.plot_flags_mut().set(&guid, bit, true);
            }
        }
        warnings
    }

    /// The save's plot flags and script variables go into the session before the area is entered:
    /// the area's Enter script runs during the entry and checks these (a conversation that the save
    /// already had would start again otherwise). The campaign's variables go on the module object
    /// (guessed: the engine's campaign variable store is the module's; the scripts' reads are not
    /// traced yet).
    pub fn restore_plots_and_variables(&mut self, restore: &Restore) {
        if let Some(party) = restore
            .raw
            .tree
            .as_ref()
            .and_then(|root| record(root, L::SAVEGAME_PARTYLIST, "party").ok())
            .and_then(|party| record(party, PLOT_MANAGER, "plot manager").ok())
        {
            for value in list(party, PLOT_LIST) {
                let Value::Struct(plot) = value else { continue };
                if let Some(Value::String(guid)) = plot.get(PLOT_GUID) {
                    self.plot_flags_mut().replace_initial_words(guid);
                }
            }
        }
        for (key, bits) in &restore.plots {
            // The store's key is the GUID. A save written by an older port may name the plot by its resref: the same
            // key as the scripts' lookups gives it, so its flags are read by both names.
            let guid = self.script.plots.canonical_guid(&self.resources, key);
            for &bit in bits {
                self.plot_flags_mut().set(&guid, bit, true);
            }
        }
        // The journal's followed quest, as the save's journal record names it (`Journal.SetActiveQuest` writes it back)
        // At this point apply_restore has not yet installed self.loaded. Read this slot's tree.
        let journal = restore
            .raw
            .tree
            .as_ref()
            .and_then(crate::save_snapshot::saved_journal);
        self.game.active_plot = journal
            .map(|j| {
                let selected = crate::save_snapshot::journal_name(
                    j,
                    crate::save_snapshot::JOURNAL_ACTIVE_PLOT,
                );
                if crate::save_snapshot::journal_rows(j, 16505)
                    .any(|row| crate::save_snapshot::journal_name(row, 16510) == selected)
                {
                    selected.to_owned()
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        self.game.journal.loading_records = journal.cloned();
        self.game.journal.closures.clear();
        self.game.journal.cleared_followed_quest = self.game.active_plot.is_empty()
            && journal.is_some_and(|j| !crate::save_snapshot::journal_name(j, 16510).is_empty());
        self.game.journal.restored_completed = journal
            .into_iter()
            .flat_map(|j| {
                [16505, 16506].into_iter().flat_map(move |label| {
                    crate::save_snapshot::journal_rows(j, label).filter_map(move |row| {
                        if label == 16506 || int(row, 16523) == Some(1) {
                            Some(crate::save_snapshot::journal_name(row, 16510).to_owned())
                        } else {
                            None
                        }
                    })
                })
            })
            .collect();
        self.game.journal.story_text =
            journal.and_then(|j| match j.get(crate::save_snapshot::JOURNAL_STORY_TEXT) {
                Some(Value::TlkString(strref, text)) => Some(crate::plot::TalkText {
                    strref: *strref,
                    text: text.clone(),
                }),
                _ => None,
            });
        // The journal as the flags give it at the load: the next save adds the quests started and completed after it to the
        // loaded lists (`plot::journal_changes`)
        let plots = self.script.plots.all_plots(&self.resources);
        self.game.journal.groups = journal
            .and_then(|j| match j.get(16525) {
                Some(Value::List(_, rows)) => Some(rows),
                _ => None,
            })
            .into_iter()
            .flatten()
            .filter_map(|row| {
                let Value::Struct(r) = row else { return None };
                let Some(Value::String(name)) = r.get(16526) else {
                    return None;
                };
                Some(crate::game_state::JournalGroup {
                    resref: name.clone(),
                    expanded_current: int(r, 16527).unwrap_or(1) != 0,
                    expanded_completed: int(r, 16528).unwrap_or(1) != 0,
                    priority: int(r, 16529)
                        .and_then(|p| u16::try_from(p).ok())
                        .unwrap_or(u16::MAX),
                })
            })
            .collect();
        self.game.journal.include_installed_groups(&plots);
        if let Some(Value::Struct(campaign) | Value::Generic(campaign)) = restore
            .raw
            .tree
            .as_ref()
            .and_then(|t| t.get(L::SAVEGAME_CAMPAIGN))
        {
            self.restore_plot_actions(campaign);
        }
        if let Some(j) = journal {
            self.game.journal.destinations = crate::save_journal_tables::read_destinations(j);
            self.script.ui.conversations = crate::save_journal_tables::read_conversations(j);
        }
        let descriptions = journal
            .into_iter()
            .flat_map(|j| {
                [16505, 16506]
                    .into_iter()
                    .flat_map(move |label| crate::save_snapshot::journal_rows(j, label))
            })
            .filter_map(|row| match row.get(16508) {
                Some(Value::TlkString(strref, _)) => {
                    Some((crate::save_snapshot::journal_name(row, 16510), *strref))
                }
                _ => None,
            })
            .collect();
        self.plot_flags_mut()
            .restore_journal_steps(&plots, &descriptions);
        self.load_talk_tables();
        let at_load = self
            .readable_journal_quests(&plots)
            .into_iter()
            .map(|q| {
                let step = crate::plot::JournalStep {
                    completed: q.completed,
                    description_strref: q.description_strref,
                    area_tag: q.area_tag,
                };
                (q.resref, step)
            })
            .collect();
        self.journal_at_load = Some((plots, at_load));
        // The hostile pairs are the module's, not an object's: SetGroupHostility's table, as the save kept it.
        for &strref in &restore.heard_lines {
            self.plot_flags_mut().mark_heard(strref);
        }
        self.game
            .unread_plots
            .extend(restore.unread_codex.iter().cloned());
        if let Some(tree) = restore.raw.tree.as_ref() {
            self.restore_story_so_far(tree);
            if let Some(Value::Struct(campaign) | Value::Generic(campaign)) =
                tree.get(L::SAVEGAME_CAMPAIGN)
            {
                self.restore_ambient_dialogs(campaign);
            }
        }
        for &recipe in &restore.recipes {
            self.learn_recipe(recipe);
        }
        if let Some(records) = restore
            .raw
            .tree
            .as_ref()
            .and_then(|tree| area_store_records(tree, &restore.area))
        {
            self.visited_stores.insert(restore.area.clone(), records);
        }
        for &(a, b) in &restore.hostile_pairs {
            self.script.factions.insert((a.min(b), a.max(b)), 1);
        }
        let module = self.ensure_module();
        if let Some(object) = self.object_mut(module) {
            for (name, value) in &restore.variables {
                object.set_var(name.clone(), script_variable(value));
            }
        }
        // The area object does not exist yet: its variables are put on it as it is made, before
        // its Enter event (`World::enter_area`), which would otherwise run its first-time scripts.
        self.pending_area_vars = restore
            .area_variables
            .iter()
            .map(|(name, value)| (name.clone(), script_variable(value)))
            .collect();
    }
}

/// The clock the save's queue is on, in ms: the port's clock at the save (PORT_CLOCK under PORT_STATE) for a port save,
/// else the world timer (`SavegameWorldTimerDay` and `Time`, in the game state) for a save the original wrote. The
/// original's queue is due on the world timer's day and time (Slot_14: day 450332, timer 5792442 ms, entries due
/// 5792437 to 5798281 ms of that day). None when the save has neither.
fn saved_clock(root: &Record) -> Option<i64> {
    if let Some(Value::Struct(port)) = root.get(PORT_STATE) {
        if let Some(Value::Sint64(ms)) = port.get(PORT_CLOCK) {
            return Some(*ms);
        }
    }
    let game = match root.get(L::SAVEGAME_GAME_STATE) {
        Some(Value::Struct(game) | Value::Generic(game)) => game,
        _ => return None,
    };
    let timer = match game.get(L::SAVEGAME_WORLD_TIMER) {
        Some(Value::Struct(timer) | Value::Generic(timer)) => timer,
        _ => return None,
    };
    let day = int(timer, L::SAVEGAME_WORLD_TIMER_DAY)?;
    let time = int(timer, L::SAVEGAME_WORLD_TIMER_TIME)?;
    Some(day * DAY_MS as i64 + time)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_equipment_keeps_its_slots_without_the_item_blueprints() {
        use crate::rules::items::{slot, BaseItemDef};

        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        world
            .rules
            .tables
            .base_items
            .insert(0, BaseItemDef::default());
        let ring = world
            .restore_worn_item(hero, "missing_ring", slot::RING1, 0)
            .expect("the saved ring fits its recorded slot");
        let mut warnings = Vec::new();
        world.restore_other_set(
            hero,
            &[(slot::MAIN_HAND, "missing_sword".into(), 1, 1)],
            &mut warnings,
        );

        assert!(warnings.is_empty());
        assert_eq!(world.equipped_of(hero), [(slot::RING1, ring)]);
        assert_eq!(world.game.int(ring, "ItemDroppable"), 0);
        let [(slot, sword)] = world.other_set_of(hero)[..] else {
            panic!("one saved secondary weapon");
        };
        assert_eq!(slot, slot::MAIN_HAND);
        assert_eq!(world.resref_of(sword), "missing_sword");
        assert!(world.inventory_of(hero).unwrap().carried.is_empty());
    }

    #[test]
    fn matching_stowed_gear_restores_the_saved_count_without_replacing_the_item() {
        use crate::rules::items::{slot, BaseItemDef};
        let mut world = crate::world::test_world();
        let owner = world.create_fake_pc();
        world.enter_module(owner);
        world.rules.tables.base_items.insert(0, BaseItemDef::default());
        let mut record = saved("npc", [0.; 3]);
        record.other_set.push((slot::MAIN_HAND, "backup".into(), 3, 0));
        let mut warnings = Vec::new();
        world.restore_area_gear(owner, &record, None, &mut warnings);
        let item = world.other_set_of(owner)[0].1;
        record.other_set[0].2 = 1;
        world.restore_area_gear(owner, &record, None, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(world.other_set_of(owner)[0].1, item);
        assert_eq!(world.item_stack_of(item), Some(1));
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn area_gear_regenerates_omitted_projectiles_for_both_sets_on_each_visit() {
        use crate::rules::items::slot;
        let install = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let campaigns = crate::campaigns::Campaigns::discover(&install);
        let campaign = campaigns.campaign(crate::chargen::MODULE_ORIGINS).unwrap();
        let (rm, names) = campaigns.mount(&install, campaign).unwrap();
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.load_module(campaign).unwrap();
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let mut record = saved("archer", [0.; 3]);
        record.equipped.push((slot::MAIN_HAND, "gen_im_wep_rng_lbw_dal".into(), 0));
        record.other_set.push((slot::MAIN_HAND, "gen_im_wep_rng_sbw_sct".into(), 1, 0));
        let mut warnings = Vec::new();
        for _ in 0..2 {
            world.restore_area_gear(pc, &record, None, &mut warnings);
            assert!(warnings.is_empty(), "{warnings:?}");
            for set in [world.equipped_of(pc), world.other_set_of(pc)] {
                let ammo = set.iter().find(|(s, _)| *s == slot::RANGED_AMMO).unwrap().1;
                assert!(world.is_default_ammunition(ammo));
                assert_eq!(world.resref_of(ammo), "gen_im_arrow");
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn installed_creature_gear_survives_an_area_restore() {
        use crate::world::object_type;
        let (rm, names) = aurora::dao::index_dao_with_names(&crate::ai_sweep::game_dir()).unwrap();
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        world.ensure_module();
        let utc = aurora::filetype::from_extension("utc").unwrap();
        let area = world.insert(crate::world::Object::new(object_type::AREA, "gear_sweep"));
        world.current_area = Some(area);
        let mut at = crate::ai_sweep::place(0.);
        at.area = Some(area);
        let mut skipped = 0;
        for (name, _) in names.iter().filter(|(_, t)| *t == utc) {
            if world.spawn(object_type::CREATURE, name, "", at).is_err() {
                skipped += 1;
            }
        }
        let mut checked = 0;
        let mut generated = std::collections::BTreeMap::new();
        let mut warnings = Vec::new();
        let (_, records) = world.area_save_objects();
        for record in records {
            if record.equipped.is_empty() && record.other_set.is_empty() {
                continue;
            }
            let id = ObjectId(record.id);
            let shown = world.equipment_of(id);
            let slots = |w: &World| {
                [w.equipped_of(id), w.other_set_of(id)].map(|set| {
                    set.into_iter().map(|(slot, item)| {
                        (slot, w.resref_of(item).to_owned(), w.is_default_ammunition(item))
                    }).collect::<Vec<_>>()
                })
            };
            let before = slots(&world);
            for (_, template, _) in before.iter().flatten().filter(|(_, _, free)| *free) {
                *generated.entry(template.clone()).or_insert(0) += 1;
            }
            world.restore_area_gear(id, &record, None, &mut warnings);
            checked += 1;
            assert_eq!(before, slots(&world), "{}", record.template);
            assert!(world.equipment_matches(id, &shown), "{}", record.template);
        }
        eprintln!("{checked} equipped creatures, {skipped} unspawnable, generated {generated:?}");
        assert!(checked > 0 && !generated.is_empty());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_placeable_record_holds_no_tag_when_it_is_the_templates_name() {
        assert_eq!(saved_tag("genip_chest_wood_1", "genip_chest_wood_1"), "");
        assert_eq!(
            saved_tag("genip_fur_pile", "bdn100ip_static_furs"),
            "genip_fur_pile"
        );
    }

    /// A creature record with the given weapon set active and worn items: (position slot, set, template and the
    /// visual rows its effect list holds, if any).
    fn record_with_items(active: u32, items: &[(f32, f32, Option<i32>)]) -> Record {
        let mut root = Record::new();
        root.set(EQUIPMENT_ACTIVE_SET, Value::Uint32(active));
        let entries: Vec<Value> = items
            .iter()
            .map(|&(slot, set, row)| {
                let mut item = Record::new();
                item.set(L::POSITION, Value::Vector3f([slot, set, 0.0]));
                let effects: Vec<SavedEffect> = row
                    .into_iter()
                    .map(|row| SavedEffect {
                        payload: Default::default(),
                        id: 1,
                        kind: VISUAL_EFFECT,
                        engine_duration: 4,
                        remaining: f32::INFINITY,
                        seconds: 0.0,
                        creator: ObjectId(17349),
                        ability: 4001,
                        flags: 0,
                        integers: vec![row],
                        floats: vec![],
                        objects: vec![],
                    })
                    .collect();
                if !effects.is_empty() {
                    item.set(EFFECT_LIST, effect_list(&effects));
                }
                Value::Struct(item)
            })
            .collect();
        root.set(
            EQUIPMENT_ITEMS,
            Value::List(aurora::gff4::FieldType::Struct, entries),
        );
        root
    }

    #[test]
    fn a_worn_items_visual_starts_and_a_stowed_or_plain_items_does_not() {
        // The hero of Slot_4: the flaming axe (row 1067) in the off hand of the active set 0, a sword with no visual in
        // the main hand, and a bow (row 1068, a visual of its own) in set 1, which is stowed.
        let hero = record_with_items(
            0,
            &[
                (1.0, 0.0, Some(1067)),
                (0.0, 0.0, None),
                (0.0, 1.0, Some(1068)),
            ],
        );
        assert_eq!(worn_visual_rows(&hero), vec![1067]);
        // The other weapon set active: its bow is worn now and the axe is stowed.
        let swapped = record_with_items(
            1,
            &[
                (1.0, 0.0, Some(1067)),
                (0.0, 0.0, None),
                (0.0, 1.0, Some(1068)),
            ],
        );
        assert_eq!(worn_visual_rows(&swapped), vec![1068]);
        // A worn item with no visual (the plain axe of Slot_6 and after) starts none.
        let plain = record_with_items(0, &[(0.0, 0.0, None), (1.0, 0.0, None)]);
        assert!(worn_visual_rows(&plain).is_empty());
        // No equipment list at all.
        assert!(worn_visual_rows(&Record::new()).is_empty());
    }

    #[test]
    fn a_summons_summoner_is_the_creator_of_its_summon_effect() {
        let effect = |kind, creator| SavedEffect {
            payload: Default::default(),
            id: 1,
            kind,
            engine_duration: 3,
            remaining: f32::INFINITY,
            seconds: 0.0,
            creator: ObjectId(creator),
            ability: 91,
            flags: 0,
            integers: vec![],
            floats: vec![],
            objects: vec![],
        };
        // Slot_15's bear (140231) holds the hero's summon (121) and a lock; the hero's own summon is made by itself
        let bear = [effect(1039, 121), effect(EFFECT_TYPE_SUMMON, 121)];
        assert_eq!(summoner_of(140231, &bear), Some(121));
        let hero = [effect(EFFECT_TYPE_SUMMON, 121)];
        assert_eq!(summoner_of(121, &hero), None);
        // A creature with no summon effect, or a summon with no creator, is not a summon
        assert_eq!(summoner_of(7166, &[effect(1012, 7166)]), None);
        assert_eq!(summoner_of(5, &[effect(EFFECT_TYPE_SUMMON, 0)]), None);
    }

    fn creature(template: &str, membership: Option<i8>) -> Record {
        let mut r = Record::new();
        r.set(L::TEMPLATERESREF, Value::String(template.into()));
        r.set(L::POSITION, Value::Vector3f([1.0, 2.0, 3.0]));
        r.set(L::ORIENTATION, Value::Quaternionf([0.0, 0.0, 0.0, 1.0]));
        let mut stat = Record::new();
        stat.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(15));
        stat.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(7.0));
        let mut sheet = Record::new();
        sheet.set(
            L::SAVEGAME_STATLIST,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(stat)]),
        );
        r.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        if let Some(flag) = membership {
            r.set(PARTY_MEMBER, Value::Sint8(flag));
        }
        r
    }

    /// A tree with the same shape as a real save's (see the probes), for the extraction.
    fn sample() -> Record {
        let mut hero = creature("default_player", None);
        hero.set(L::SAVEGAME_OBJECT_NAME, Value::TlkString(1, "Hero".into()));
        let mut item = Record::new();
        item.set(L::TEMPLATERESREF, Value::String("it_sword".into()));
        let mut campaign = Record::new();
        campaign.set(CURRENT_AREA, Value::String("tomb".into()));
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut party = Record::new();
        party.set(L::SAVEGAME_MONEY, Value::Sint32(40));
        party.set(
            PARTY_SEEN_LINES,
            Value::List(
                aurora::gff4::FieldType::Uint32,
                vec![Value::Uint32(107028), Value::Uint32(142444)],
            ),
        );
        party.set(
            POOL,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    Value::Struct(creature("gen00fl_alistair", Some(1))),
                    Value::Struct(creature("gen00fl_zevran", Some(2))),
                ],
            ),
        );
        party.set(
            L::SAVEGAME_BACKPACK,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(item)]),
        );
        let mut plot = Record::new();
        plot.set(PLOT_GUID, Value::String("ABC".into()));
        plot.set(16403, Value::Uint32(0b101));
        plot.set(16404, Value::Uint32(1 << 31));
        plot.set(16405, Value::Uint32(0));
        plot.set(16406, Value::Uint32(0));
        let mut manager = Record::new();
        manager.set(
            PLOT_LIST,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(plot)]),
        );
        party.set(PLOT_MANAGER, Value::Struct(manager));
        let mut root = Record::new();
        root.set(L::SAVEGAME_CAMPAIGN, Value::Struct(campaign));
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        root.set(L::SAVEGAME_PARTYLIST, Value::Struct(party));
        root
    }

    /// A creature's worn items are the ones of its active weapon set (16218). The real saves hold the other set's weapons
    /// in POSITION y 1 (Slot_12: the hero's bow beside a sword, Leliana's daggers beside her bow): they are the other set's
    /// (at their slots, with their stack), and do not take the slot of the active set's weapon. Before, every item was
    /// worn in its slot, so the bow took the sword's slot 0 (the hero wielded the bow with its active set 0), and the last
    /// item won.
    #[test]
    fn the_active_weapon_set_is_worn_and_the_other_sets_weapons_are_kept_in_their_set() {
        let item = |slot: f32, set: f32, template: &str| {
            let mut i = Record::new();
            i.set(L::POSITION, Value::Vector3f([slot, set, 0.0]));
            i.set(L::TEMPLATERESREF, Value::String(template.into()));
            i.set(ITEM_STACK, Value::Sint32(1));
            Value::Struct(i)
        };
        let worn_in = |active: Option<u32>, items: Vec<Value>| {
            let mut r = creature("gen00fl_leliana", None);
            r.set(
                EQUIPMENT_ITEMS,
                Value::List(aurora::gff4::FieldType::Struct, items),
            );
            if let Some(set) = active {
                r.set(EQUIPMENT_ACTIVE_SET, Value::Uint8(set as u8));
            }
            member(&r, "companion").expect("the companion reads")
        };
        // Set 0 active (the hero of Slot_12): the sword and the axe are worn, the bow is set 1's and stowed.
        let hero = worn_in(
            Some(0),
            vec![
                item(0.0, 0.0, "sword"),
                item(1.0, 0.0, "axe"),
                item(4.0, 0.0, "armor"),
                item(0.0, 1.0, "bow"),
            ],
        );
        assert_eq!(hero.weapon_set, 0);
        assert_eq!(
            hero.equipped,
            [
                (0, "sword".into(), 1),
                (1, "axe".into(), 1),
                (4, "armor".into(), 1)
            ]
        );
        assert_eq!(hero.other_set, [(0, "bow".to_string(), 1, 1)]);
        assert!(hero.carried.is_empty());
        // Set 1 active (Leliana in Slot_12): the bow and the armour are worn; the two daggers of set 0 are stowed.
        let leliana = worn_in(
            Some(1),
            vec![
                item(0.0, 1.0, "bow"),
                item(4.0, 1.0, "armor"),
                item(0.0, 0.0, "dagger"),
                item(1.0, 0.0, "dagger"),
            ],
        );
        assert_eq!(leliana.weapon_set, 1);
        assert_eq!(
            leliana.equipped,
            [(0, "bow".into(), 1), (4, "armor".into(), 1)]
        );
        assert_eq!(
            leliana.other_set,
            [
                (0, "dagger".to_string(), 1, 1),
                (1, "dagger".to_string(), 1, 1)
            ]
        );
        assert!(leliana.carried.is_empty());
        // A record with no set label (a layout 7 save of the port, or a record of a list that has none) is set 0.
        let none = worn_in(None, vec![item(0.0, 0.0, "staff")]);
        assert_eq!(none.weapon_set, 0);
        assert_eq!(none.equipped, [(0, "staff".into(), 1)]);
    }

    #[test]
    fn the_hero_look_is_read_from_the_save() {
        let mut hero = creature("default_player", None);
        hero.set(
            L::SAVEGAME_HEAD_MORPH,
            Value::List(
                aurora::gff4::FieldType::Uint8,
                vec![Value::Uint8(71), Value::Uint8(70)],
            ),
        );
        let mut look = Record::new();
        look.set(L::SAVEGAME_APPEARANCE_GENDER, Value::Uint8(2));
        hero.set(L::SAVEGAME_APPEARANCE, Value::Struct(look));
        hero.set(L::CREATURE_RACE, Value::Uint32(1));
        let worn = |slot: f32, template: &str| {
            let mut item = Record::new();
            item.set(L::POSITION, Value::Vector3f([slot, 0.0, 0.0]));
            item.set(L::TEMPLATERESREF, Value::String(template.into()));
            Value::Struct(item)
        };
        hero.set(
            EQUIPMENT_ITEMS,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    worn(4.0, "gen_im_arm_cht_lgt_rlr"),
                    worn(11.0, "gen_im_acc_amu_war"),
                ],
            ),
        );
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut root = sample();
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        let r = restore_from_tree(&root).unwrap();
        assert_eq!(r.hero.head_morph, vec![71, 70]);
        assert_eq!(r.hero.gender, Some(2));
        assert_eq!(r.hero.race, Some(1));
        assert_eq!(
            r.hero.equipped,
            vec![
                (4, "gen_im_arm_cht_lgt_rlr".to_string(), 1),
                (11, "gen_im_acc_amu_war".to_string(), 1)
            ]
        );
    }

    #[test]
    fn the_heros_race_is_the_one_the_save_holds_not_its_template() {
        // The hero is built from `default_player`; a loaded save's race must reach the hero's record, as the scripts
        // read it with GetCreatureRacialType (the elf and dwarf lines, pass 415)
        use crate::world::{object_type, test_world, Object};
        let mut hero = creature("default_player", None);
        hero.set(L::CREATURE_RACE, Value::Uint32(1));
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut root = sample();
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        let restore = restore_from_tree(&root).unwrap();
        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(pc);
        world.ensure_creature(pc);
        world
            .rules
            .creatures
            .get_mut(&pc)
            .expect("the hero's record")
            .race = 3;
        world
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        assert_eq!(world.rules.creatures[&pc].race, 1);
    }

    #[test]
    fn a_new_games_hero_writes_its_race_and_a_reload_gives_it_back() {
        // Pass 724: a new game's hero holds no look (`HeroLook` is empty until a save is loaded), and its record's race was
        // not written, so the reload rebuilt the record with race 0 and `pre100pt_ritual` (GetCreatureRacialType) played no
        // Joining cutscene for an elf
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(pc);
        world.ensure_creature(pc);
        world.set_creature_race(pc, 2);
        assert_eq!(world.hero_look.race, None);
        let record = world.character_record(pc, true);
        assert_eq!(record.get(L::CREATURE_RACE), Some(&Value::Uint32(2)));
    }

    #[test]
    fn a_module_object_local_names_the_object_that_took_the_saved_ids_place() {
        // `PARTY_LEADER_STORE` holds a save's object id; the load makes new objects, so the local follows the id map
        // (pass 719: the gate leader was an unknown id, `IsObjectValid` false, the gate defence was skipped)
        use crate::world::{object_type, test_world, Object};
        let mut restore = restore_from_tree(&sample()).unwrap();
        restore.hero.id = 160028;
        restore
            .variables
            .push(("PARTY_LEADER_STORE".into(), ScriptValue::Object(160028)));
        restore
            .variables
            .push(("SOMEONE_ELSE".into(), ScriptValue::Object(99)));
        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(pc);
        world.ensure_creature(pc);
        world.restore_plots_and_variables(&restore);
        world
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let module = world.ensure_module();
        let vars = &world.object(module).expect("the module").vars;
        assert_eq!(
            vars.get("PARTY_LEADER_STORE"),
            Some(&nwscript::Variable::Object(pc))
        );
        // an id no restored object took keeps the save's value
        assert_eq!(
            vars.get("SOMEONE_ELSE"),
            Some(&nwscript::Variable::Object(nwscript::ObjectId(99)))
        );
    }

    #[test]
    fn a_save_loaded_in_the_gate_defence_draws_the_army_set() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "cli410ar_city_gates_defend"));
        world.current_area = Some(area);
        world.restore_army_hud();
        let g = crate::game_state::GLOBAL;
        assert_eq!(world.game.int(g, "PlotActionSet"), 1);
        assert_eq!(world.game.int(g, "PlotActionsEnabled"), 1);
        // a set a script chose is kept
        world.game.set_int(g, "PlotActionSet", 2);
        world.restore_army_hud();
        assert_eq!(world.game.int(g, "PlotActionSet"), 2);
    }

    /// The quickbar a save holds (the stat sheet's `Quickslots`, 16308) is the bar the restored hero shows: each ability in
    /// the slot the save names (16331), and an item slot (a potion, with its item tag 16312) empty, as the port has no item
    /// slots. Before, the restore ignored the list and built the bar from the hero's abilities, so Slot_2's hero showed
    /// its abilities in slots 1 to 5 and no potion (pass 447).
    #[test]
    fn a_restored_quickbar_is_the_slots_the_save_names() {
        use crate::world::{object_type, test_world, Object};
        let quick = |slot: u32, ability: i32, tag: &str| {
            let mut e = Record::new();
            e.set(16311, Value::Sint32(ability));
            e.set(16312, Value::String(tag.into()));
            e.set(16331, Value::Uint32(slot));
            Value::Struct(e)
        };
        let mut hero = creature("default_player", None);
        let mut sheet = Record::new();
        sheet.set(
            L::SAVEGAME_ABILITIES,
            Value::List(
                aurora::gff4::FieldType::Uint32,
                [3044, 11, 603, 3026, 100071]
                    .iter()
                    .map(|&a| Value::Uint32(a))
                    .collect(),
            ),
        );
        sheet.set(
            16308,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    quick(0, 3044, ""),
                    quick(6, 11, ""),
                    quick(7, 603, ""),
                    quick(8, 3026, ""),
                    quick(9, 100071, ""),
                    quick(13, 200010, "gen_im_qck_health_101"),
                ],
            ),
        );
        hero.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut root = sample();
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        let restore = restore_from_tree(&root).unwrap();

        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(pc);
        world
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        let shown: Vec<Option<i32>> = world
            .quickbar(pc)
            .iter()
            .map(|slot| slot.as_ref().map(|a| a.ability))
            .collect();
        assert_eq!(shown[0], Some(3044), "the first ability is in slot 1");
        assert_eq!(shown[6], Some(11));
        assert_eq!(shown[7], Some(603));
        assert_eq!(shown[8], Some(3026));
        assert_eq!(shown[9], Some(100071));
        assert!(
            shown[1..6].iter().all(Option::is_none),
            "the slots between are empty"
        );
        assert_eq!(
            shown[13], None,
            "the potion's slot holds an item, not an ability, so the ability list has none there"
        );
    }

    /// An item slot of the restored bar (pass 448): the potion the save holds in slot 13 is on the bar as an item, with
    /// its template in `ItemTag` and the carried stack of that template in `SourceItem.StackSize`. Before, the slot was
    /// empty (no item entries), so the HUD had no token for it.
    #[test]
    fn a_restored_item_slot_shows_the_carried_stack() {
        use crate::hud_backend::{HudArea, HudFeed};
        use crate::world::{object_type, test_world, Object};
        use flash::avm::HostValue;
        use std::rc::Rc;
        let mut hero = creature("default_player", None);
        let mut sheet = Record::new();
        let mut potion = Record::new();
        potion.set(16311, Value::Sint32(200010));
        potion.set(16312, Value::String("gen_im_qck_health_101".into()));
        potion.set(16331, Value::Uint32(13));
        sheet.set(
            16308,
            Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(potion)]),
        );
        hero.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut root = sample();
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        let restore = restore_from_tree(&root).unwrap();

        let mut world = test_world();
        let pc = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(pc);
        world
            .apply_restore(pc, &restore)
            .expect("the restore applies");
        // Eight potions carried by the hero, with the ability the blueprint names
        let item = world
            .create_item(pc, "gen_im_qck_health_101", "", 8)
            .expect("the hero is an owner");
        world.game.set_int(item, "ItemAbility", 200010);

        let values = HudFeed::default()
            .update(&mut world, &HudArea::default())
            .set;
        let get = |name: &str| {
            values
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.clone())
        };
        let slot = "GUI.SelectedChar.Stats.QuickSlots.13";
        assert_eq!(
            get(&format!("{slot}.ItemTag")),
            Some(HostValue::String(Rc::from("gen_im_qck_health_101")))
        );
        assert_eq!(
            get(&format!("{slot}.SourceItem.StackSize")),
            Some(HostValue::Number(8.0))
        );
        // The next save writes the item entry in the same slot, with the template the save names
        let record = world.character_record(pc, true);
        let saved = member(&record, "test").expect("the member reads back");
        assert!(
            saved.quickslots.unwrap_or_default().contains(&SavedSlot {
                slot: 13,
                ability: 200010,
                item: "gen_im_qck_health_101".into(),
            }),
            "the potion's entry is written in slot 13"
        );
    }

    #[test]
    fn the_hero_tactics_are_read_from_the_save() {
        let mut hero = creature("default_player", None);
        let entry = |enabled: u8, target: u32, condition: u32, command: u32, ability: u32| {
            let mut e = Record::new();
            e.set(TACTIC_ENABLED, Value::Uint8(enabled));
            e.set(TACTIC_TARGET, Value::Uint32(target));
            e.set(TACTIC_CONDITION, Value::Uint32(condition));
            e.set(TACTIC_COMMAND, Value::Uint32(command));
            e.set(TACTIC_ABILITY, Value::Uint32(ability));
            Value::Struct(e)
        };
        let mut block = Record::new();
        block.set(
            TACTIC_LIST,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![entry(1, 1, 149, 4, 3044), entry(0, 3, 74, 4, 9)],
            ),
        );
        hero.set(TACTICS, Value::Struct(block));
        let mut player = Record::new();
        player.set(L::SAVEGAME_PLAYERCHAR_CHAR, Value::Struct(hero));
        let mut root = sample();
        root.set(L::SAVEGAME_PLAYERCHAR, Value::Struct(player));
        let r = restore_from_tree(&root).unwrap();
        assert_eq!(
            r.hero.tactics,
            vec![
                Tactic {
                    enabled: true,
                    target_type: 1,
                    condition: 149,
                    command: 4,
                    command_param: 3044,
                    command_item: 0,
                    ..Default::default()
                },
                Tactic {
                    enabled: false,
                    target_type: 3,
                    condition: 74,
                    command: 4,
                    command_param: 9,
                    command_item: 0,
                    ..Default::default()
                },
            ]
        );
    }

    /// The primary world map's pin states of a real save (Slot_5) are read: Redcliffe is active (2), Lothering destroyed (6).
    /// Awakening's Warden import from a retail save (pass 788): the Slot_21 hero's level, class, attributes, abilities,
    /// worn gear, gold and Origins plot flags go onto a fresh hero of an installed world.
    #[test]
    #[ignore = "needs DAO_PATH and DAO_SAVES with Slot_21"]
    fn an_origins_save_imports_its_hero_into_a_fresh_world() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("DAO_PATH"));
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_21/savegame.das")).unwrap();
        let restore = restore_from_tree(&crate::das::parse(&bytes).unwrap()).unwrap();
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(std::sync::Arc::new(rm));
        world.set_resource_names(&names);
        let pc = world.create_fake_pc();
        let warnings = world.import_origins_hero(pc, &restore);
        eprintln!("import warnings: {warnings:?}");
        let stat = |id: i32| {
            restore
                .hero
                .stats
                .iter()
                .find(|s| s.0 == id)
                .map_or(0.0, |s| s.1)
        };
        assert!(stat(15) > 1.0, "the save's hero is past level 1");
        for id in [15, 19, 27, 0, 1, 2, 3, 4, 5] {
            assert_eq!(world.rules.base(pc, id), stat(id), "stat {id}");
        }
        let back = member(&world.character_record(pc, true), "test").unwrap();
        for ability in &restore.hero.abilities {
            assert!(back.abilities.contains(ability), "ability {ability}");
        }
        assert_eq!(
            back.equipped.len(),
            restore.hero.equipped.len(),
            "the worn gear"
        );
        assert!(!world.backpack().carried.is_empty() || restore.backpack.is_empty());
        assert_eq!(world.game.int_or(pc, "Money", 0), restore.money);
        assert!(!restore.plots.is_empty());
        for (key, bits) in &restore.plots {
            let guid = world.script.plots.canonical_guid(&world.resources, key);
            for &bit in bits {
                assert!(world.plot_flags().get(&guid, bit), "{key} flag {bit}");
            }
        }
        eprintln!(
            "imported: level {} class {} abilities {} worn {} backpack {} gold {} plots {}",
            stat(15),
            stat(27),
            back.abilities.len(),
            back.equipped.len(),
            world.backpack().carried.len(),
            world.game.int_or(pc, "Money", 0),
            restore.plots.len()
        );
    }

    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_world_map_states_match_slot_5() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_5/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        eprintln!(
            "world map states: {} pins, first {:?}",
            r.world_map_states.len(),
            &r.world_map_states[..3.min(r.world_map_states.len())]
        );
        let get = |tag: &str| {
            r.world_map_states
                .iter()
                .find(|(t, _)| t == tag)
                .map(|(_, s)| *s)
        };
        assert_eq!(get("wml_wow_redcliffe"), Some(2));
        assert_eq!(get("wml_wow_lothering"), Some(6));
    }

    /// The saves made in Denerim (Slot_15, 16, 17 of the sample saves) name the city map `denerim` as their primary map
    /// (`SAVEGAME_WORLDMAP_PRIMARY`, label 16781): it is read as the alternate map (pass 672), with the city's pins. A save
    /// made on the Wide Open World (Slot_13) has none.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_denerim_saves_name_the_city_map_primary() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        for slot in ["Slot_15", "Slot_16", "Slot_17"] {
            let bytes =
                std::fs::read(std::path::Path::new(&dir).join(slot).join("savegame.das")).unwrap();
            let r = restore_from_tree(&crate::das::parse(&bytes).unwrap()).unwrap();
            let (alt, pins) = r.world_map_primary.expect("a primary map in the save");
            assert_eq!(alt, crate::world_map::AltMap::Denerim, "{slot}");
            assert!(
                pins.iter().any(|(tag, _)| tag == "wml_den_alienage"),
                "{slot}: the city map's pins"
            );
        }
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_13/savegame.das")).unwrap();
        let r = restore_from_tree(&crate::das::parse(&bytes).unwrap()).unwrap();
        assert!(
            r.world_map_primary.is_none(),
            "Slot_13: the Wide Open World"
        );
    }

    /// The hero's abilities of a real save (Slot_2) come back into the port's ability list (ignored test, DAO_SAVES):
    /// the 10 talents of 16306, then the 7 skills of 16307 (the hero's record, the save's own lists). Pass 192.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_hero_abilities_match_slot_2() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_2/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        assert_eq!(
            r.hero.abilities,
            vec![
                3080, 4020, 603, 100001, 3044, 6, 3026, 100002, 21, 11, 4001, 4002, 100071, 100100,
                100011, 100012, 100013
            ]
        );
    }

    /// The quickbars of a real save (Slot_2) as the save holds them (ignored test, DAO_SAVES, pass 447): the hero's five
    /// abilities in slots 0, 6, 7, 8, 9 and a potion in slot 13 (an item slot: 0 here), Alistair's in slots 0, 1, 8, 9 and
    /// the potion in 13. The dump's labels: 16308 the list, 16311 the ability, 16312 the item tag, 16331 the slot.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_quickbars_match_slot_2() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_2/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        let ability = |slot: i32, ability: i32| SavedSlot {
            slot,
            ability,
            item: String::new(),
        };
        let potion = |slot: i32| SavedSlot {
            slot,
            ability: 200010,
            item: "gen_im_qck_health_101".into(),
        };
        assert_eq!(
            r.hero.quickslots,
            Some(vec![
                ability(0, 3044),
                ability(6, 11),
                ability(7, 603),
                ability(8, 3026),
                ability(9, 100071),
                potion(13)
            ])
        );
        let alistair = r
            .companions
            .iter()
            .find(|c| c.template == "gen00fl_alistair")
            .expect("Alistair is in the party");
        assert_eq!(
            alistair.quickslots,
            Some(vec![
                ability(0, 617),
                ability(1, 1),
                ability(8, 13),
                ability(9, 808),
                potion(13)
            ])
        );
    }

    /// The hero's tactic list of a real save (Slot_5) as the save holds it. Needs DAO_SAVES, the
    /// `Saves` folder of a sample set.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves"]
    fn the_real_hero_tactics_match_slot_5() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_5/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        // Hand-read from the dump: the Self entry with HP-free condition 149, then the enemy rows
        let first = r.hero.tactics[0];
        assert_eq!(
            (first.enabled, first.target_type, first.condition),
            (true, 1, 149)
        );
        assert_eq!((first.command, first.command_param), (4, 3044));
        assert_eq!(r.hero.tactics.len(), 5);
    }

    /// The tactics block holds the real saves' field types and its enabled switch (pass 712: the original dropped a block
    /// without the switch and wrote its default table). The values are the first entry of Slot_5's hero (above): enabled,
    /// target 1, condition 149 (a Uint16), command 4 and ability 3044 (Sint32 both).
    #[test]
    fn the_tactics_block_has_the_real_types_and_its_enabled_switch() {
        let first = Tactic {
            enabled: true,
            target_type: 1,
            condition: 149,
            command: 4,
            command_param: 3044,
            ..Default::default()
        };
        let block = tactics_block(&[first], None, None);
        assert_eq!(block.get(TACTICS_ENABLED), Some(&Value::Uint8(1)));
        let Some(Value::List(_, entries)) = block.get(TACTIC_LIST) else {
            panic!("no entry list");
        };
        let Value::Struct(entry) = &entries[0] else {
            panic!("no entry");
        };
        assert_eq!(entry.get(TACTIC_ENABLED), Some(&Value::Uint8(1)));
        assert_eq!(entry.get(TACTIC_TARGET), Some(&Value::Uint8(1)));
        assert_eq!(entry.get(TACTIC_CONDITION), Some(&Value::Uint16(149)));
        assert_eq!(entry.get(TACTIC_COMMAND), Some(&Value::Sint32(4)));
        assert_eq!(entry.get(TACTIC_ABILITY), Some(&Value::Sint32(3044)));
        assert_eq!(
            entry.get(TACTIC_TEXT_A),
            Some(&Value::String(String::new()))
        );
        let mut record = Record::new();
        record.set(TACTICS, Value::Struct(block));
        let back = tactics_of(&record);
        assert_eq!(
            (back[0].enabled, back[0].condition, back[0].command_param),
            (true, 149, 3044)
        );
    }

    /// Prints the tactic entries of every real save's creatures (hero and companions) with their command types, to find
    /// which entries use the item commands (15 to 18) and the modes (5, 6). Needs DAO_SAVES.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves; prints the tactic commands"]
    fn print_every_real_tactic_command() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        for n in 1..=21 {
            let path = std::path::Path::new(&dir).join(format!("Slot_{n}/savegame.das"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let root = crate::das::parse(&bytes).unwrap();
            let r = restore_from_tree(&root).unwrap();
            let members = std::iter::once(&r.hero).chain(r.companions.iter());
            for m in members {
                for t in &m.tactics {
                    println!(
                        "TACTIC slot {n} {} enabled {} target {} condition {} command {} param {}",
                        m.template,
                        t.enabled,
                        t.target_type,
                        t.condition,
                        t.command,
                        t.command_param
                    );
                }
            }
        }
    }

    /// The extra labels of a tactic entry (16818, 16819, 16837, 16838: the target and condition objects of the exe's
    /// entry, `GetTacticTargetObject` reads entry +0x84): what the real saves hold in them.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves; prints the entries' object fields"]
    fn print_every_real_tactic_object_field() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        for n in 1..=21 {
            let path = std::path::Path::new(&dir).join(format!("Slot_{n}/savegame.das"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let root = crate::das::parse(&bytes).unwrap();
            let mut found = Vec::new();
            fn walk(v: &Value, out: &mut Vec<String>) {
                match v {
                    Value::Struct(r) => {
                        if r.get(TACTIC_ENABLED).is_some() {
                            let g = |l| format!("{:?}", r.get(l));
                            out.push(format!(
                                "t{} c{} 16818={} 16819={} 16837={} 16838={}",
                                g(TACTIC_TARGET),
                                g(TACTIC_CONDITION),
                                g(16818),
                                g(16819),
                                g(16837),
                                g(16838)
                            ));
                        }
                        for (_, c) in r.fields() {
                            walk(c, out);
                        }
                    }
                    Value::List(_, items) => items.iter().for_each(|c| walk(c, out)),
                    _ => {}
                }
            }
            walk(&Value::Struct(root), &mut found);
            for f in found {
                println!("TACTICOBJ slot {n} {f}");
            }
        }
    }

    /// The effect types the real saves hold on creatures (the engine keeps an effect only when the creature's APPLY_EFFECT
    /// script did not veto it, `0x79fc10` reads the verdict at effect +0x48): counts per type over every slot.
    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves; prints the effect types"]
    fn print_every_real_effect_type() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let mut counts: std::collections::BTreeMap<i32, usize> = Default::default();
        for n in 1..=21 {
            let path = std::path::Path::new(&dir).join(format!("Slot_{n}/savegame.das"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let root = crate::das::parse(&bytes).unwrap();
            fn walk(v: &Value, counts: &mut std::collections::BTreeMap<i32, usize>) {
                match v {
                    Value::Struct(r) => {
                        if let (Some(_), Some(Value::Sint32(t))) = (
                            r.get(crate::save_effects::EFFECT_ID),
                            r.get(crate::save_effects::EFFECT_TYPE),
                        ) {
                            *counts.entry(*t).or_default() += 1;
                        }
                        for (_, c) in r.fields() {
                            walk(c, counts);
                        }
                    }
                    Value::List(_, items) => items.iter().for_each(|c| walk(c, counts)),
                    _ => {}
                }
            }
            walk(&Value::Struct(root), &mut counts);
        }
        println!("EFFECT_TYPES {counts:?}");
    }

    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves; prints every real slot's dog"]
    fn the_real_dog_bases_print() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        for n in 1..=21 {
            let path = std::path::Path::new(&dir).join(format!("Slot_{n}/savegame.das"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let root = crate::das::parse(&bytes).unwrap();
            let r = restore_from_tree(&root).unwrap();
            for c in r.companions.iter().filter(|c| c.template.contains("dog")) {
                let base = |index: i32| c.stats.iter().find(|(i, _)| *i == index).map(|(_, v)| *v);
                println!(
                    "slot {n} {} attack {:?} defense {:?}",
                    c.template,
                    base(9),
                    base(10)
                );
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_SAVES pointing at the sample saves (Slot_5 has the seven companions)"]
    fn the_real_slot5_companion_bases_print() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_5/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        println!("hero stats {:?}", r.hero.stats);
        for c in &r.companions {
            println!("companion {} stats {:?}", c.template, c.stats);
        }
    }

    #[test]
    #[ignore = "needs DAO_SAVES pointing at the scratch saves (Slot_3 with companions)"]
    fn the_real_slot3_companions_carry_their_tactics() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_3/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let r = restore_from_tree(&root).unwrap();
        println!("hero tactics {}", r.hero.tactics.len());
        for c in &r.companions {
            println!("companion {} tactics {:?}", c.template, c.tactics);
        }
        assert!(!r.companions.is_empty());
    }

    #[test]
    fn a_found_trap_is_written_to_the_placeables_record() {
        // 16259: the trap has been detected
        let found = PlaceableSave {
            trap_detected: true,
            variables: Vec::new(),
            id: 7,
            tag: "trap".into(),
            template: "plc_trap".into(),
            state: 0,
            useable: 1,
            active: 1,
            health: Some(0),
            orientation: None,
            initial_fields: Record::new(),
            position: [0.0; 3],
            items: Vec::new(),
        };
        let entry = area_record("a", &[found], &[]);
        assert!(entry_objects(&entry).0[0].trap_detected);
    }

    #[test]
    fn an_area_record_keeps_each_objects_engine_id() {
        // Label 23 (`OBJECT_ID`): the queue names objects by it, so a record must hand back the id it was written with.
        let placeable = PlaceableSave {
            trap_detected: false,
            variables: Vec::new(),
            id: 65215,
            tag: "tag".into(),
            template: "plc".into(),
            state: 0,
            useable: 1,
            active: 1,
            health: Some(0),
            orientation: None,
            initial_fields: Record::new(),
            position: [1.0, 2.0, 3.0],
            items: Vec::new(),
        };
        let creature = CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 27392,
            template: "gen00fl_wynne".into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [4.0, 5.0, 6.0],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: Some(7),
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
        };
        let entry = area_record("area", &[placeable], &[creature]);
        let (placeables, creatures) = entry_objects(&entry);
        assert_eq!(placeables[0].id, 65215);
        assert_eq!(creatures[0].id, 27392);
    }

    #[test]
    fn an_area_creatures_stat_list_round_trips_through_its_record() {
        // Branka's health: base 1248.5, modifier 120, current 1638.5; Constitution (6) has a base only.
        let branka = CreatureSave {
            current_health: Some(1638.5),
            stats: vec![(6, 61.0), (7, 1248.5)],
            modifiers: vec![(7, 120.0)],
            ..saved("orz540cr_branka", [0.0; 3])
        };
        let (_, creatures) =
            entry_objects(&area_record("area", &[], std::slice::from_ref(&branka)));
        assert_eq!(creatures[0].stats, branka.stats);
        assert_eq!(creatures[0].modifiers, branka.modifiers);
        assert_eq!(creatures[0].current_health, Some(1638.5));

        // A health current with no base is kept as an entry of its own
        let wounded = CreatureSave {
            current_health: Some(4.0),
            ..saved("gen_wounded", [0.0; 3])
        };
        let (_, creatures) = entry_objects(&area_record("area", &[], &[wounded]));
        assert_eq!(creatures[0].current_health, Some(4.0));
        assert!(creatures[0].stats.is_empty());
    }

    #[test]
    fn an_area_creatures_instance_tag_survives_native_and_legacy_records() {
        use crate::world::{object_type, Object};

        let mut world = crate::world::test_world();
        let area = world.insert(Object::new(object_type::AREA, "thaig"));
        world.current_area = Some(area);
        let mut spider = Object::new(object_type::CREATURE, "authored_spider");
        spider.resref = "spider_giant".into();
        spider.area = Some(area);
        spider.active = true;
        let spider = world.insert(spider);

        let mut legacy = Record::new();
        legacy.set(TEMPLATE, Value::String("spider_giant".into()));
        legacy.set(OBJECT_ACTIVE, Value::Sint32(1));
        let records = |spider: Record| {
            let mut area = Record::new();
            area.set(
                AREA_CREATURES,
                Value::List(aurora::gff4::FieldType::Struct, vec![Value::Struct(spider)]),
            );
            entry_objects(&area).1
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &records(legacy.clone()), None, &mut warnings);
        assert_eq!(world.objects_with_tag("authored_spider"), &[spider]);
        let (placeables, creatures) = world.area_save_objects();
        let fresh = area_record("thaig", &placeables, &creatures);
        assert_eq!(entry_objects(&fresh).1[0].tag, "authored_spider");

        legacy.set(PLACEABLE_TAG, Value::String("native_spider".into()));
        world.restore_area_records(&[], &records(legacy.clone()), None, &mut warnings);
        assert_eq!(world.objects_with_tag("native_spider"), &[spider]);
        assert!(world.objects_with_tag("authored_spider").is_empty());
        let (placeables, creatures) = world.area_save_objects();
        let fresh = area_record("thaig", &placeables, &creatures);
        assert_eq!(entry_objects(&fresh).1[0].tag, "native_spider");

        legacy.set(PLACEABLE_TAG, Value::String(String::new()));
        world.restore_area_records(&[], &records(legacy), None, &mut warnings);
        assert_eq!(world.objects_with_tag("native_spider"), &[spider]);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn a_restored_area_creature_takes_its_saved_bases_and_modifier() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "orz540ar_anvil_of_the_void"));
        world.current_area = Some(area);
        let mut branka = Object::new(object_type::CREATURE, "branka");
        branka.resref = "orz540cr_branka".into();
        branka.position = [3.0, 4.0, 0.0];
        branka.area = Some(area);
        branka.active = true;
        let branka = world.insert(branka);
        // The blueprint's own health base, which the save's replaces
        world
            .rules
            .set_base(branka, crate::rules::tables::HEALTH, 761.0);
        let saved = CreatureSave {
            current_health: Some(1638.5),
            stats: vec![(6, 61.0), (crate::rules::tables::HEALTH, 1248.5)],
            modifiers: vec![(crate::rules::tables::HEALTH, 120.0)],
            ..saved("orz540cr_branka", [3.0, 4.0, 0.0])
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], std::slice::from_ref(&saved), None, &mut warnings);
        assert!(warnings.is_empty(), "the creature is matched: {warnings:?}");
        let health = crate::rules::tables::HEALTH;
        assert_eq!(world.rules.base(branka, health), 1248.5);
        assert_eq!(world.rules.base(branka, 6), 61.0);
        assert_eq!(world.rules.modifier(branka, health), 120.0);
    }

    /// The army soldiers' event script (`SetEventScript` cli000cr_army_ds, the area load's helper) is in the save's 16221 and a
    /// load puts it back: without it a loaded gate battle runs `creature_core`, no soldier's death is counted and the siege never ends
    /// (pass 701). A creature no script gave one keeps its blueprint's and writes none.
    #[test]
    fn a_creatures_event_script_survives_the_record_and_the_restore() {
        use crate::world::{object_type, test_world, Object};
        let soldier = CreatureSave {
            script: Some("cli000cr_army_ds".into()),
            ..saved("genlock_dagger", [3.0, 4.0, 0.0])
        };
        let plain = saved("genlock_axe", [5.0, 4.0, 0.0]);
        let (_, creatures) = entry_objects(&area_record("area", &[], &[soldier.clone(), plain]));
        assert_eq!(creatures[0].script.as_deref(), Some("cli000cr_army_ds"));
        assert_eq!(creatures[1].script, None);

        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "cli400ar_city_gates"));
        world.current_area = Some(area);
        let mut dagger = Object::new(object_type::CREATURE, "genlock_dagger");
        dagger.resref = "genlock_dagger".into();
        dagger.position = [3.0, 4.0, 0.0];
        dagger.area = Some(area);
        dagger.active = true;
        dagger.script = Some("creature_core".into());
        let dagger = world.insert(dagger);
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &creatures[..1], None, &mut warnings);
        let now = world.object(dagger).expect("soldier");
        assert_eq!(now.script.as_deref(), Some("cli000cr_army_ds"));
        assert!(now.script_set, "the next save writes it again");
    }

    #[test]
    fn a_delayed_event_survives_a_save_and_fires_on_the_restored_object_at_its_time() {
        use crate::events::{Event, EventType, PendingEvent};
        use crate::save_events::read_queue;
        use crate::save_snapshot::Clock;
        use crate::world::{object_type, test_world, Object};
        use nwscript::Variable;

        // The save: a delayed event 5 s out, made 2 s before the save (the saved clock is 2000 ms)
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        let target = world.insert(Object::new(object_type::CREATURE, "target"));
        let mut event = Event::new(EventType(50009), hero, target);
        event.variables.set("event:i:1", Variable::Int(7));
        world.queue.delay(
            world.clock.now(),
            5.0,
            PendingEvent {
                event,
                script: None,
            },
        );
        world.tick(2.0);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let events = read_queue(&root);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].ints,
            vec![0, 7],
            "the event's int variable 1 is kept"
        );
        let clock_ms = saved_clock(&root);
        assert_eq!(clock_ms, Some(2000));

        // The load: the same creature in a new session, mapped by the save's id. 3 s remain.
        let mut loaded = test_world();
        let hero2 = loaded.create_fake_pc();
        loaded.set_hero_for_tests(hero2);
        let target2 = loaded.insert(Object::new(object_type::CREATURE, "target"));
        loaded.saved_ids.insert(target.0, target2);
        let mut warnings = Vec::new();
        loaded.requeue_saved_events(&events, clock_ms, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        loaded.tick(2.9);
        assert!(
            !loaded.dispatched.iter().any(|&(id, _)| id == target2),
            "not due before 3 s"
        );
        loaded.tick(0.2);
        assert!(
            loaded.dispatched.contains(&(target2, EventType(50009))),
            "due at 3 s on the restored creature"
        );

        // A target with no restored object is kept, with a warning: it fires at its time, and nothing receives it
        let mut unmapped = test_world();
        let mut warnings = Vec::new();
        unmapped.requeue_saved_events(&events, clock_ms, &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(unmapped.pending_events(), 1);
        unmapped.tick(10.0);
        assert_eq!(unmapped.pending_events(), 0);
    }

    /// The saved entries of Slot_14's army creature (`cli400cr_cheer`, saved id 158348): its 50006 (12 s) and 50007 (1 s).
    fn cheer_entries() -> Vec<crate::save_events::SavedEvent> {
        let entry = |event_type: i64, time: i64, target: u32| crate::save_events::SavedEvent {
            day: 0,
            time,
            priority: 10,
            caller: 158348,
            recipient: 158348,
            event_type,
            creator: 158348,
            target,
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
        vec![entry(50006, 12_000, u32::MAX), entry(50007, 1_000, 158348)]
    }

    /// Pass 473: an object local is written as a Uint32 (OBJECT_INVALID as 0xFFFFFFFF, the form the real saves hold
    /// `PARTY_STORE_SLOT_*` in), not dropped and not written signed.
    #[test]
    fn an_object_local_is_written_as_a_uint32_with_the_saves_invalid_value() {
        let mut vars = nwscript::VariableContainer::default();
        vars.set(
            "PARTY_STORE_SLOT_3",
            nwscript::Variable::Object(nwscript::ObjectId::INVALID),
        );
        vars.set(
            "AI_TARGET_OVERRIDE",
            nwscript::Variable::Object(nwscript::ObjectId(4156)),
        );
        let table = script_variables_table(&script_variables_of(&vars));
        let mut campaign = Record::new();
        campaign.set(SCRIPT_VARS, Value::Generic(table));
        let written: Vec<(String, Value)> = match campaign.get(SCRIPT_VARS) {
            Some(Value::Generic(t)) => t
                .fields()
                .iter()
                .filter_map(|(_, e)| match e {
                    Value::Struct(e) => Some((
                        text(e, SCRIPT_VAR_NAME, "name").ok()?,
                        e.get(SCRIPT_VAR_VALUE)?.clone(),
                    )),
                    _ => None,
                })
                .collect(),
            _ => panic!("the table"),
        };
        assert!(written.contains(&("PARTY_STORE_SLOT_3".into(), Value::Uint32(u32::MAX))));
        assert!(written.contains(&("AI_TARGET_OVERRIDE".into(), Value::Uint32(4156))));
        // Read back, the same values are objects again (the invalid one is the world's OBJECT_INVALID).
        let read = script_variables(&campaign).expect("the table reads back");
        let slot3 = read
            .iter()
            .find(|(n, _)| n == "PARTY_STORE_SLOT_3")
            .map(|(_, v)| v);
        assert_eq!(slot3, Some(&ScriptValue::Object(u32::MAX)));
        assert_eq!(
            script_variable(&ScriptValue::Object(u32::MAX)),
            nwscript::Variable::Object(nwscript::ObjectId::INVALID)
        );
    }

    /// Pass 473: the party's approval list is read in the save's order, every entry (the ones of companions the party
    /// does not hold too), with each talk string as the save has it (None for none).
    #[test]
    fn the_approval_list_is_read_in_the_saves_order_with_every_entry() {
        let entry = |id: i32, approval: i32, text: u32| {
            let mut e = Record::new();
            e.set(APPROVAL_OBJECT, Value::Sint32(id));
            e.set(APPROVAL_VALUE, Value::Sint32(approval));
            e.set(APPROVAL_TEXT, Value::TlkString(text, String::new()));
            Value::Struct(e)
        };
        let mut party = Record::new();
        party.set(
            PARTY_APPROVAL_LIST,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![
                    entry(4156, 100, 371489),
                    entry(152844, 100, 371487),
                    entry(7166, 0, 0),
                ],
            ),
        );
        let got = approval_entries(&party);
        assert_eq!(
            got,
            vec![
                SavedApproval {
                    id: 4156,
                    approval: 100,
                    description: Some(371489)
                },
                SavedApproval {
                    id: 152844,
                    approval: 100,
                    description: Some(371487)
                },
                SavedApproval {
                    id: 7166,
                    approval: 0,
                    description: None
                },
            ]
        );
    }

    #[test]
    fn the_saved_queue_replaces_what_the_load_queued() {
        // The load's entry runs the creature's SPAWN, and a cheering army creature's script queues its 50006 and 50007
        // (Pass 467: 65 such pairs on Slot_14, so the queue read 260 where the save holds 132). The save holds those
        // events already, so the load's copies are dropped, and the saved ones are the ones that fire, once each.
        use crate::events::{Event, EventType};
        use crate::world::{object_type, test_world, Object};

        let mut world = test_world();
        let creature = world.insert(Object::new(object_type::CREATURE, "cli400cr_cheer"));
        world.delay_event(12.0, Event::new(EventType(50006), creature, creature), None);
        world.delay_event(1.0, Event::new(EventType(50007), creature, creature), None);
        assert_eq!(world.pending_events(), 2, "the spawn's own events");

        world.saved_ids.insert(158348, creature);
        let mut warnings = Vec::new();
        world.requeue_saved_events(&cheer_entries(), Some(0), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            world.pending_events(),
            2,
            "the save's two events, and not the load's as well"
        );

        world.tick(13.0);
        for event_type in [50006, 50007] {
            let runs = world
                .dispatched
                .iter()
                .filter(|&&(id, ty)| id == creature && ty == EventType(event_type))
                .count();
            assert_eq!(runs, 1, "event {event_type} fires once");
        }
    }

    #[test]
    fn a_pulse_whose_zone_is_not_restored_stays_in_the_queue() {
        // Slot_14's Inferno is an area record with no port labels, so no zone is made for it, and its two type-74 pulses
        // (recipient and object 0 are the zone, saved id 159378) name no restored object. The save holds them, so they
        // stay in the queue with the saved id, and fire at their time into nothing.
        use crate::save_events::SavedEvent;
        use crate::world::test_world;

        let mut world = test_world();
        let pulse = SavedEvent {
            day: 0,
            time: 3_816,
            priority: 10,
            caller: 7166,
            recipient: 159378,
            event_type: 74,
            creator: 7166,
            target: 159378,
            ints: Vec::new(),
            floats: Vec::new(),
            booleans: Vec::new(),
            vectors: Vec::new(),
            orientations: Vec::new(),
            resources: Vec::new(),
            strings: Vec::new(),
            objects: vec![159378],
            script: String::new(),
        };
        let mut warnings = Vec::new();
        world.requeue_saved_events(std::slice::from_ref(&pulse), Some(0), &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(world.pending_events(), 1, "kept, as the save holds it");
        world.tick(3.0);
        assert_eq!(world.pending_events(), 1, "not due before 3.816 s");
        world.tick(1.0);
        assert_eq!(world.pending_events(), 0, "due at its time");
    }

    #[test]
    fn a_save_the_original_wrote_is_timed_from_its_world_timer() {
        // Slot_14 has no port clock. Its queue is on the world timer's clock: the timer is day 450332 at 5792442 ms, and
        // the entries are due at 5792437 to 5798281 ms of that day. Read as no clock (0), an entry is due 450332 days out.
        use crate::events::EventType;
        use crate::save_events::SavedEvent;
        use crate::world::{object_type, test_world, Object};

        let mut timer = Record::new();
        timer.set(L::SAVEGAME_WORLD_TIMER_DAY, Value::Uint32(450_332));
        timer.set(L::SAVEGAME_WORLD_TIMER_TIME, Value::Uint32(5_792_442));
        let mut game = Record::new();
        game.set(L::SAVEGAME_WORLD_TIMER, Value::Struct(timer));
        let mut root = Record::new();
        root.set(L::SAVEGAME_GAME_STATE, Value::Struct(game));
        let clock = saved_clock(&root);
        assert_eq!(clock, Some(450_332 * DAY_MS as i64 + 5_792_442));

        // An entry 1 s after the timer is due 1 s after the load (the spawn's events are not the only ones that fire)
        let mut world = test_world();
        let creature = world.insert(Object::new(object_type::CREATURE, "cli400cr_cheer"));
        world.saved_ids.insert(158348, creature);
        let entry = SavedEvent {
            day: 450_332,
            time: 5_793_442,
            priority: 10,
            caller: 158348,
            recipient: 158348,
            event_type: 50007,
            creator: 158348,
            target: 158348,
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
        let mut warnings = Vec::new();
        world.requeue_saved_events(std::slice::from_ref(&entry), clock, &mut warnings);
        world.tick(0.9);
        assert!(!world.dispatched.contains(&(creature, EventType(50007))));
        world.tick(0.2);
        assert!(world.dispatched.contains(&(creature, EventType(50007))));
    }

    #[test]
    fn a_queued_event_is_written_back_with_its_due_time_caller_and_creator() {
        // Pass 507: an entry is written back at its saved time to the ms, with the clock off a whole ms (0.0105 s) after the
        // load (the writer lost 1 ms to two truncations). An entry due before the load (5 ms) keeps its lateness, not the
        // load's instant. The caller and creator are the save's: a zone's pulse is called by the object it hits (41744)
        // and made by the zone (7166), which is not restored.
        use crate::save_events::SavedEvent;
        use crate::world::test_world;

        let entry = |time: i64, event_type: i64, caller: u32, creator: u32| SavedEvent {
            day: 450_332,
            time,
            priority: 10,
            caller,
            recipient: caller,
            event_type,
            creator,
            target: caller,
            ints: Vec::new(),
            floats: Vec::new(),
            booleans: vec![0, 1],
            vectors: vec![[21.0, 4.0, 0.5]],
            orientations: vec![[0.0, 0.0, 0.0, 1.0]],
            resources: vec!["spell.ncs".into()],
            strings: vec!["delayed".into()],
            objects: Vec::new(),
            script: String::new(),
        };
        let mut saved = vec![
            entry(5_792_437, 50006, 158_348, 158_348),
            entry(5_793_442, 74, 41_744, 7_166),
        ];
        let mut world = test_world();
        let mut warnings = Vec::new();
        world.requeue_saved_events(
            &saved,
            Some(450_332 * DAY_MS as i64 + 5_792_442),
            &mut warnings,
        );
        world.clock.advance(0.0105);
        let mut written = world.saved_queue();
        written.sort_by_key(|e| e.time);
        saved.sort_by_key(|e| e.time);
        assert_eq!(written, saved);
    }

    #[test]
    fn a_stat_entrys_current_value_is_read_beside_its_base() {
        // Health (index 7): base 190, the current 240 (16302). Stamina (8) has a base only.
        let mut health = Record::new();
        health.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(7));
        health.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(190.0));
        health.set(L::SAVEGAME_STATPROPERTY_CURRENT, Value::Float32(240.0));
        let mut stamina = Record::new();
        stamina.set(L::SAVEGAME_STATPROPERTY_INDEX, Value::Uint16(8));
        stamina.set(L::SAVEGAME_STATPROPERTY_BASE, Value::Float32(134.0));
        let mut sheet = Record::new();
        sheet.set(
            L::SAVEGAME_STATLIST,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![Value::Struct(health), Value::Struct(stamina)],
            ),
        );
        let mut hero = creature("default_player", None);
        hero.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        let m = member(&hero, "hero").unwrap();
        assert_eq!(m.stats, vec![(7, 190.0), (8, 134.0)]);
        assert_eq!(m.current, vec![(7, 240.0)]);
    }

    #[test]
    fn a_mages_spells_are_read_from_the_spell_list() {
        // A caster keeps its spells in 16305 and has no talent list (Morrigan, Slot_12). Both lists come back, the
        // talents first, so a warrior's list (no spells) reads as before.
        let mut sheet = Record::new();
        sheet.set(
            L::SAVEGAME_SPELLS,
            Value::List(
                aurora::gff4::FieldType::Uint32,
                vec![Value::Uint32(10104), Value::Uint32(10003)],
            ),
        );
        sheet.set(
            L::SAVEGAME_ABILITIES,
            Value::List(aurora::gff4::FieldType::Uint32, vec![Value::Uint32(4023)]),
        );
        let mut mage = creature("gen00fl_morrigan", None);
        mage.set(L::SAVEGAME_CREATURE_STATS, Value::Struct(sheet));
        let m = member(&mage, "mage").unwrap();
        assert_eq!(m.abilities, vec![4023, 10104, 10003]);
    }

    #[test]
    fn a_missing_hero_is_refused() {
        assert!(restore_from_tree(&Record::new()).is_err());
    }

    /// The Lothering arrival save lists seven backpack entries whose template is empty: they are empty slots, not
    /// items. Restored as items, a blank became an item with no blueprint, which the next area change then mishandled.
    #[test]
    fn a_blank_backpack_entry_is_no_item() {
        let mut blank = Record::new();
        blank.set(L::TEMPLATERESREF, Value::String(String::new()));
        let mut named = Record::new();
        named.set(L::TEMPLATERESREF, Value::String("it_sword".into()));
        let mut party = Record::new();
        party.set(
            L::SAVEGAME_BACKPACK,
            Value::List(
                aurora::gff4::FieldType::Struct,
                vec![Value::Struct(blank), Value::Struct(named)],
            ),
        );
        assert_eq!(
            item_stacks(&party, L::SAVEGAME_BACKPACK),
            [("it_sword".to_string(), 1, 1)]
        );
    }

    #[test]
    fn the_restore_takes_the_area_hero_active_party_money_and_items() {
        let r = restore_from_tree(&sample()).unwrap();
        assert_eq!(r.area, "tomb");
        assert_eq!(r.hero.template, "default_player");
        assert_eq!(r.hero.position, [1.0, 2.0, 3.0]);
        assert_eq!(r.hero.orientation, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(r.hero.stats, vec![(15, 7.0)]);
        assert!(
            r.hero.abilities.is_empty(),
            "the sample sheet has no ability list"
        );
        assert_eq!(r.hero.name.as_deref(), Some("Hero"));
        // Status 1: alistair is active. Status 2: zevran is in the camp.
        let companions: Vec<&str> = r.companions.iter().map(|c| c.template.as_str()).collect();
        assert_eq!(companions, ["gen00fl_alistair"]);
        assert_eq!(r.money, 40);
        assert_eq!(r.backpack, [("it_sword".to_string(), 1, 1)]);
        assert!(r.equipment.is_empty());
        assert_eq!(r.heard_lines, [107028, 142444]);
        // Word 0 bits 0 and 2; word 1 bit 31 is flag 63
        assert_eq!(r.plots, [("ABC".to_string(), vec![0, 2, 63])]);
    }

    fn saved(template: &str, at: [f32; 3]) -> CreatureSave {
        CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 0,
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
            position: at,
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

    #[test]
    fn match_records_pairs_the_nearest_of_the_same_template_and_leaves_the_rest() {
        let objects = [
            ("thug", [0.0, 0.0, 0.0]),
            ("thug", [10.0, 0.0, 0.0]),
            ("rat", [0.0, 0.0, 0.0]),
        ];
        let saved = [("thug", [9.0, 0.0, 0.0]), ("bag", [0.0, 0.0, 0.0])];
        let m = match_records(&objects, &saved, f32::INFINITY);
        assert_eq!(m.pairs, [(1, 0)], "the thug at 10 m is the nearer one");
        assert_eq!(m.objects_left, [0, 2]);
        assert_eq!(m.saved_left, [1]);
    }

    #[test]
    fn match_records_respects_the_distance_limit() {
        let objects = [("plc", [0.0, 0.0, 0.0])];
        let saved = [("plc", [0.0, 0.6, 0.0])];
        let m = match_records(&objects, &saved, 0.5);
        assert!(m.pairs.is_empty());
        assert_eq!(m.objects_left, [0]);
        assert_eq!(m.saved_left, [0]);
    }

    #[test]
    fn a_saved_utc_creature_is_matched_to_the_instance_of_its_template() {
        // The save names the creature `genlock_axe.utc` (and upper case in one save), the port's instance is
        // `genlock_axe`: the same blueprint, so the instance keeps its record instead of being destroyed and made again.
        let objects = [
            ("genlock_axe", [0.0, 0.0, 0.0], None),
            ("Genlock_Dagger", [5.0, 0.0, 0.0], None),
        ];
        let saved = [
            saved("genlock_axe.utc", [0.0, 0.0, 0.0]),
            saved("genlock_dagger.UTC", [5.0, 0.0, 0.0]),
        ];
        let m = plan_creatures(&objects, &saved);
        assert_eq!(m.pairs, [(0, 0), (1, 1)]);
        assert!(m.objects_left.is_empty());
        assert!(m.saved_left.is_empty());
    }

    #[test]
    fn raising_detail_adds_only_the_higher_tier_from_the_area_file() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        world.set_graphics_detail(2);
        let mut a = Object::new(object_type::AREA, "gates");
        a.resref = "gates".into();
        let area = world.insert(a);
        world.current_area = Some(area);
        world.visited_detail_classes.insert("gates".into(), 0);
        let mut put = |index: usize, importance: i32| {
            let mut c = Object::new(object_type::CREATURE, "soldier");
            c.area = Some(area);
            c.are_index = Some(index);
            c.resref = "soldier".into();
            c.importance = Some(importance);
            world.insert(c)
        };
        let existing = put(0, 0);
        let absent = put(1, 0);
        let added = put(2, 1);
        let mut saved = saved("soldier", [0.0; 3]);
        saved.are_index = Some(0);
        saved.importance = Some(0);
        world.restore_area_records(&[], &[saved], None, &mut Vec::new());
        assert!(world.object(existing).is_some());
        assert!(world.object(absent).is_none());
        assert!(world.object(added).is_some());
    }

    #[test]
    fn a_creature_with_no_saved_record_of_its_template_is_dead() {
        // Three hurlocks in the area, two saved (one moved): the third is dead.
        let objects = [
            ("hurlock", [0.0, 0.0, 0.0], None),
            ("hurlock", [5.0, 0.0, 0.0], None),
            ("hurlock", [9.0, 0.0, 0.0], None),
            ("guard", [1.0, 0.0, 0.0], None),
        ];
        let saved = [
            saved("hurlock", [6.0, 0.0, 0.0]),
            saved("hurlock", [100.0, 0.0, 0.0]),
            saved("guard", [1.0, 0.0, 0.0]),
        ];
        let m = plan_creatures(&objects, &saved);
        assert_eq!(m.pairs.len(), 3);
        // The nearest pairs go first: hurlock 1 with the hurlock at 6, hurlock 2 with the one at 100;
        // the hurlock at 0 is the one left over.
        assert_eq!(m.objects_left, [0], "one hurlock has no record");
        assert!(m.saved_left.is_empty());
        // The guard is matched to the guard, not to a hurlock.
        assert!(m.pairs.contains(&(3, 2)));
    }

    #[test]
    fn a_queued_event_with_no_target_is_delivered_to_its_recipient() {
        use crate::events::EventType;
        use crate::save_events::SavedEvent;
        use crate::world::{object_type, test_world, Object};

        // The real Slot_14 entries of type 50006 (the army's per-creature event): the entry's TargetID (16634)
        // is the creature, and the event's own target (16672) is OBJECT_INVALID. Both caller and creator are the creature.
        let mut world = test_world();
        let creature = world.insert(Object::new(
            object_type::CREATURE,
            "urn000cr_cultist_archer",
        ));
        world.saved_ids.insert(158348, creature);
        let entry = SavedEvent {
            day: 450332,
            time: 5792437,
            priority: 10,
            caller: 158348,
            recipient: 158348,
            event_type: 50006,
            creator: 158348,
            target: u32::MAX,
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
        // Due 1 s after the saved clock (the save's day count is 450332, so the clock is the due time less 1 s)
        let due_ms = 450332 * DAY_MS as i64 + 5_792_437;
        let saved_clock = Some(due_ms - 1_000);
        let mut warnings = Vec::new();
        world.requeue_saved_events(std::slice::from_ref(&entry), saved_clock, &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        world.tick(2.0);
        assert!(
            world.dispatched.contains(&(creature, EventType(50006))),
            "delivered to the creature"
        );

        // A recipient with no restored object is still dropped, with a warning
        let mut lost = test_world();
        let mut warnings = Vec::new();
        lost.requeue_saved_events(std::slice::from_ref(&entry), Some(0), &mut warnings);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    #[test]
    fn a_restored_corpse_queues_its_appearance_blood_pool() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "test_area"));
        world.current_area = Some(area);
        let corpse = world.create_fake_pc();
        let object = world.object_mut(corpse).unwrap();
        object.resref = "test_corpse".into();
        object.area = Some(area);
        world.creation.appearance.insert(corpse, 47);
        world.rules.tables.blood_pools.insert(47, 3);
        let mut record = saved("test_corpse", [0.0; 3]);
        record.current_health = Some(0.0);
        world.restore_area_records(&[], &[record], None, &mut Vec::new());
        assert!(world.is_dead(corpse));
        assert!(world.take_visual_requests().iter().any(|v| v.target == corpse && v.vfx == 1125));
    }

    #[test]
    fn a_restore_applies_the_saved_active_static_and_usable_states_both_ways() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let mut area = Object::new(object_type::AREA, "den200ar_market");
        area.resref = "den200ar_market".into();
        let area = world.insert(area);
        world.current_area = Some(area);
        // The door is unusable in the area file and the save says usable; the thug is static in the
        // file and the save says active (the first entry's SetObjectActive, which a load does not run)
        let mut door = Object::new(object_type::PLACEABLE, "door");
        door.resref = "den200ip_to_goldanas_house".into();
        door.position = [1.0, 2.0, 0.0];
        door.area = Some(area);
        door.usable = false;
        door.active = false;
        let door = world.insert(door);
        let mut thug = Object::new(object_type::CREATURE, "thug");
        thug.resref = "urn000cr_cultist_archer".into();
        thug.position = [3.0, 4.0, 0.0];
        thug.area = Some(area);
        thug.static_creature = true;
        let thug = world.insert(thug);
        let placeable = PlaceableSave {
            trap_detected: false,
            variables: Vec::new(),
            id: 7,
            tag: "door".into(),
            template: "den200ip_to_goldanas_house".into(),
            state: 0,
            useable: 1,
            active: 1,
            health: Some(0),
            orientation: None,
            initial_fields: Record::new(),
            position: [1.0, 2.0, 0.0],
            items: Vec::new(),
        };
        let mut archer = saved("urn000cr_cultist_archer", [3.0, 4.0, 0.0]);
        archer.id = 26725;
        archer.looping_animation = Some(844);
        archer.orientation = Some([0.0, 0.0, 0.6, 0.8]);
        let mut warnings = Vec::new();
        world.restore_area_records(
            std::slice::from_ref(&placeable),
            std::slice::from_ref(&archer),
            None,
            &mut warnings,
        );
        assert!(warnings.is_empty(), "every record is matched: {warnings:?}");
        let door_now = world.object(door).expect("door");
        assert!(door_now.usable && door_now.active, "the save's usable door");
        let thug_now = world.object(thug).expect("thug");
        assert!(
            thug_now.active && !thug_now.static_creature,
            "the save's active creature"
        );
        assert_eq!(world.saved_ids.get(&26725), Some(&thug));
        assert_eq!(thug_now.looping_animation, Some(844));
        assert_eq!(thug_now.orientation, [0.0, 0.0, 0.6, 0.8]);

        // And the other way: an unusable placeable and an inactive creature in the save
        let mut closed = placeable;
        closed.useable = 0;
        closed.active = 0;
        archer.active = 0;
        world.restore_area_records(&[closed], &[archer], None, &mut warnings);
        let door_now = world.object(door).expect("door");
        assert!(!door_now.usable && !door_now.active);
        let thug_now = world.object(thug).expect("thug");
        assert!(!thug_now.active && thug_now.static_creature);
    }

    /// A trigger the save holds off (its script turned it off when it fired) comes back off, with its locals, and a
    /// trigger the save does not name is destroyed (it destroyed itself). Before, the port never read the save's triggers, so
    /// a spent trigger fired again after a load (Slot_12's spirit cutscene).
    #[test]
    fn a_spent_trigger_is_off_after_the_restore_and_keeps_its_locals() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let mut area = Object::new(object_type::AREA, "orz540ar_anvil_of_the_void");
        area.resref = "orz540ar_anvil_of_the_void".into();
        let area = world.insert(area);
        world.current_area = Some(area);
        let place = [289.18, 91.31, -14.59];
        let mut spirit = Object::new(object_type::TRIGGER, "orz540tr_cs_spirit_app");
        spirit.resref = "orz540tr_cs_spirit_app".into();
        spirit.position = place;
        spirit.active = true;
        spirit.area = Some(area);
        let spirit = world.insert(spirit);
        let mut talk = Object::new(object_type::TRIGGER, "talk");
        talk.resref = "gen00tr_talk".into();
        talk.position = [1.0, 2.0, 0.0];
        talk.active = true;
        talk.area = Some(area);
        let talk = world.insert(talk);
        let mut other = Object::new(object_type::TRIGGER, "other");
        other.resref = "orz540tr_cs_spirit_app".into();
        other.position = [50.0, 50.0, 0.0];
        other.active = true;
        other.area = Some(area);
        let other = world.insert(other);
        let saved = vec![
            TriggerSave {
                template: "orz540tr_cs_spirit_app".into(),
                tag: String::new(),
                position: place,
                orientation: [0.0, 0.0, 0.0, 1.0],
                geometry: Vec::new(),
                active: 0,
                variables: Vec::new(),
            },
            TriggerSave {
                template: "gen00tr_talk".into(),
                tag: "restored_talk".into(),
                position: [1.0, 2.0, 0.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                geometry: Vec::new(),
                active: 0,
                variables: vec![(
                    "TRIG_TALK_SPEAKER".into(),
                    ScriptValue::Str("orz540cr_branka".into()),
                )],
            },
        ];
        world.restore_trigger_states(&saved);
        assert!(!world.object(spirit).expect("spirit").active);
        assert_eq!(world.object(spirit).unwrap().tag, "orz540tr_cs_spirit_app");
        let talk_now = world.object(talk).expect("talk");
        assert!(!talk_now.active);
        assert_eq!(talk_now.tag, "restored_talk");
        assert_eq!(
            talk_now.vars.get("TRIG_TALK_SPEAKER"),
            Some(&nwscript::Variable::String("orz540cr_branka".into()))
        );
        // A trigger the save does not name destroyed itself before the save (the 20 such triggers of the 21 real saves,
        // `gentr_autosave` and the plot triggers, all call DestroyObject in their scripts): it is gone again
        assert!(
            world.object(other).is_none(),
            "a trigger the save does not name is destroyed"
        );
    }

    /// The trigger list writes and reads back as it was: template, place, state and the locals.
    /// An area record holds `MinCreatureImportance` 1, so the original's reader does not spawn the area file's
    /// importance-1 creatures again over the saved ones; the schema writer takes the field.
    #[test]
    fn an_area_record_has_min_creature_importance_one() {
        let entry = area_record("area", &[], &[]);
        assert_eq!(entry.get(16020), Some(&Value::Sint32(1)));
        // the written record (a generic of area records, as the snapshot lays it) carries it through the schema writer
        let mut areas = Record::new();
        areas.set(0, Value::Struct(entry));
        let mut root = Record::new();
        root.set(L::SAVEGAME_AREALIST, Value::Generic(areas));
        let bytes = crate::das::write(&root).expect("the writer takes 16020");
        let back = crate::das::parse(&bytes).expect("parses");
        let text = format!("{back:?}");
        assert!(text.contains("16020"), "16020 survives the writer");
    }

    #[test]
    fn the_trigger_list_round_trips_through_an_area_record() {
        let triggers = vec![
            TriggerSave {
                template: "orz540tr_cs_spirit_app".into(),
                tag: String::new(),
                position: [289.18, 91.31, -14.59],
                orientation: [0.0, 0.0, 0.0, 1.0],
                geometry: Vec::new(),
                active: 0,
                variables: Vec::new(),
            },
            TriggerSave {
                template: "orz550tr_team_move".into(),
                tag: "orz550tr_team_move_east".into(),
                position: [1.5, -2.0, 0.25],
                orientation: [0.0, 0.0, 0.6, 0.8],
                geometry: vec![
                    [-2.0, -1.0, 0.25],
                    [2.5, -1.0, 0.25],
                    [2.5, 1.5, -0.25],
                    [-2.0, 1.5, -0.25],
                ],
                active: 1,
                variables: vec![
                    ("TRIGGER_COUNTER_1".into(), ScriptValue::Int(1)),
                    ("TRIGGER_AT_DEST_TAG".into(), ScriptValue::Str("1".into())),
                ],
            },
        ];
        let mut entry = area_record("area", &[], &[]);
        set_area_triggers(&mut entry, &triggers);
        let mut areas = Record::new();
        areas.set(0, Value::Struct(entry));
        let mut root = Record::new();
        root.set(AREA_LIST, Value::Generic(areas));
        let bytes = crate::das::write(&root).expect("write area triggers");
        let back = crate::das::parse(&bytes).expect("parse area triggers");
        let mut read = trigger_list(current_area_entry(&back, "area").expect("area"));
        for t in &mut read {
            t.variables.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let mut want = triggers.clone();
        for t in &mut want {
            t.variables.sort_by(|a, b| a.0.cmp(&b.0));
        }
        assert_eq!(read, want);
    }

    #[test]
    fn the_area_record_round_trips_through_the_restore_reader() {
        let placeables = vec![PlaceableSave {
            trap_detected: false,
            variables: Vec::new(),
            id: 0,
            tag: "chest_1".into(),
            template: "genip_chest_wood_1".into(),
            state: 2,
            useable: 0,
            active: 1,
            health: Some(0),
            orientation: None,
            initial_fields: Record::new(),
            position: [1.5, -2.0, 3.25],
            items: vec![("it_sword".into(), 1, 1), ("it_potion".into(), 3, 0)],
        }];
        let mut creature = saved("hurlock", [4.0, 5.0, 6.0]);
        creature.orientation = Some([0.0, 0.0, 0.6, 0.8]);
        creature.looping_animation = Some(844);
        let creatures = vec![creature];
        let mut areas = Record::new();
        areas.set(
            0,
            Value::Struct(area_record("tomb", &placeables, &creatures)),
        );
        let mut root = Record::new();
        root.set(AREA_LIST, Value::Struct(areas));
        let (got_placeables, got_creatures) = area_objects(&root, "tomb");
        assert_eq!(got_placeables, placeables);
        assert_eq!(got_creatures, creatures);
    }

    /// An area creature's worn and stowed items keep their droppable flags (16224) through its record. Before, the gear
    /// records held no flag, so a loaded creature's gear was droppable again (the body bags took it).
    #[test]
    fn an_area_creatures_gear_keeps_its_droppable_flags_through_its_record() {
        let mut creature = saved("hurlock", [4.0, 5.0, 6.0]);
        creature.weapon_set = Some(0);
        creature.equipped = vec![(4, "gen_im_arm_cht".into(), 0)];
        creature.other_set = vec![(0, "gen_im_wep_rng_sbw_sbw".into(), 1, 1)];
        let mut areas = Record::new();
        areas.set(
            0,
            Value::Struct(area_record("tomb", &[], std::slice::from_ref(&creature))),
        );
        let mut root = Record::new();
        root.set(AREA_LIST, Value::Struct(areas));
        let (_, got) = area_objects(&root, "tomb");
        assert_eq!(got[0].equipped, creature.equipped);
        assert_eq!(got[0].other_set, creature.other_set);
    }

    #[test]
    fn a_save_with_no_record_of_the_area_is_read_as_such() {
        // The port's own saves write an empty area list: nothing to match the area's creatures against
        let mut tree = sample();
        tree.set(L::SAVEGAME_AREALIST, Value::Struct(Record::new()));
        let r = restore_from_tree(&tree).unwrap();
        assert!(!r.area_saved);
        assert!(r.creatures.is_empty());
        // With the area's record (tagged with its resref) the save holds the area
        let mut area = Record::new();
        area.set(AREA_TAG, Value::String("tomb".into()));
        let mut areas = Record::new();
        area.set(OBJECT_ID, Value::Sint32(77));
        areas.set(0, Value::Struct(area));
        tree.set(AREA_LIST, Value::Struct(areas));
        let restore = restore_from_tree(&tree).unwrap();
        assert!(restore.area_saved);
        assert_eq!(restore.area_id, Some(77), "the area's own id is read");
    }

    #[test]
    fn a_saved_creature_the_area_lacks_is_made_again_or_reported() {
        use crate::world::test_world;

        // A creature made at run time (the army's undead) is in the save but not in the area's file. With no
        // blueprint in the test session it cannot be made again: the restore reports it, and keeps no id for it.
        let mut world = test_world();
        let placeables = Vec::new();
        let creatures = vec![saved("arl101cr_undead", [3.0, 4.0, 0.0])];
        let mut warnings = Vec::new();
        world.restore_area_records(&placeables, &creatures, None, &mut warnings);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("could not be made again") && w.contains("arl101cr_undead")),
            "{warnings:?}"
        );
        assert!(!world.saved_ids.contains_key(&creatures[0].id));
    }

    #[test]
    fn an_object_s_script_variables_round_trip_through_the_save_table() {
        use nwscript::{Variable, VariableContainer};

        // The siege's area counters and a module flag, with a value of each type, and an object local (written as a
        // Uint32 since pass 473, read back as an object)
        let mut vars = VariableContainer::default();
        vars.set("AREA_COUNTER_1", Variable::Int(3));
        vars.set("AREA_COUNTER_2", Variable::Int(-1));
        vars.set("ARMY_SPEED", Variable::Float(1.5));
        vars.set("CALLER_NAME", Variable::String("Alistair".into()));
        vars.set("SOMEONE", Variable::Object(ObjectId(7)));
        let written = script_variables_of(&vars);
        assert_eq!(written.len(), 5, "the object variable is written");

        let mut campaign = Record::new();
        campaign.set(SCRIPT_VARS, Value::Struct(script_variables_table(&written)));
        let read = script_variables(&campaign).expect("the table reads back");
        assert_eq!(read, written);
        assert!(read.contains(&("AREA_COUNTER_1".into(), ScriptValue::Int(3))));
        assert!(read.contains(&("SOMEONE".into(), ScriptValue::Object(7))));
    }

    #[test]
    fn the_group_state_is_saved_in_the_engine_layout() {
        use crate::save_snapshot::Clock;
        use crate::world::test_world;

        // The hostile pair (1, 2) is kept; the non-hostile (0, 3) is not.
        let mut world = test_world();
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.script.factions.insert((1, 2), 1);
        world.script.factions.insert((0, 3), 0);
        let root = world.snapshot(Clock { seconds: 0 }).expect("a snapshot");
        let campaign =
            record(&root, L::SAVEGAME_CAMPAIGN, "SAVEGAME_CAMPAIGN").expect("a campaign");
        assert_eq!(hostile_pairs_of(campaign), vec![(1, 2)]);
        // The list is kept under the larger group (2), with the smaller one (1) as its entry
        let entries = list(campaign, GROUP_LIST);
        assert_eq!(entries.len(), 1, "one entry, for group 2");

        // A creature keeps its runtime group (SetGroupId's 2, its blueprint's 1) through the area record
        let undead = CreatureSave {
            group: Some(2),
            team: None,
            ..saved("arl101cr_undead", [1.0, 2.0, 3.0])
        };
        let entry = area_record("arl101ar_redcliffe_night", &[], &[undead]);
        let (_, creatures) = entry_objects(&entry);
        assert_eq!(creatures[0].group, Some(2));

        // A creature record with no group (the real saves before one was written) reads as None
        let plain = saved("arl101cr_undead", [0.0; 3]);
        let (_, creatures) = entry_objects(&area_record("area", &[], &[plain]));
        assert_eq!(creatures[0].group, None);
    }

    #[test]
    fn a_creatures_state_flags_survive_the_area_record() {
        // Stealth, interaction, ghost, statue, modal abilities and the time since death.
        let flags = CreatureFlags {
            perception: PerceptionFlags {
                non_party_follower: true,
                stealth: 3,
                trackable: 0,
            },
            interactive: Some(false),
            ghost: true,
            statue: true,
            modals: vec![19, 808],
            gore: 0.5,
            decapitated: true,
            since_death: Some(97_176),
        };
        let held = CreatureSave {
            flags: flags.clone(),
            ..saved("gen00fl_wynne", [0.0; 3])
        };
        let entry = area_record("arl101ar_redcliffe_night", &[], &[held]);
        assert_eq!(entry_objects(&entry).1[0].flags, flags);
        // A live creature is interactive by default.
        let entry = area_record("arl101ar_redcliffe_night", &[], &[saved("x", [0.0; 3])]);
        assert_eq!(entry_objects(&entry).1[0].flags, CreatureFlags::default());
    }

    #[test]
    fn an_old_port_area_recovers_unwritten_interaction_without_losing_native_flags() {
        let mut disabled = saved("npc", [0.0; 3]);
        disabled.flags.interactive = Some(false);
        let mut areas = Record::new();
        let port_area = area_record("port_area", &[], &[disabled.clone()]);
        areas.set(0, Value::Struct(port_area));
        let mut native_area = area_record("untouched_area", &[], &[disabled.clone()]);
        if let Some(Value::List(_, rows)) = native_area.get_mut(AREA_CREATURES) {
            let Value::Struct(row) = &mut rows[0] else {
                panic!("expected an NPC record");
            };
            row.remove(PORT_APPEARANCE);
        }
        areas.set(1, Value::Struct(native_area));
        let mixed_area = area_record("mixed", &[], &[disabled, saved("enabled", [0.0; 3])]);
        areas.set(2, Value::Struct(mixed_area));
        let mut root = Record::new();
        root.set(AREA_LIST, Value::Struct(areas));

        assert_eq!(
            area_objects(&root, "port_area").1[0].flags.interactive,
            Some(false)
        );
        let mut metadata = Record::new();
        metadata.set(PORT_VERSION, Value::Uint32(7));
        root.set(PORT_STATE, Value::Struct(metadata.clone()));
        let loaded = saved_areas(&root);
        assert_eq!(
            area_objects(&root, "port_area").1[0].flags.interactive,
            None
        );
        assert_eq!(loaded["port_area"].1[0].flags.interactive, None);
        assert_eq!(loaded["untouched_area"].1[0].flags.interactive, Some(false));
        assert_eq!(loaded["mixed"].1[0].flags.interactive, Some(false));
        assert_eq!(loaded["mixed"].1[1].flags.interactive, Some(true));

        metadata.set(PORT_VERSION, Value::Uint32(PORT_AREA_CREATURE_INTERACTION));
        root.set(PORT_STATE, Value::Struct(metadata));
        assert_eq!(
            area_objects(&root, "port_area").1[0].flags.interactive,
            Some(false)
        );
    }

    #[test]
    fn a_creature_keeps_its_team_through_the_area_record() {
        // The Redcliffe night's village wave is team 104: the original finds it by GetTeam, so the record holds it
        let undead = CreatureSave {
            team: Some(104),
            ..saved("arl101cr_undead", [1.0, 2.0, 3.0])
        };
        let entry = area_record("arl101ar_redcliffe_night", &[], &[undead]);
        assert_eq!(entry_objects(&entry).1[0].team, Some(104));
        // No team is -1, as the original writes it
        let alone = CreatureSave {
            team: Some(-1),
            ..saved("arl100cr_murdock", [0.0; 3])
        };
        let entry = area_record("arl101ar_redcliffe_night", &[], &[alone]);
        assert_eq!(entry_objects(&entry).1[0].team, Some(-1));
        // A port record from before the field holds 0 for every creature: it is not taken
        let mut old = Record::new();
        old.set(TEAM_ID, Value::Sint32(0));
        old.set(ARE_INDEX, Value::Uint32(5));
        assert_eq!(saved_team(&old), None);
        old.remove(ARE_INDEX);
        assert_eq!(saved_team(&old), Some(0), "a real save's team 0 is a team");
    }

    #[test]
    fn a_worn_item_record_holds_a_stack_and_no_ability() {
        // The original takes a stack of 0 as used up (it crashed on the Redcliffe night's wave), and 0 as an ability
        let militia = CreatureSave {
            weapon_set: Some(0),
            equipped: vec![(0, "gen_im_wep_mel_mac_mac".into(), 1)],
            other_set: vec![(0, "gen_im_wep_rng_sbw_sbw".into(), 1, 1)],
            ..saved("arl100cr_militia_1", [0.0; 3])
        };
        for item in gear_records(&militia, 0) {
            let Value::Struct(item) = item else {
                panic!("an item record");
            };
            assert_eq!(int(&item, ITEM_STACK), Some(1));
            assert_eq!(int(&item, ITEM_ABILITY), Some(200_000));
            assert_eq!(int(&item, ITEM_VFX_PROPERTY), Some(200_000));
        }
    }

    /// Pass 667: a load and re-save of Slot_5 lost the groups with no hostile pair (0 and 52, empty `SavegameGroupHostiles`
    /// lists in the original). The groups the loaded list names keep an entry, with their pairs laid in.
    #[test]
    fn a_group_with_no_hostile_pair_keeps_its_entry_through_a_resave() {
        let loaded = group_list(&[(4, -1)], &[0, 52]);
        let mut campaign = Record::new();
        campaign.set(GROUP_LIST, loaded);
        assert_eq!(group_ids_of(&campaign), vec![0, 52, u32::MAX]);
        let again = group_list(&[(4, -1)], &group_ids_of(&campaign));
        let mut second = Record::new();
        second.set(GROUP_LIST, again);
        assert_eq!(
            group_ids_of(&second),
            vec![0, 52, u32::MAX],
            "the same groups"
        );
        assert_eq!(
            hostile_pairs_of(&second),
            vec![(4, -1)],
            "and the same pairs"
        );
    }

    #[test]
    fn a_pair_with_group_minus_one_is_listed_under_it_as_the_engine_does() {
        // The engine orders the groups as unsigned ints, so group -1 (0xFFFFFFFF) is the largest: the pair (4, -1)
        // is listed under -1, as the real saves hold it (Slot_1 and Slot_14: entry 4294967295 lists [4]). The group
        // ids and the lists are Uint32 there too.
        let list = group_list(&[(4, -1), (1, 2)], &[]);
        let Value::List(_, entries) = &list else {
            panic!("the group list is a list");
        };
        let entry_of = |group: u32| {
            entries.iter().find_map(|e| match e {
                Value::Struct(r) if matches!(r.get(GROUP_ID), Some(Value::Uint32(g)) if *g == group) => Some(r),
                _ => None,
            })
        };
        let minus_one = entry_of(u32::MAX).expect("an entry for group -1");
        assert!(
            matches!(minus_one.get(GROUP_HOSTILE), Some(Value::List(_, items)) if matches!(items.as_slice(), [Value::Uint32(4)])),
            "group -1's entry lists 4"
        );
        assert!(
            entry_of(4).is_none(),
            "no entry for group 4: the pair is not listed under it"
        );
        let mut campaign = Record::new();
        campaign.set(GROUP_LIST, list);
        assert_eq!(hostile_pairs_of(&campaign), vec![(1, 2), (4, -1)]);
    }

    #[test]
    #[ignore = "reads the real saves; set DAO_SAVES"]
    fn the_real_slot12_group_list_has_the_engine_hostile_pairs() {
        let dir = std::env::var("DAO_SAVES").expect("DAO_SAVES");
        let bytes = std::fs::read(std::path::Path::new(&dir).join("Slot_12/savegame.das")).unwrap();
        let root = crate::das::parse(&bytes).unwrap();
        let campaign = record(&root, L::SAVEGAME_CAMPAIGN, "SAVEGAME_CAMPAIGN").unwrap();
        let pairs = hostile_pairs_of(campaign);
        // The pairs as the engine lists them (low, high): present, and (0, 2) absent
        for pair in [(0, 1), (1, 2), (0, 4), (1, 9), (0, 15), (2, 15), (9, 15)] {
            assert!(pairs.contains(&pair), "{pair:?} missing from {pairs:?}");
        }
        assert!(!pairs.contains(&(0, 2)), "(0, 2) should be absent");
    }

    #[test]
    fn the_area_object_id_maps_the_queue_entry_that_targets_the_area() {
        use crate::events::EventType;
        use crate::save_events::SavedEvent;
        use crate::world::{object_type, test_world, Object};

        // The army's 50009 loop targets the area object (caller and target are the area's and a creature's ids)
        let mut world = test_world();
        let area = world.insert(Object::new(object_type::AREA, "arl101ar_redcliffe_night"));
        world.current_area = Some(area);
        let entry = SavedEvent {
            day: 0,
            time: 397_506,
            priority: 10,
            caller: 33_554_484,
            recipient: 50_331_652,
            event_type: 50009,
            creator: 33_554_484,
            target: 50_331_652,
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
        world.saved_ids.insert(50_331_652, area);
        let mut warnings = Vec::new();
        world.requeue_saved_events(std::slice::from_ref(&entry), Some(0), &mut warnings);
        assert!(warnings.is_empty(), "{warnings:?}");
        // Due 397.5 s after the saved clock (the entry's time is in milliseconds)
        world.tick(400.0);
        assert!(
            world
                .dispatched
                .iter()
                .any(|&(id, ty)| id == area && ty == EventType(50009)),
            "the loop resumes on the area"
        );
    }

    #[test]
    fn a_saved_creature_with_no_area_instance_is_left_over() {
        let objects = [("guard", [0.0, 0.0, 0.0], None)];
        let saved = [saved("guard", [0.0; 3]), saved("daveth", [0.0; 3])];
        let m = plan_creatures(&objects, &saved);
        assert_eq!(m.pairs, [(0, 0)]);
        assert_eq!(m.saved_left, [1]);
    }
}
