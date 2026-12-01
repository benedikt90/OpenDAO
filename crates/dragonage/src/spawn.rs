//! Object creation and destruction: instances made from blueprints at a placement, delayed
//! destruction, body bags, and the per-object state that creation and scripts leave behind.
//!
//! The loaders read the same fields as the area loader (`area.rs`, `world.rs`), so an object
//! made here has the same shape as one loaded with its area. Blueprints are UTC (creature),
//! UTP (placeable) and UTI (item). Dragon Age has no waypoint blueprint, so a waypoint is made
//! bare, with a tag and a position.
//!
//! Engine facts used here: DestroyObject's delay is in milliseconds (creature_core.nss calls
//! `DestroyObject(oBodyBag, 20000)` and `SetBodybagDecayDelay(oBodyBag, 3000)`). The body bag
//! template `gen_ip_bodybag` is the generic placeable with `IsBodyBag` set; that it is the
//! template the engine spawns is inferred from the name (unverified).

use crate::det::{HashMap, HashSet};
use std::time::Duration;

use aurora::filetype;
use aurora::gff3::{Gff3, Struct as Gff3Struct};
use aurora::locstring::LocString;
use nwscript::{ObjectId, Variable};

use crate::events::EventType;
use crate::object;
use crate::placeable::Placeable;
use crate::quickbar::TARGET_HOSTILE;
use crate::rules::items::{decode_properties, Item};
use crate::world::{object_type, Object, World};

/// The generic body bag placeable that SpawnBodyBag makes (unverified, see the module doc).
pub const BODY_BAG_TEMPLATE: &str = "gen_ip_bodybag";

/// Where a new object goes: its area, and its position and orientation (quaternion `[x, y, z, w]`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placement {
    pub area: Option<ObjectId>,
    pub position: [f32; 3],
    pub orientation: [f32; 4],
}

/// What an item object carries beyond its rules record: its cost, stack size and name. Its
/// properties are decoded into the rules record ([`crate::rules::items::Item`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ItemInfo {
    /// The UTI Cost or the saved instance’s ItemBaseCost.
    pub cost: i32,
    /// Original priced properties stored outside the decoded equip-effect list (including OnHitEffectID).
    pub other_price_properties: Vec<(i32, i32)>,
    /// Sum of live attached rune unit values. Saved subitem resrefs restore separately.
    pub rune_value: i32,
    /// A socket edit recalculates ItemCost and rewrites the native list, including empty sockets.
    pub runes_changed: bool,
    /// The UTI `CraftingRecipeID`: the `crafting_recipes` row a recipe item (`bitm_base` 108) teaches; 0 for any other
    /// item. The loader is `0x75760f`.
    pub recipe: i32,
    /// The stack size the item was made with, or set since. At least 1.
    pub stack: i32,
    pub name: LocString,
    /// The UTI `Description`, shown by the inventory's tooltip.
    pub description: LocString,
    /// The UTI `Icon`: the image name (a `.dds` texture), resolved by the GUI's atlases.
    pub icon: String,
}

const CREATURE_SPAWN_DEAD: &str = "CREATURE_SPAWN_DEAD";

/// A model animation requested by SetObjectActive at a change of logical activity.
#[derive(Clone, Copy)]
struct ActivityAnimation {
    animation: i32,
    start: Duration,
    end: Duration,
}

/// The state creation and destruction keep. The world drops an object's entries when it is removed.
#[derive(Default)]
pub struct SpawnState {
    pub(crate) items: HashMap<ObjectId, ItemInfo>,
    /// The body bag each creature was given by SpawnBodyBag.
    pub(crate) body_bags: HashMap<ObjectId, ObjectId>,
    /// Decay delay of a body bag, in milliseconds (SetBodybagDecayDelay).
    pub(crate) bag_decay_ms: HashMap<ObjectId, i32>,
    pub(crate) ghosts: HashSet<ObjectId>,
    /// The game time a creature died at, in milliseconds, signed (the save's time since death 16481 counts back from it: a
    /// load puts the death before the world clock's start).
    pub(crate) died_at: HashMap<ObjectId, i64>,
    /// Appearance types set by SetAppearanceType. Absent means the appearance is unset (0).
    pub(crate) appearance: HashMap<ObjectId, i32>,
    pub(crate) placeable_health: HashMap<ObjectId, i32>,
    pub(crate) placeable_max_health: HashMap<ObjectId, i32>,
    activity_animations: HashMap<ObjectId, ActivityAnimation>,
    /// Destructions waiting for their time, by game time they are due.
    pending_destroy: Vec<(Duration, ObjectId)>,
}

impl SpawnState {
    /// Drop what is kept for an object that has been removed from the world.
    pub(crate) fn forget(&mut self, id: ObjectId) {
        self.items.remove(&id);
        self.body_bags.remove(&id);
        self.bag_decay_ms.remove(&id);
        self.ghosts.remove(&id);
        self.died_at.remove(&id);
        self.appearance.remove(&id);
        self.placeable_health.remove(&id);
        self.placeable_max_health.remove(&id);
        self.activity_animations.remove(&id);
        self.pending_destroy.retain(|&(_, other)| other != id);
    }
}

impl World {
    /// A placeable's health: what `SetPlaceableHealth` or a blow stored, else the blueprint's UTP `Health` (the Alienage
    /// gate's 150). None for an object that is not a placeable, or one with neither (GetHealth then answers -1, as it did
    /// before pass 704). A blueprint `Health` of 0 or less is a placeable no blow can lower.
    pub(crate) fn placeable_health(&self, id: ObjectId) -> Option<i32> {
        self.object(id)
            .filter(|o| o.object_type & object_type::PLACEABLE != 0)?;
        self.creation
            .placeable_health
            .get(&id)
            .copied()
            .or_else(|| crate::script::funcs_query::blueprint_int_opt(self, id, "Health"))
    }

    /// The UTP supplies the initial maximum. The placeable's SPAWN script can
    /// replace it from the appearance table or leave it at zero.
    pub(crate) fn placeable_max_health(&self, id: ObjectId) -> Option<i32> {
        self.object(id)
            .filter(|object| object.object_type & object_type::PLACEABLE != 0)?;
        self.creation
            .placeable_max_health
            .get(&id)
            .copied()
            .or_else(|| crate::script::funcs_query::blueprint_int_opt(self, id, "MaxHealth"))
    }

    /// Read the blueprint `resref` with extension `ext`, if it exists and is of type `magic`.
    pub(crate) fn blueprint(&self, resref: &str, ext: &str, magic: &[u8; 4]) -> Option<Gff3> {
        let ty = filetype::from_extension(ext)?;
        // A script's resource names carry their extension (`arl101cr_undead.utc`, the army table's ResourceName): the
        // resource is found by its name without it
        let data = self
            .resources
            .get(strip_extension(resref, &format!(".{ext}")), ty)
            .ok()?;
        Gff3::parse_expecting(&data, u32::from_be_bytes(*magic)).ok()
    }

    /// Create an object of `kind` (an [`object_type`] bit) from blueprint `resref`, with `tag` if
    /// it is not empty and the blueprint's tag otherwise. Creatures and placeables get the SPAWN
    /// event. Returns the new object's id, or an error naming what could not be made.
    pub(crate) fn spawn(
        &mut self,
        kind: u32,
        resref: &str,
        tag: &str,
        at: Placement,
    ) -> Result<ObjectId, String> {
        match kind {
            object_type::CREATURE => self.spawn_creature(resref, tag, at, true),
            object_type::PLACEABLE => self.spawn_placeable(resref, tag, at),
            object_type::ITEM => Ok(self.new_item(resref, tag, 1, at)),
            object_type::WAYPOINT => {
                let mut o = Object::new(object_type::WAYPOINT, tag);
                o.position = at.position;
                o.orientation = at.orientation;
                o.area = self.area_for(at);
                Ok(self.insert(o))
            }
            _ => Err(format!("object type {kind} cannot be created")),
        }
    }

    /// The area an object goes in: the placement's area if it is one, else the area being played.
    fn area_for(&self, at: Placement) -> Option<ObjectId> {
        at.area
            .filter(|&a| self.contains(a))
            .or_else(|| self.current_area())
    }

    /// A creature made from its blueprint. `spawn_event` sends the SPAWN event (and so the creature's
    /// OnSpawn script) once it exists; a cutscene's own creature does not get it (see
    /// [`World::spawn_cutscene_creature`]).
    fn spawn_creature(
        &mut self,
        resref: &str,
        tag: &str,
        at: Placement,
        spawn_event: bool,
    ) -> Result<ObjectId, String> {
        let gff = self
            .blueprint(resref, "utc", b"UTC ")
            .ok_or_else(|| format!("UTC \"{resref}\" cannot be read"))?;
        let top = gff.top();
        let mut o = Object::new(object_type::CREATURE, &tag_or(&top, tag));
        // The blueprint's name, without the extension a script's resource carries: the play layer looks the
        // creature's blueprint up by this name, and a name it cannot find keeps the party rebuilding (round 43).
        o.resref = strip_extension(resref, ".utc").to_string();
        o.loc_name = object::locstring(&top, "LocName");
        o.script = object::script(&top).map_err(|e| e.to_string())?;
        // The creature's own conversation is its DialogResRef (as an area creature's is, `world.rs`): a
        // BeginConversation with an empty resref runs it, so a party member made here (`play party`) talks.
        o.conversation = top
            .get_string("DialogResRef")
            .ok()
            .flatten()
            .unwrap_or_default();
        o.team = top.get_sint("TeamId").ok().flatten().map(|t| t as i32);
        o.position = at.position;
        o.orientation = at.orientation;
        o.active = true;
        o.spawned = true;
        o.area = self.area_for(at);
        o.enable_events(true);
        o.vars = crate::world::read_vars(&top).map_err(|e| e.to_string())?;
        o.seeded = o
            .vars
            .entries()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.clone()))
            .collect();
        let id = self.insert(o);
        // The worn gear is made now, so that inventory queries see it before anything asks.
        self.ensure_creature(id);
        if spawn_event {
            self.spawn_events(&[id]);
        }
        Ok(id)
    }

    fn spawn_placeable(
        &mut self,
        resref: &str,
        tag: &str,
        at: Placement,
    ) -> Result<ObjectId, String> {
        let gff = self
            .blueprint(resref, "utp", b"UTP ")
            .ok_or_else(|| format!("UTP \"{resref}\" cannot be read"))?;
        let top = gff.top();
        let record = Placeable::from_gff3(&top, None).map_err(|e| e.to_string())?;
        let mut o = Object::new(object_type::PLACEABLE, &tag_or(&top, tag));
        o.resref = resref.to_string();
        o.loc_name = object::locstring(&top, "LocName");
        o.usable = record.usable;
        o.script = record.script;
        o.conversation = record.conversation;
        o.team = top.get_sint("TeamId").ok().flatten().map(|t| t as i32);
        o.position = at.position;
        o.orientation = at.orientation;
        o.active = true;
        o.area = self.area_for(at);
        o.enable_events(true);
        let id = self.insert(o);
        self.fire(id, EventType::SPAWN, ObjectId::INVALID);
        Ok(id)
    }

    /// Put a placeable's blueprint `ItemList` in it, once: the first time it is used. A container
    /// that already has an inventory record is left alone, since it was stocked or loaded from a
    /// template (`LoadItemsFromTemplate`) already. The engine's timing here is not verified (the
    /// C++ placeable reads no `ItemList`); the install's containers hold their loot this way.
    pub(crate) fn stock_on_first_use(&mut self, id: ObjectId) {
        if self.rules.containers.contains_key(&id) {
            return;
        }
        let Some(resref) = self
            .object(id)
            .filter(|o| o.object_type & object_type::PLACEABLE != 0)
            .map(|o| o.resref.clone())
        else {
            return;
        };
        let items = self
            .blueprint(&resref, "utp", b"UTP ")
            .and_then(|gff| Placeable::from_gff3(&gff.top(), None).ok())
            .map(|record| record.item_list)
            .unwrap_or_default();
        self.rules.containers.entry(id).or_default();
        for item in items {
            self.create_item(id, &item.resref, "", item.stack);
        }
    }

    /// Whether `id` is something the party can still loot: a placeable that holds items (its stock if it was opened, else
    /// its blueprint's `ItemList`), or a dead creature that carries items. The `LootShimmer` option's pulse marks these
    /// (GUESSED: the exe's rule, `0x5e98a1`/`0x5e9945`, is not decoded; the port's "lootable" is this).
    pub fn is_lootable(&self, id: ObjectId) -> bool {
        let Some(object) = self.object(id) else {
            return false;
        };
        if object.object_type & object_type::PLACEABLE != 0 {
            if let Some(stock) = self.rules.containers.get(&id) {
                return !stock.carried.is_empty();
            }
            let resref = object.resref.clone();
            if let Some(&known) = self.loot_cache.borrow().get(&resref) {
                return known;
            }
            let has_items = self
                .blueprint(&resref, "utp", b"UTP ")
                .and_then(|gff| Placeable::from_gff3(&gff.top(), None).ok())
                .is_some_and(|record| !record.item_list.is_empty());
            self.loot_cache.borrow_mut().insert(resref, has_items);
            return has_items;
        }
        object.object_type & object_type::CREATURE != 0
            && self.is_dead(id)
            && !self.party_members().contains(&id)
            && (self.game.int_or(id, "Money", 0) > 0 || self.inventory_of(id)
                .is_some_and(|inventory| self.droppable_items_in(inventory).next().is_some()))
    }

    /// Make an item object from blueprint `resref` (UTI) with `stack` items. A blueprint that
    /// cannot be read still gives an item, with the tag and resref and no blueprint fields, as
    /// CreateItemOnObject always did. The item is not in any inventory; the caller puts it there.
    pub(crate) fn new_item(
        &mut self,
        resref: &str,
        tag: &str,
        stack: i32,
        at: Placement,
    ) -> ObjectId {
        // The scripts pass a resource name read from a 2DA column (`GetM2DAResource`, `ResourceToString`), which
        // keeps its extension: the creature spawn's natural weapon is `gen_im_cweapon_rat.uti`.
        let resref = strip_extension(resref, ".uti");
        let gff = self.blueprint(resref, "uti", b"UTI ");
        let top = gff.as_ref().map(|g| g.top());
        // An item with no tag takes its blueprint's, or its resref when there is no blueprint.
        let tag = if !tag.is_empty() {
            tag.to_string()
        } else {
            match top.as_ref().map(|t| tag_or(t, "")) {
                Some(blueprint_tag) if !blueprint_tag.is_empty() => blueprint_tag,
                _ => resref.to_string(),
            }
        };

        let mut o = Object::new(object_type::ITEM, &tag);
        o.resref = resref.to_string();
        o.position = at.position;
        o.orientation = at.orientation;
        o.area = self.area_for(at);
        // The blueprint's VarTable is the item's locals: a gift's `APP_ITEM_MOTIVATION` is read from the item
        // (rules_core `Approval_HandleGift`, GetLocalInt on the gift), so a gift the companion likes gets its bonus.
        if let Some(top) = &top {
            o.vars = crate::world::read_vars(top).unwrap_or_default();
        }
        let (base_item, material, info, properties) = match &top {
            Some(top) => {
                o.loc_name = object::locstring(top, "LocalizedName");
                o.script = object::script(top).ok().flatten();
                let base = top.get_sint("BaseItem").ok().flatten().unwrap_or(0) as i32;
                let info = ItemInfo {
                    other_price_properties: on_hit_entry(top).into_iter().collect(),
                    rune_value: 0,
                    runes_changed: false,
                    cost: top.get_sint("Cost").ok().flatten().unwrap_or(0) as i32,
                    recipe: top
                        .get_sint("CraftingRecipeID")
                        .ok()
                        .flatten()
                        .unwrap_or(0)
                        .max(0) as i32,
                    stack: stack.max(1),
                    name: o.loc_name.clone(),
                    description: object::locstring(top, "Description"),
                    icon: top.get_string("Icon").ok().flatten().unwrap_or_default(),
                };
                let properties = decode_properties(
                    &self.rules.tables.item_properties,
                    &item_property_entries(top),
                );
                let material = top.get_sint("Material").ok().flatten().unwrap_or(0) as i32;
                (base, material, info, properties)
            }
            None => (
                0,
                0,
                ItemInfo {
                    stack: stack.max(1),
                    ..Default::default()
                },
                Vec::new(),
            ),
        };
        let id = self.insert(o);
        // The blueprint's `MaterialProgress` is what GetItemMaterialProgression answers: the item loader (0x7572d0) reads
        // the field into the cell at item+0x50c (the value GetItemMaterialProgression's getter returns, +0x518). A
        // blueprint without the field leaves the cell at its initial 0.
        if let Some(progress) = top
            .as_ref()
            .and_then(|t| t.get_sint("MaterialProgress").ok().flatten())
        {
            self.game
                .set_int(id, "ItemMaterialProgression", progress as i32);
        }
        // The blueprint's `AbilityID` is the item's ability (what GetItemAbilityId reads and a use runs)
        if let Some(ability) = top
            .as_ref()
            .and_then(|t| t.get_sint("AbilityID").ok().flatten())
        {
            if ability > 0 {
                self.game.set_int(id, "ItemAbility", ability as i32);
            }
        }
        // The blueprint's on-hit property and its power, an entry of the item's property list for the hit events (see
        // `World::fire_item_on_hit`) and for GetItemPropertyPower. 200000 is none.
        if let Some(top) = &top {
            let on_hit = top.get_sint("OnHitEffectID").ok().flatten().unwrap_or(0) as i32;
            if on_hit > 0 && on_hit != 200_000 {
                let power = top.get_sint("OnHitPower").ok().flatten().unwrap_or(0) as i32;
                self.game.set_int(id, "ItemOnHitProperty", on_hit);
                self.game.set_int(id, "ItemOnHitPower", power);
            }
        }
        // The blueprint's on-hit property (`OnHitEffectID`, an `itemprps` row) names the visual the item plays on its
        // wearer: the row's `VFX` (4001 "+fire damage" is 1067, the flaming crust). 200000 and an id with no row or no
        // visual give none.
        let visual_rows = top
            .as_ref()
            .and_then(|t| t.get_sint("OnHitEffectID").ok().flatten())
            .and_then(|on_hit| self.rules.tables.item_properties.get(&(on_hit as i32)))
            .map(|def| def.vfx)
            .filter(|&vfx| vfx > 0)
            .into_iter()
            .collect();
        self.rules.items.insert(
            id,
            Item {
                base_item,
                material,
                tag: tag.clone(),
                resref: resref.to_string(),
                properties,
                stowed: None,
                stored_from: None,
                visual_rows,
                runes: Vec::new(),
                rune_slots: Vec::new(),
                rune_properties: Vec::new(),
            },
        );
        self.creation.items.insert(id, info);
        id
    }

    /// Destroy `id` now: an object takes the items it carries with it, and the object leaves the
    /// world with its tag index entry. Does nothing if the object is missing.
    pub(crate) fn destroy(&mut self, id: ObjectId) {
        if !self.contains(id) {
            return;
        }
        self.note_stripped_kit(id);
        let carried: Vec<ObjectId> = self
            .inventory_of(id)
            .map(|inventory| inventory.all().collect())
            .unwrap_or_default();
        for item in carried {
            self.remove(item);
        }
        self.remove_from_holder(id);
        self.remove(id);
    }

    /// The City Elf's house script destroys the hero's worn chest, gloves, boots and both daggers (`bec110ar_players_house`,
    /// AREA_DO_ONCE_B, pass 591). Each worn item of the hero destroyed there is remembered (its blueprint and slot) so the
    /// hand-off at Ostagar can give it back ([`World::restore_stripped_kit`], pass 738, GUESSED: whether the original returns
    /// them is in no script or table of the install).
    fn note_stripped_kit(&mut self, id: ObjectId) {
        let in_house = self
            .current_area
            .and_then(|area| self.object(area))
            .is_some_and(|area| area.resref.eq_ignore_ascii_case("bec110ar_players_house"));
        let Some(hero) = self.hero().filter(|_| in_house) else {
            return;
        };
        if let (Some(slot), Some(item)) = (self.equipped_slot(hero, id), self.rules.items.get(&id))
        {
            self.stripped_kit.push((item.resref.clone(), slot));
        }
    }

    /// The hand-off to Ostagar (the hero arrives in `pre100ar_kings_camp`): the worn items the City Elf's house script
    /// destroyed are made again and worn in the slots they had. Once: the list is emptied. Returns how many came back.
    pub(crate) fn restore_stripped_kit(&mut self) -> usize {
        let Some(hero) = self.hero() else {
            return 0;
        };
        let kit = std::mem::take(&mut self.stripped_kit);
        let mut back = 0;
        for (resref, slot) in kit {
            if self
                .inventory_of(hero)
                .is_some_and(|i| i.equipped.contains_key(&slot))
            {
                continue;
            }
            if self.wear_item_of(hero, &resref, Some(slot)).is_some() {
                back += 1;
            }
        }
        back
    }

    /// Destroy `id` after `ms` milliseconds of game time. Zero or less destroys it now.
    pub(crate) fn destroy_after(&mut self, id: ObjectId, ms: i32) {
        if ms <= 0 {
            self.destroy(id);
            return;
        }
        let due = self.now().saturating_add(Duration::from_millis(ms as u64));
        self.creation.pending_destroy.push((due, id));
    }

    /// Destroy the objects whose delayed destruction is due. Called from [`World::tick`].
    pub(crate) fn tick_spawn(&mut self) {
        let now = self.now();
        self.creation.activity_animations.retain(|_, animation| now < animation.end);
        let pending = std::mem::take(&mut self.creation.pending_destroy);
        let mut later = Vec::new();
        let mut due = Vec::new();
        for (at, id) in pending {
            if at <= now {
                due.push(id);
            } else {
                later.push((at, id));
            }
        }
        self.creation.pending_destroy = later;
        for id in due {
            self.destroy(id);
        }
    }

    /// SpawnBodyBag (0x6a91e0): the generic body bag at the creature's place, remembered for GetCreatureBodyBag. Unless
    /// `force`, the engine makes one only for a creature that has something to loot (0x6a90d0: money, or a droppable
    /// item worn or carried, the byte at item+0x4b0 that 0x6a4440 returns) or that has a bag already, which is used
    /// again. The droppable items and the money go into the bag; the rest stays on the body. None if `creature` is not
    /// a creature, has nothing to loot, or the bag template cannot be read.
    /// ponytail: the move is inferred from the count's filter; the exe's transfer itself (after 0x69b900) is not decoded.
    pub(crate) fn spawn_body_bag(&mut self, creature: ObjectId, force: bool) -> Option<ObjectId> {
        let object = self.object(creature)?;
        if object.object_type & object_type::CREATURE == 0 {
            return None;
        }
        let at = Placement {
            area: object.area,
            position: object.position,
            orientation: object.orientation,
        };
        let loot = self.droppable_items(creature);
        let existing = self.body_bag_of(creature);
        if !force
            && existing.is_none()
            && loot.is_empty()
            && self.game.int_or(creature, "Money", 0) <= 0
        {
            return None;
        }
        let bag = match existing {
            Some(bag) => bag,
            None => self
                .spawn(object_type::PLACEABLE, BODY_BAG_TEMPLATE, "", at)
                .ok()?,
        };
        // The bag is then a container the hero can loot: the droppable gear, and the loot sys_treasure gave on DYING.
        if let Some(inventory) = self.inventory_mut(creature) {
            inventory.carried.retain(|item| !loot.contains(item));
            inventory.equipped.retain(|_, item| !loot.contains(item));
            inventory.other_set.retain(|_, item| !loot.contains(item));
        }
        for item in loot {
            self.give_item(bag, item);
        }
        self.move_money_to_bag(creature, bag);
        self.creation.body_bags.insert(creature, bag);
        Some(bag)
    }

    /// The items `creature` wears or carries whose droppable flag is set (IsItemDroppable, 1 when no flag was given).
    fn droppable_items(&self, creature: ObjectId) -> Vec<ObjectId> {
        self.inventory_of(creature)
            .map(|inventory| self.droppable_items_in(inventory).collect())
            .unwrap_or_default()
    }

    fn droppable_items_in<'a>(&'a self, inventory: &'a crate::inventory::Inventory) -> impl Iterator<Item = ObjectId> + 'a {
        inventory.all().filter(|&item| self.game.int_or(item, "ItemDroppable", 1) != 0)
    }

    /// The body bag SpawnBodyBag made for `creature`, if it still exists.
    pub fn body_bag_of(&self, creature: ObjectId) -> Option<ObjectId> {
        self.creation
            .body_bags
            .get(&creature)
            .copied()
            .filter(|&bag| self.contains(bag))
    }
}

/// The tag a new object gets: `given` if it is not empty, else the blueprint's `Tag`.
fn tag_or(top: &Gff3Struct<'_>, given: &str) -> String {
    if !given.is_empty() {
        return given.to_string();
    }
    top.get_string("Tag").ok().flatten().unwrap_or_default()
}

impl World {
    /// The properties of the blueprint `resref` (a rune's), decoded; none when it cannot be read.
    pub(crate) fn rune_bonuses(
        &self,
        runes: &[String],
    ) -> (Vec<crate::rules::items::ItemProperty>, i32) {
        let mut properties = Vec::new();
        let mut value: i32 = 0;
        for rune in runes {
            let Some(gff) = self.blueprint(strip_extension(rune, ".uti"), "uti", b"UTI ") else {
                continue;
            };
            let top = gff.top();
            let entries = item_property_entries(&top);
            properties.extend(decode_properties(
                &self.rules.tables.item_properties,
                &entries,
            ));
            let number = |key| top.get_sint(key).ok().flatten().unwrap_or(0) as i32;
            let cost = self.rules.tables.item_unit_value(
                number("BaseItem"),
                number("Cost"),
                number("Material"),
                entries.into_iter().chain(on_hit_entry(&top)),
            );
            value = value.saturating_add(cost);
        }
        (properties, value)
    }
}

fn on_hit_entry(top: &Gff3Struct<'_>) -> Option<(i32, i32)> {
    let id = top.get_sint("OnHitEffectID").ok().flatten()? as i32;
    let power = top.get_sint("OnHitPower").ok().flatten().unwrap_or(0) as i32;
    (id > 0 && id != 200_000).then_some((id, power))
}

/// The `(PropertyID, PropertyPower)` pairs of an item blueprint's `PropertiesList`, in list order.
fn item_property_entries(top: &Gff3Struct<'_>) -> Vec<(i32, i32)> {
    if !top.has_field("PropertiesList") {
        return Vec::new();
    }
    let Ok(list) = top.list("PropertiesList") else {
        return Vec::new();
    };
    list.iter()
        .map(|p| {
            (
                p.get_sint("PropertyID").ok().flatten().unwrap_or(0) as i32,
                p.get_sint("PropertyPower").ok().flatten().unwrap_or(0) as i32,
            )
        })
        .collect()
}

/// `name` without a trailing `extension` (compared without case), when it has one.
fn strip_extension<'a>(name: &'a str, extension: &str) -> &'a str {
    match name.len().checked_sub(extension.len()) {
        Some(at) if name.is_char_boundary(at) && name[at..].eq_ignore_ascii_case(extension) => {
            &name[..at]
        }
        _ => name,
    }
}

/// Harness hooks (`play hostile`, `play spawn`, `play activate` of the scripted runs). Each does what
/// the routine of the same name does, so a fight can be set up on any slot without its plot.
impl World {
    /// `SetGroupHostility`: the groups `a` and `b` are hostile (`hostile`) or not.
    pub fn debug_set_group_hostility(&mut self, a: i32, b: i32, hostile: bool) {
        self.set_group_hostility(a, b, hostile as i32);
    }

    /// HARNESS ONLY: the first item of the party pool (the backpack, then the members' carried items) whose blueprint
    /// matches `pattern`, and its stack size. The pattern is a resref, compared without case, or a prefix when it ends in
    /// `*` (`gen_im_qck_health_*`, the poultices). A `play give` item and a looted one are both in the pool.
    pub fn debug_backpack_item(&self, pattern: &str) -> Option<(ObjectId, i32)> {
        let pattern = pattern.to_ascii_lowercase();
        self.party_pool().into_iter().find_map(|id| {
            let item = self.rules.items.get(&id)?;
            let resref = item.resref.to_ascii_lowercase();
            let hit = match pattern.strip_suffix('*') {
                Some(prefix) => resref.starts_with(prefix),
                None => resref == pattern,
            };
            hit.then(|| (id, self.creation.items.get(&id).map_or(1, |i| i.stack)))
        })
    }

    /// HARNESS ONLY: every item of the party pool that `pattern` matches (see [`World::debug_backpack_item`]), with its
    /// resref and the ability it runs (`ItemAbility`, 0 for none). Autofight picks a poultice among them by strength
    /// and by cooldown (see `combat.rs`).
    pub fn debug_backpack_items(&self, pattern: &str) -> Vec<(ObjectId, String, i32)> {
        let pattern = pattern.to_ascii_lowercase();
        self.party_pool()
            .into_iter()
            .filter_map(|id| {
                let item = self.rules.items.get(&id)?;
                let resref = item.resref.to_ascii_lowercase();
                let hit = match pattern.strip_suffix('*') {
                    Some(prefix) => resref.starts_with(prefix),
                    None => resref == pattern,
                };
                hit.then(|| {
                    (
                        id,
                        item.resref.clone(),
                        self.usable_item_ability(id).unwrap_or(0),
                    )
                })
            })
            .collect()
    }

    /// The party backpack's item blueprints and `owner`'s equipped items (`slot:resref`), for the `status` line.
    pub fn debug_inventory(&self, owner: ObjectId) -> String {
        let carried: Vec<&str> = self
            .rules
            .backpack
            .all()
            .filter_map(|id| self.rules.items.get(&id).map(|item| item.resref.as_str()))
            .collect();
        let worn: Vec<String> = self
            .equipment_of(owner)
            .iter()
            .map(|e| format!("{}:{}", e.slot, e.template_resref))
            .collect();
        let own: Vec<&str> = self
            .rules
            .creatures
            .get(&owner)
            .map(|c| {
                c.inventory
                    .carried
                    .iter()
                    .filter_map(|id| self.rules.items.get(id).map(|item| item.resref.as_str()))
                    .collect()
            })
            .unwrap_or_default();
        format!("backpack {carried:?} carried {own:?} equipped {worn:?}")
    }

    /// Use one `item` of `user` (a potion, a poultice): the item's ability (`ItemAbility`, from the blueprint's
    /// `AbilityID`) runs on its target. The shipped impact script decides whether to consume an item.
    pub fn use_item(&mut self, user: ObjectId, item: ObjectId) -> Result<ObjectId, String> {
        let ability = self
            .usable_item_ability(item)
            .ok_or_else(|| "the item has no ability".to_owned())?;
        // A grenade (`TargetType` 127, every kind) is thrown at a foe: the current enemy is the stand-in for the game's
        // targeting, and with none the use is refused (`NeedsTarget`, the item is kept). A potion, a poultice or a
        // tome (`TargetType` 1, the user) is used on `user` (pass 594, install census `every_quick_item_is_used_without_errors`)
        let kinds = self.ability_row(ability, "TargetType") as i32;
        let clicked = (kinds & TARGET_HOSTILE == 0).then_some(user);
        self.queue_targeted_ability(user, ability, clicked, item)
            .map_err(|e| format!("{e:?}"))
    }

    /// A cutscene's show-and-hide track (type 32): the object is hidden, or shown again.
    pub fn set_cutscene_hidden(&mut self, id: ObjectId, hidden: bool) {
        if hidden {
            self.cutscene_hidden.insert(id);
        } else {
            self.cutscene_hidden.remove(&id);
        }
    }

    /// A cutscene's blood and gore track (type 45) sets the creature's gore level, as SetCreatureGoreLevel does.
    pub fn set_cutscene_gore(&mut self, id: ObjectId, amount: f32) {
        self.script.state.set_gore_level(id, amount);
    }

    /// The creatures drawn bloodied, with their gore levels (0 to 1): what `SetCreatureGoreLevel` and a cutscene's gore
    /// track (type 45) set. Empty while the Gameplay gore option is off (`GameOptions.ShowGore`).
    pub fn gored_creatures(&self) -> Vec<(ObjectId, f32)> {
        if self.show_gore {
            self.script.state.gored()
        } else {
            Vec::new()
        }
    }

    /// Whether a cutscene hid object `id` (its models are not drawn).
    pub fn is_cutscene_hidden(&self, id: ObjectId) -> bool {
        self.cutscene_hidden.contains(&id)
    }

    /// Override a creature's main-hand and off-hand draw states until the scene releases it.
    pub fn set_cutscene_weapons(&mut self, id: ObjectId, hands: Option<[bool; 2]>) {
        if let Some(hands) = hands {
            self.cutscene_weapons.insert(id, hands);
        } else {
            self.cutscene_weapons.remove(&id);
        }
    }

    pub fn cutscene_weapons(&self, id: ObjectId) -> Option<[bool; 2]> {
        self.cutscene_weapons.get(&id).copied()
    }

    /// Every creature of the current area, the area file's instances (with their `are_index`) and the run-time ones, in
    /// creation order (pass 435: the saves' creature records are matched to the instances through this).
    pub fn area_creatures(&self) -> Vec<ObjectId> {
        let area = self.current_area();
        self.objects_in_order()
            .into_iter()
            .filter(|&id| {
                self.object(id).is_some_and(|o| {
                    o.object_type & object_type::CREATURE != 0 && o.area.is_some() && o.area == area
                })
            })
            .collect()
    }

    /// The stack size of item `item` as the port keeps it (`GetItemStackSize` for a stacking item). None for an
    /// object that is not an item the port made.
    pub fn item_stack_of(&self, item: ObjectId) -> Option<i32> {
        self.creation.items.get(&item).map(|info| info.stack)
    }

    /// Set the stack size of item `item` the port made (see [`World::item_stack_of`]); nothing for an object it did not make.
    pub(crate) fn set_item_stack(&mut self, item: ObjectId, stack: i32) {
        if let Some(info) = self.creation.items.get_mut(&item) {
            info.stack = stack;
        }
    }

    /// The creatures made at run time (`spawned`) that are in the current area, in creation order. The play
    /// draws them with the area's models (see `Play::extra_followers`).
    pub fn spawned_creatures_in_area(&self) -> Vec<ObjectId> {
        let area = self.current_area();
        self.objects_in_order()
            .into_iter()
            .filter(|&id| {
                self.object(id).is_some_and(|o| {
                    o.spawned
                        && o.object_type & object_type::CREATURE != 0
                        && o.area.is_some()
                        && o.area == area
                })
            })
            .collect()
    }

    /// Authored permanent corpses use 1; 2 is the fake death that a script can clear to start an encounter.
    pub(crate) fn spawn_death_mode(&self, id: ObjectId) -> i32 {
        self.object(id)
            .filter(|o| o.object_type & object_type::CREATURE != 0)
            .and_then(|object| object.vars.get_in(crate::script::funcs_object::slot::INT, CREATURE_SPAWN_DEAD))
            .and_then(|value| match value {
                Variable::Int(mode) => Some(*mode),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// A creature posing as a corpse until the script wakes it. Older saves may only have the
    /// authored variable, while the normal effect can also be applied independently by scripts.
    pub fn creature_dormant(&self, id: ObjectId) -> bool {
        self.spawn_death_mode(id) == 2
            || self.rules.creature_has_effect(id, crate::rules::effects::SIMULATE_DEATH)
    }

    /// Play the independent visual effect and animation requested by SetObjectActive.
    pub(crate) fn start_activity_animation(&mut self, id: ObjectId, animation: i32, vfx: i32) {
        self.creation.activity_animations.remove(&id);
        if !self.contains(id) {
            return;
        }
        if vfx > 0 {
            self.push_visual_request(id, vfx, 0.0);
        }
        if animation <= 0 {
            return;
        }
        let Some(entry) = self.animation_entry_of(id, animation) else {
            return;
        };
        let Ok(duration) = Duration::try_from_secs_f32(entry.duration) else {
            return;
        };
        if duration.is_zero() {
            return;
        }
        let start = self.now();
        self.creation.activity_animations.insert(id, ActivityAnimation {
            animation,
            start,
            end: start.saturating_add(duration),
        });
    }

    /// The activation clip and seconds played. A deactivated actor is drawn while its
    /// disappearance clip runs, but immediately leaves interaction and combat.
    pub fn activity_animation(&self, id: ObjectId) -> Option<(i32, f32)> {
        let transition = self.creation.activity_animations.get(&id)?;
        let now = self.now();
        (now < transition.end).then(|| {
            (transition.animation, now.saturating_sub(transition.start).as_secs_f32())
        })
    }

    /// The group of creature `id` (its blueprint's `GroupId`; the hero is 0), for the harness's log.
    pub fn debug_group_of(&mut self, id: ObjectId) -> i32 {
        crate::script::funcs_group::group_of(self, id)
    }

    /// `SetObjectActive`: an active creature fights and perceives; an inactive one is static.
    pub fn debug_set_object_active(&mut self, id: ObjectId, active: bool) {
        self.start_activity_animation(id, 0, 0);
        if let Some(object) = self.object_mut(id) {
            object.active = active;
            if object.object_type & object_type::CREATURE != 0 {
                object.static_creature = !active;
            }
        }
        // An inactive placeable stops blocking the walk (see `World::box_blocks`)
        self.apply_placeable_box(id);
    }

    /// `CreateObject` for the harness: a creature of blueprint `resref` at (`x`, `y`) on the hero's
    /// level, with `tag` (the blueprint's tag when empty). Its group is the blueprint's faction.
    pub fn debug_spawn_creature(
        &mut self,
        resref: &str,
        tag: &str,
        x: f32,
        y: f32,
    ) -> Result<ObjectId, String> {
        let hero = self.hero().ok_or("no hero")?;
        let (area, z) = self
            .object(hero)
            .map(|o| (o.area, o.position[2]))
            .ok_or("no hero")?;
        let at = Placement {
            area,
            position: [x, y, z],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        self.spawn(object_type::CREATURE, resref, tag, at)
    }

    /// A creature a save holds and the area does not (made at run time before the save). It is made from its
    /// blueprint with no SPAWN event: the save already holds its state, and the event would rescale its stats from
    /// the area (`creature_core`), which a load does not run for the creatures it matches either. The caller sets
    /// the saved activity, group and health.
    pub(crate) fn spawn_saved_creature(
        &mut self,
        resref: &str,
        at: Placement,
    ) -> Result<ObjectId, String> {
        self.spawn_creature(resref, "", at, false)
    }

    /// A creature of blueprint `resref` at `position`, in the hero's area: a cutscene actor the
    /// area does not have. The caller removes it with [`World::destroy_object`] when the cutscene
    /// ends.
    pub fn spawn_cutscene_creature(
        &mut self,
        resref: &str,
        position: [f32; 3],
    ) -> Result<ObjectId, String> {
        let hero = self.hero().ok_or("no hero")?;
        let area = self.object(hero).and_then(|o| o.area);
        let at = Placement {
            area,
            position,
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        // No SPAWN event: nothing in the install shows that the engine sends one to a cutscene's
        // actor, so its script does not run (unverified either way)
        self.spawn_creature(resref, "", at, false)
    }

    /// Remove object `id` from the world now (see [`World::destroy`]).
    pub fn destroy_object(&mut self, id: ObjectId) {
        self.destroy(id);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use aurora::gff3::Gff3Writer;
    use aurora::hash::HashAlgo;
    use aurora::resman::{ArchiveEntry, ArchiveSource, ResMan};

    use super::*;
    use crate::save_session::CreatureSave;
    use crate::world::World;

    /// Blueprints held in memory, as an archive layer of the resource manager.
    struct Memory(Vec<(String, u16, Vec<u8>)>);

    impl ArchiveSource for Memory {
        fn entries(&self) -> Vec<ArchiveEntry> {
            self.0
                .iter()
                .enumerate()
                .map(|(index, (name, ty, _))| ArchiveEntry {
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

    fn gff(file_type: &[u8; 4], build: impl FnOnce(&mut aurora::gff3::StructBuilder)) -> Vec<u8> {
        let mut w = Gff3Writer::new(u32::from_be_bytes(*file_type), u32::from_be_bytes(*b"V3.2"));
        build(w.top());
        w.to_bytes()
    }

    /// A world whose resources are the given blueprints.
    fn world_with(blueprints: Vec<(&str, &str, Vec<u8>)>) -> World {
        let mut rm = ResMan::new(HashAlgo::Fnv64);
        let entries = blueprints
            .into_iter()
            .map(|(name, ext, data)| {
                (
                    name.to_string(),
                    aurora::filetype::from_extension(ext).unwrap(),
                    data,
                )
            })
            .collect();
        rm.add_archive(Arc::new(Memory(entries)), 1);
        World::new(Arc::new(rm))
    }

    fn creature_blueprint(tag: &str, team: i32) -> Vec<u8> {
        gff(b"UTC ", |top| {
            top.add_exostring("Tag", tag);
            top.add_sint32("TeamId", team);
        })
    }

    fn placeable_blueprint(tag: &str) -> Vec<u8> {
        gff(b"UTP ", |top| {
            top.add_exostring("Tag", tag);
            top.add_byte("Useable", 1);
        })
    }

    fn item_blueprint(tag: &str) -> Vec<u8> {
        gff(b"UTI ", |top| {
            top.add_exostring("Tag", tag);
            top.add_sint32("BaseItem", 5);
            top.add_sint32("Cost", 120);
            let props = top.add_list("PropertiesList");
            let p = props.add_struct(0);
            p.add_sint32("PropertyID", 7);
            p.add_sint32("PropertyPower", 3);
        })
    }

    fn at(position: [f32; 3]) -> Placement {
        Placement {
            area: None,
            position,
            orientation: [0.0, 0.0, 0.0, 1.0],
        }
    }

    /// The army's CreateObject passes the ResourceName with its extension: the creature is still made (round 41).
    #[test]
    fn a_creature_is_spawned_from_a_template_name_with_its_extension() {
        let mut world = world_with(vec![("guard", "utc", creature_blueprint("guard_tag", 4))]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let id = world
            .spawn(object_type::CREATURE, "guard.utc", "", at([1.0, 2.0, 3.0]))
            .expect("the blueprint with its extension spawns");
        assert_eq!(world.object(id).unwrap().tag, "guard_tag");
        // The play layer finds the spawned creature's blueprint by its resref: it must be the bare name
        assert_eq!(world.object(id).unwrap().resref, "guard");
    }

    #[test]
    fn a_creature_gets_the_blueprint_tag_team_and_position() {
        let mut world = world_with(vec![("guard", "utc", creature_blueprint("guard_tag", 4))]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let id = world
            .spawn(object_type::CREATURE, "guard", "", at([1.0, 2.0, 3.0]))
            .unwrap();
        let o = world.object(id).unwrap();
        assert_eq!(o.tag, "guard_tag");
        assert_eq!(o.resref, "guard");
        assert_eq!(o.team, Some(4));
        assert_eq!(o.position, [1.0, 2.0, 3.0]);
        assert_eq!(o.area, Some(area));
        assert!(o.active);
        assert_eq!(world.objects_with_tag("guard_tag"), &[id]);
        // A run-time creature is marked spawned, and it is listed for the play to draw in its area
        assert!(o.spawned);
        assert_eq!(world.spawned_creatures_in_area(), vec![id]);
        let other = world.insert(Object::new(object_type::AREA, "elsewhere"));
        world.current_area = Some(other);
        assert!(world.spawned_creatures_in_area().is_empty());
    }

    #[test]
    fn an_explicit_tag_replaces_the_blueprint_tag_in_the_index() {
        let mut world = world_with(vec![("guard", "utc", creature_blueprint("guard_tag", 0))]);
        let id = world
            .spawn(object_type::CREATURE, "guard", "renamed", at([0.0; 3]))
            .unwrap();
        assert_eq!(world.object(id).unwrap().tag, "renamed");
        assert!(world.objects_with_tag("guard_tag").is_empty());
        assert_eq!(world.objects_with_tag("renamed"), &[id]);
    }

    /// An item a creature carries when the area is left travels with that creature: it is not unloaded
    /// with the area, and its rules record (the base item the scripts' GetItemStat reads) stays.
    #[test]
    fn an_item_carried_by_a_creature_that_stays_outlives_its_area() {
        let mut world = world_with(vec![]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.object_mut(hero).expect("hero").area = Some(area);
        assert!(world.ensure_creature(hero));
        let sword = world
            .create_item(hero, "gen_sword", "", 1)
            .expect("the item");
        assert_eq!(world.object(sword).expect("item").area, Some(area));
        // The hero is no longer in the area it leaves
        world.object_mut(hero).expect("hero").area = None;
        world.leave_area();
        assert!(world.object(area).is_none(), "the area is unloaded");
        assert!(world.object(sword).is_some(), "the carried item stays");
        assert!(
            world.rules.items.contains_key(&sword),
            "and keeps its rules record"
        );
        assert!(world.inventory_of(hero).is_some_and(|i| i.contains(sword)));
    }

    /// Pass 738: a worn item of the hero that a script destroys in the City Elf's house is remembered with its blueprint and
    /// slot; a worn item destroyed elsewhere is not; the hand-off empties the list.
    #[test]
    fn a_worn_item_destroyed_in_the_city_elf_house_is_remembered_for_the_hand_off() {
        let mut world = world_with(vec![]);
        let mut area_object = Object::new(object_type::AREA, "area");
        area_object.resref = "bec110ar_players_house".into();
        let area = world.insert(area_object);
        world.current_area = Some(area);
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        world.object_mut(hero).expect("hero").area = Some(area);
        assert!(world.ensure_creature(hero));
        let boots = world
            .create_item(hero, "gen_im_boots", "", 1)
            .expect("boots");
        world
            .inventory_mut(hero)
            .expect("inventory")
            .equip(boots, 5);
        world.destroy(boots);
        assert_eq!(world.stripped_kit, vec![("gen_im_boots".to_string(), 5)]);
        // Outside the house nothing is noted
        world.object_mut(area).expect("area").resref = "pre100ar_kings_camp".into();
        let gloves = world
            .create_item(hero, "gen_im_gloves", "", 1)
            .expect("gloves");
        world
            .inventory_mut(hero)
            .expect("inventory")
            .equip(gloves, 4);
        world.destroy(gloves);
        assert_eq!(world.stripped_kit.len(), 1);
        world.restore_stripped_kit();
        assert!(world.stripped_kit.is_empty());
    }

    /// An item in the party backpack when the area is left is the party's, not the area's: no creature carries it, but
    /// the backpack keeps its id, so it must outlive the area (the rule that keeps a stayer's item, for the backpack).
    /// Before the fix the item was unloaded with the area and the backpack kept the dangling id.
    #[test]
    fn a_backpack_item_outlives_the_area_it_was_given_in() {
        let mut world = world_with(vec![]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.object_mut(hero).expect("hero").area = Some(area);
        assert!(world.ensure_creature(hero));
        let potion = world
            .create_item(hero, "gen_im_qck_health_101", "", 1)
            .expect("the item");
        assert!(world.put_in_backpack(potion));
        assert!(world.in_backpack(potion));
        // The hero is no longer in the area it leaves
        world.object_mut(hero).expect("hero").area = None;
        world.leave_area();
        assert!(world.object(area).is_none(), "the area is unloaded");
        assert!(world.object(potion).is_some(), "the backpack item stays");
        assert!(world.in_backpack(potion), "and is still in the backpack");
        assert!(world.party_pool().contains(&potion));
    }

    /// A follower has no area, so it stays when the area is left, with the walk it had: a walk to a point of the area
    /// left (its formation slot there). That walk must not go on in the next area.
    #[test]
    fn a_follower_that_stays_drops_the_walk_it_had_in_the_area_it_leaves() {
        use crate::actions::{new_command, Body, CommandType, Goal};

        let mut world = world_with(vec![]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.set_hero_for_tests(hero);
        let follower = world.insert(Object::new(object_type::CREATURE, "follower"));
        world.object_mut(follower).expect("follower").area = None;
        world.join_party(follower);
        let walk = new_command(
            CommandType::MoveToLocation,
            Body::Walk {
                goals: vec![Goal::Point([-476.9, -98.9, 0.0])],
                fast: false,
                straight: false,
            },
        );
        assert!(world.add_command(follower, &walk, false, false, None));
        assert!(world.current_command(follower).is_some());

        world.leave_area();

        assert!(world.object(follower).is_some(), "the follower stays");
        assert!(
            world.current_command(follower).is_none(),
            "the walk of the area left is dropped"
        );
    }

    #[test]
    fn a_missing_creature_blueprint_is_an_error_and_changes_nothing() {
        let mut world = world_with(vec![]);
        assert!(world
            .spawn(object_type::CREATURE, "nosuch", "", at([0.0; 3]))
            .is_err());
        assert!(world.objects_in_order().is_empty());
    }

    #[test]
    fn a_placeable_takes_its_usable_flag_and_is_found_by_tag() {
        let mut world = world_with(vec![("chest", "utp", placeable_blueprint("chest_tag"))]);
        let id = world
            .spawn(object_type::PLACEABLE, "chest", "", at([5.0, 0.0, 0.0]))
            .unwrap();
        let o = world.object(id).unwrap();
        assert!(o.usable);
        assert_eq!(o.object_type, object_type::PLACEABLE);
        assert_eq!(world.objects_with_tag("chest_tag"), &[id]);
    }

    /// A chest blueprint: a script, a conversation and two items in its `ItemList`.
    fn container_blueprint() -> Vec<u8> {
        gff(b"UTP ", |top| {
            top.add_exostring("Tag", "chest_tag");
            top.add_exostring("EventScript", "chest_script");
            top.add_exostring("Conversation", "chest_talk");
            top.add_byte("Useable", 1);
            let copper = top.add_list("ItemList").add_struct(0);
            copper.add_exostring("TemplateResRef", "gen_im_copper");
            copper.add_sint32("StackSize", 269);
        })
    }

    #[test]
    fn a_placeable_takes_its_script_and_conversation_and_is_stocked_on_first_use() {
        let mut world = world_with(vec![("chest", "utp", container_blueprint())]);
        let id = world
            .spawn(object_type::PLACEABLE, "chest", "", at([0.0; 3]))
            .unwrap();
        let o = world.object(id).unwrap();
        assert_eq!(o.script.as_deref(), Some("chest_script"));
        assert_eq!(o.conversation, "chest_talk");
        assert!(
            !world.rules.containers.contains_key(&id),
            "not stocked on spawn"
        );

        world.stock_on_first_use(id);
        let stock: Vec<i32> = world.rules.containers[&id]
            .all()
            .map(|item| world.creation.items[&item].stack)
            .collect();
        assert_eq!(stock, vec![269], "one item object for the one stack");

        world.stock_on_first_use(id);
        assert_eq!(world.rules.containers[&id].all().count(), 1, "stocked once");
    }

    /// An area creature whose save record holds no gear wears its blueprint's (Slot_2's Gorim: an empty list in the save,
    /// an armoured blueprint), and the load notes that gear so the next save keeps the empty list while it is unchanged.
    #[test]
    fn an_area_creature_whose_save_holds_no_gear_wears_its_blueprints() {
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            let armour = worn.add_struct(4);
            armour.add_exostring("TemplateResRef", "armour");
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("armour", "uti", item_blueprint("armour_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let worn_before: Vec<(u32, String)> = world
            .equipment_of(npc)
            .into_iter()
            .map(|item| (item.slot, item.template_resref))
            .collect();
        assert!(
            !worn_before.is_empty(),
            "the spawn wears the blueprint's armour"
        );
        let saved = CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 0,
            template: "npc".into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [0.0; 3],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: None,
            effects: Vec::new(),
            item_effects: Vec::new(),
            weapon_set: Some(0),
            equipped: Vec::new(),
            gear_ids: Vec::new(),
            item_state: Vec::new(),
            other_set: Vec::new(),
            appearance: None,
            script: None,
            abilities: Default::default(),
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &[saved], None, &mut warnings);
        let worn_after: Vec<(u32, String)> = world
            .equipment_of(npc)
            .into_iter()
            .map(|item| (item.slot, item.template_resref))
            .collect();
        assert_eq!(worn_after, worn_before, "the armour stays worn");
        assert_eq!(
            world.blueprint_gear.get(&npc),
            Some(&(worn_before, Vec::new()))
        );
    }

    /// An area creature whose save holds active weapon set 1 and no gear takes that set with its blueprint's gear: the
    /// set-0 sword (made worn by the spawn) is in the other set, so it is no longer worn (and gives no bonus). Before the
    /// restore took the saved set, the sword stayed worn in set 0 and the creature kept the bonus its inactive weapon does
    /// not give.
    #[test]
    fn an_area_creature_takes_the_weapon_set_its_save_holds() {
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            let sword = worn.add_struct(0);
            sword.add_exostring("TemplateResRef", "sword");
            sword.add_sint32("SetNumber", 0);
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("sword", "uti", item_blueprint("sword_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let saved = CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 0,
            template: "npc".into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [0.0; 3],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: None,
            effects: Vec::new(),
            item_effects: Vec::new(),
            weapon_set: Some(1),
            equipped: Vec::new(),
            gear_ids: Vec::new(),
            other_set: Vec::new(),
            item_state: Vec::new(),
            appearance: None,
            script: None,
            abilities: Default::default(),
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &[saved], None, &mut warnings);
        let inventory = world.inventory_of(npc).unwrap();
        assert!(
            inventory.equipped.is_empty(),
            "the set-0 sword is not worn in set 1"
        );
        assert_eq!(
            inventory
                .other_set
                .get(&0)
                .map(|&item| world.rules.items[&item].resref.as_str()),
            Some("sword"),
            "the sword is the other set's"
        );
        assert_eq!(world.rules.creatures[&npc].weapon_set, Some(1));
    }

    /// An area creature wears the armour its save holds, not its blueprint's: the blueprint's light drab chest armour (with
    /// its bonus) comes off and the saved medium splint is worn in the chest slot. Before the restore took the saved gear,
    /// the blueprint's armour stayed worn and gave its bonus, as Riordan's does in Slot_15.
    #[test]
    fn an_area_creature_wears_the_armour_its_save_holds() {
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            let chest = worn.add_struct(4);
            chest.add_exostring("TemplateResRef", "lgt_drb");
            chest.add_sint32("SetNumber", 0);
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("lgt_drb", "uti", item_blueprint("lgt_drb_tag")),
            ("med_spl", "uti", item_blueprint("med_spl_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let saved = CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 0,
            template: "npc".into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [0.0; 3],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: None,
            effects: Vec::new(),
            item_effects: Vec::new(),
            weapon_set: Some(0),
            equipped: vec![(4, "med_spl".into(), 1)],
            gear_ids: Vec::new(),
            other_set: Vec::new(),
            item_state: Vec::new(),
            appearance: None,
            script: None,
            abilities: Default::default(),
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &[saved], None, &mut warnings);
        let inventory = world.inventory_of(npc).unwrap();
        assert_eq!(
            inventory
                .equipped
                .get(&4)
                .map(|&item| world.rules.items[&item].resref.as_str()),
            Some("med_spl"),
            "the saved armour is worn in the chest slot"
        );
        assert_eq!(
            inventory.all().count(),
            1,
            "the blueprint's armour is taken off"
        );
    }

    /// An item blueprint with a base item, material, material progression and properties.
    fn scaled_item(base: i32, material: i32, progress: i32, properties: &[(i32, i32)]) -> Vec<u8> {
        gff(b"UTI ", |top| {
            top.add_exostring("Tag", "item");
            top.add_sint32("BaseItem", base);
            top.add_sint32("Material", material);
            top.add_sint32("MaterialProgress", progress);
            let list = top.add_list("PropertiesList");
            for &(id, power) in properties {
                let p = list.add_struct(0);
                p.add_sint32("PropertyID", id);
                p.add_sint32("PropertyPower", power);
            }
        })
    }

    fn property_def(
        id: i32,
        effect: i32,
        int0: i32,
        float0: f32,
    ) -> crate::rules::items::ItemPropertyDef {
        crate::rules::items::ItemPropertyDef {
            id,
            effect,
            int0,
            float0,
            ..Default::default()
        }
    }

    /// The sheets `ScaleEquippedItems` reads: `TS_Material` (M2DA 199) and `areadata` (225), as the install has them
    /// for the rows used here (row 43 "Weapon, All Metal", row 1 "Weapon, Iron"; area 1670's TargetLevel 10).
    fn scaling_world(creature: Vec<u8>, items: Vec<(&str, Vec<u8>)>) -> World {
        use crate::rules::items::BaseItemDef;
        let mut blueprints = vec![("npc", "utc", creature)];
        blueprints.extend(items.into_iter().map(|(name, data)| (name, "uti", data)));
        let mut world = world_with(blueprints);
        let table = crate::rules::tables::testing::table;
        world.script.twodas.preset(
            "m2da_",
            table("ID Worksheet\n199 ts_material\n225 areadata\n"),
        );
        world.script.twodas.preset(
            "ts_material",
            table(
                "ID Material1 Material2 Material3 Material4 Material5 Material6 Material7 Material8\n\
                 43 40 41 43 42 44 45 46 46\n\
                 1 40 40 40 40 40 40 40 40\n",
            ),
        );
        world
            .script
            .twodas
            .preset("areadata", table("ID TargetLevel\n1670 10\n"));
        // Longsword (2) shows its material, the ring (28) does not
        for (id, show) in [(2, true), (28, false)] {
            world.rules.tables.base_items.insert(
                id,
                BaseItemDef {
                    id,
                    show_material: show,
                    equippable_slots: if id == 2 { 3 } else { 1536 },
                    ..Default::default()
                },
            );
        }
        world
    }

    fn worn_creature() -> Vec<u8> {
        gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            worn.add_struct(0).add_exostring("TemplateResRef", "blade");
            worn.add_struct(9).add_exostring("TemplateResRef", "ring");
        })
    }

    /// `ScaleEquippedItems` (exe 0x6a88f0): a worn item whose base item shows a material takes the `TS_Material` cell of
    /// its progression row and the column `level / 3`. Loghain's longsword (Slot_17, level 20, blueprint Iron 40) is
    /// Dragonbone 46 in the save; the ring (material not shown) keeps its material.
    #[test]
    fn scale_equipped_items_gives_a_levelled_blade_the_material_of_its_level() {
        let mut world = scaling_world(
            worn_creature(),
            vec![
                ("blade", scaled_item(2, 40, 43, &[])),
                ("ring", scaled_item(28, 1, 1, &[])),
            ],
        );
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let worn = |world: &World, slot| world.inventory_of(npc).unwrap().equipped[&slot];
        let (blade, ring) = (worn(&world, 0), worn(&world, 9));
        assert_eq!(world.rules.items[&blade].material, 40);
        assert!(world.scale_equipped_items(npc, 20));
        assert_eq!(world.rules.items[&blade].material, 46, "level 20: column 7");
        assert_eq!(
            world.rules.items[&ring].material, 1,
            "a ring shows no material"
        );
        // It scales once: a call with no level argument is ignored, one with a level scales again
        assert!(!world.scale_equipped_items(npc, 0));
        assert!(world.scale_equipped_items(npc, 13));
        assert_eq!(world.rules.items[&blade].material, 44, "level 13: column 5");
    }

    /// With no level the area's `TargetLevel` is used (`areadata` by the area's `AREA_ID`): 10 is column 4 (Veridium 42).
    /// A party member is left alone.
    #[test]
    fn scale_equipped_items_reads_the_area_target_level_and_skips_the_party() {
        let mut world = scaling_world(
            worn_creature(),
            vec![
                ("blade", scaled_item(2, 40, 43, &[])),
                ("ring", scaled_item(28, 1, 1, &[])),
            ],
        );
        let mut area_object = Object::new(object_type::AREA, "area");
        area_object.vars.set_in(
            crate::script::funcs_object::slot::INT,
            "AREA_ID",
            nwscript::Variable::Int(1670),
        );
        let area = world.insert(area_object);
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let blade = world.inventory_of(npc).unwrap().equipped[&0];
        assert!(world.scale_equipped_items(npc, 0));
        assert_eq!(world.rules.items[&blade].material, 42);

        let follower = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let follower_blade = world.inventory_of(follower).unwrap().equipped[&0];
        world.script.party.push(follower);
        assert!(!world.scale_equipped_items(follower, 20));
        assert_eq!(world.rules.items[&follower_blade].material, 40);
    }

    /// The save holds the powers its items had: Slot_7's revenant sword has `1108` (Increase Defense, 3 a power) at power 4
    /// and `1109` (Increase Armor) at 5, and a `1000` the install's blueprint lacks; Slot_17's Loghain wears a ring whose
    /// `1504` (0.5 a power) is power 35 where `patch003.erf` has 5. A restored area creature takes the saved powers, so
    /// its bonuses are the 12.0, 5.0 and 17.5 the original applied (6.0, 3.0 and 2.5 from the blueprint's).
    #[test]
    fn an_area_creature_wears_the_item_powers_its_save_holds() {
        use crate::rules::effects::MODIFY_PROPERTY;
        let mut world = scaling_world(
            gff(b"UTC ", |top| top.add_exostring("Tag", "npc")),
            vec![
                (
                    "blade",
                    scaled_item(2, 45, 43, &[(1005, 4), (1108, 2), (1109, 3), (1450, 50)]),
                ),
                ("ring", scaled_item(28, 1, 1, &[(1504, 5)])),
            ],
        );
        for (id, effect, int0, float0) in [
            (1000, MODIFY_PROPERTY, 1, 1.0),
            (1005, MODIFY_PROPERTY, 6, 1.0),
            (1108, MODIFY_PROPERTY, 10, 3.0),
            (1109, MODIFY_PROPERTY, 11, 1.0),
            (1450, MODIFY_PROPERTY, 46, 1.0),
            (1504, MODIFY_PROPERTY, 53, 0.5),
            (10004, 1013, 3, 1.0),
        ] {
            world
                .rules
                .tables
                .item_properties
                .insert(id, property_def(id, effect, int0, float0));
        }
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let saved = CreatureSave {
            flags: Default::default(),
            variables: Vec::new(),
            id: 0,
            template: "npc".into(),
            tag: String::new(),
            active: 1,
            importance: None,
            rank: None,
            race: None,
            currents: Vec::new(),
            current_health: None,
            stats: Vec::new(),
            modifiers: Vec::new(),
            position: [0.0; 3],
            orientation: None,
            group: None,
            team: None,
            looping_animation: None,
            are_index: None,
            effects: Vec::new(),
            item_effects: Vec::new(),
            weapon_set: Some(0),
            equipped: vec![(0, "blade".into(), 1), (9, "ring".into(), 1)],
            other_set: Vec::new(),
            gear_ids: Vec::new(),
            item_state: vec![
                crate::save_session::SavedItem {
                    base_cost: None,
                    slot: 0,
                    material: Some(45),
                    // The save lists the on-hit property (10004) with the others, in id order
                    properties: vec![
                        (1000, 3),
                        (1005, 4),
                        (1108, 4),
                        (1109, 5),
                        (1450, 50),
                        (10004, 3),
                    ],
                    runes: Vec::new(),
                    stack: 1,
                    vfx: 200_000,
                },
                crate::save_session::SavedItem {
                    base_cost: None,
                    slot: 9,
                    material: Some(1),
                    properties: vec![(1504, 35)],
                    runes: Vec::new(),
                    stack: 1,
                    vfx: 200_000,
                },
            ],
            appearance: None,
            script: None,
            abilities: Default::default(),
        };
        let mut warnings = Vec::new();
        world.restore_area_records(&[], &[saved], None, &mut warnings);
        let bonuses: Vec<(i32, f32)> = world
            .worn_bonus_effects(npc)
            .iter()
            .map(|e| (e.integers[0], e.floats[0]))
            .collect();
        for expected in [
            (10, 12.0),
            (11, 5.0),
            (53, 17.5),
            (1, 3.0),
            (6, 4.0),
            (46, 50.0),
        ] {
            assert!(bonuses.contains(&expected), "{expected:?} in {bonuses:?}");
        }
        assert_eq!(
            bonuses.len(),
            6,
            "the on-hit property is no bonus: {bonuses:?}"
        );
    }

    #[test]
    fn a_creature_wears_the_equipment_its_blueprint_names() {
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let carried = top.add_list("ItemList");
            carried
                .add_struct(0)
                .add_exostring("TemplateResRef", "potion");
            let worn = top.add_list("Equip_ItemList");
            worn.add_struct(4).add_exostring("TemplateResRef", "armour");
            worn.add_struct(0).add_exostring("TemplateResRef", "sword");
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("armour", "uti", item_blueprint("armour_tag")),
            ("sword", "uti", item_blueprint("sword_tag")),
            ("potion", "uti", item_blueprint("potion_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let inventory = world.inventory_of(npc).unwrap();
        assert_eq!(inventory.carried.len(), 1, "the potion is carried");
        let worn: Vec<&str> = inventory
            .equipped
            .values()
            .map(|&item| world.rules.items[&item].resref.as_str())
            .collect();
        assert_eq!(worn, vec!["sword", "armour"], "in slot order");
        assert!(world.rules.creatures[&npc].gear.is_empty());
    }

    /// A weapon whose `Equip_ItemList` entry has `SetNumber` 1 is the other weapon set's, even with the slot free
    /// in the active set (a save holds a second-set bow this way). The sword of set 0 is worn. Before the
    /// `SetNumber` rule the bow was carried.
    #[test]
    fn a_second_weapon_with_set_number_one_is_stowed_in_the_other_set() {
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            let sword = worn.add_struct(0);
            sword.add_exostring("TemplateResRef", "sword");
            sword.add_sint32("SetNumber", 0);
            let bow = worn.add_struct(0);
            bow.add_exostring("TemplateResRef", "bow");
            bow.add_sint32("SetNumber", 1);
            let lone_bow = worn.add_struct(2);
            lone_bow.add_exostring("TemplateResRef", "ammo");
            lone_bow.add_sint32("SetNumber", 1);
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("sword", "uti", item_blueprint("sword_tag")),
            ("bow", "uti", item_blueprint("bow_tag")),
            ("ammo", "uti", item_blueprint("ammo_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let inventory = world.inventory_of(npc).unwrap();
        let name = |item: &ObjectId| world.rules.items[item].resref.as_str();
        assert_eq!(
            inventory.equipped.get(&0).map(name),
            Some("sword"),
            "the set-0 sword is worn"
        );
        assert_eq!(
            inventory.other_set.get(&0).map(name),
            Some("bow"),
            "the set-1 bow is in the other set's main hand"
        );
        assert_eq!(
            inventory.other_set.get(&2).map(name),
            Some("ammo"),
            "the set-1 ammunition is in the other set"
        );
        assert!(
            inventory.carried.is_empty(),
            "nothing of the gear is carried"
        );
    }

    /// An item blueprint of base item `base` (the tests give the base item its row in the tables).
    fn item_with_base(tag: &str, base: i32) -> Vec<u8> {
        gff(b"UTI ", |top| {
            top.add_exostring("Tag", tag);
            top.add_sint32("BaseItem", base);
        })
    }

    /// A two-handed weapon in the main hand leaves the off hand empty at spawn. The soldier's blueprint lists the shield
    /// (slot 1) before the greatsword (slot 0); the save holds the greatsword worn and the shield carried (pass 472).
    #[test]
    fn a_two_handed_weapon_leaves_the_shield_carried_at_spawn() {
        use crate::rules::items::BaseItemDef;
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let worn = top.add_list("Equip_ItemList");
            worn.add_struct(1).add_exostring("TemplateResRef", "shield");
            let greatsword = worn.add_struct(0);
            greatsword.add_exostring("TemplateResRef", "greatsword");
            greatsword.add_sint32("SetNumber", 0);
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("shield", "uti", item_with_base("shield_tag", 2)),
            ("greatsword", "uti", item_with_base("greatsword_tag", 3)),
        ]);
        // A shield fits the off hand only; a greatsword fits the main hand only (two-handed).
        for (id, equippable_slots) in [(2, 2), (3, 1)] {
            world.rules.tables.base_items.insert(
                id,
                BaseItemDef {
                    id,
                    equippable_slots,
                    ..Default::default()
                },
            );
        }
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let inventory = world.inventory_of(npc).unwrap();
        let name = |item: &ObjectId| world.rules.items[item].resref.as_str();
        assert_eq!(inventory.equipped.get(&0).map(name), Some("greatsword"));
        assert!(
            !inventory.equipped.contains_key(&1),
            "no shield is worn beside a two-handed weapon"
        );
        let carried: Vec<&str> = inventory.carried.iter().map(name).collect();
        assert_eq!(carried, vec!["shield"], "the shield is carried");
    }

    /// The stackable `ItemList` entries of a blueprint are one stack, as the loader adds them (the market leader of the
    /// dark spawns holds three health potions as one stack of three in the save; pass 472).
    #[test]
    fn a_blueprints_stackable_items_are_one_stack() {
        use crate::rules::items::BaseItemDef;
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let carried = top.add_list("ItemList");
            for _ in 0..3 {
                carried
                    .add_struct(255)
                    .add_exostring("TemplateResRef", "potion");
            }
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("potion", "uti", item_with_base("potion_tag", 40)),
        ]);
        world.rules.tables.base_items.insert(
            40,
            BaseItemDef {
                id: 40,
                max_stack: 10,
                ..Default::default()
            },
        );
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let carried = world.carried_of(npc);
        let stacks: Vec<i32> = carried
            .iter()
            .map(|&item| world.item_stack_of(item).unwrap_or(0))
            .collect();
        assert_eq!(stacks, vec![3], "one stack of three potions");
    }

    /// A stack fills to the base item's maximum; the rest of the entries make a new stack (2 and 1 here).
    #[test]
    fn a_stack_fills_to_the_maximum_and_the_rest_is_a_new_stack() {
        use crate::rules::items::BaseItemDef;
        let blueprint = gff(b"UTC ", |top| {
            top.add_exostring("Tag", "npc");
            let carried = top.add_list("ItemList");
            for _ in 0..3 {
                carried
                    .add_struct(255)
                    .add_exostring("TemplateResRef", "potion");
            }
        });
        let mut world = world_with(vec![
            ("npc", "utc", blueprint),
            ("potion", "uti", item_with_base("potion_tag", 40)),
        ]);
        world.rules.tables.base_items.insert(
            40,
            BaseItemDef {
                id: 40,
                max_stack: 2,
                ..Default::default()
            },
        );
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        let npc = world
            .spawn(object_type::CREATURE, "npc", "", at([0.0; 3]))
            .unwrap();
        let stacks: Vec<i32> = world
            .carried_of(npc)
            .iter()
            .map(|&item| world.item_stack_of(item).unwrap_or(0))
            .collect();
        assert_eq!(stacks, vec![2, 1], "a full stack of two, then one");
    }

    #[test]
    fn an_item_named_with_its_extension_is_read_from_its_blueprint() {
        let mut world = world_with(vec![("sword", "uti", item_blueprint("sword_tag"))]);
        let id = world.new_item("sword.uti", "", 1, at([0.0; 3]));
        assert_eq!(world.rules.items[&id].base_item, 5);
        assert_eq!(world.rules.items[&id].resref, "sword");
        assert_eq!(super::strip_extension("Sword.UTI", ".uti"), "Sword");
        assert_eq!(super::strip_extension("uti", ".uti"), "uti");
    }

    /// The army table's ResourceName is the file name (`arl101cr_undead.utc`): a creature is made from its blueprint
    /// by the name without the extension, as the blueprint lookup does (round 41: the spawn gave no creature).
    #[test]
    fn a_template_name_with_its_extension_is_the_blueprint_name() {
        assert_eq!(
            super::strip_extension("arl101cr_undead.utc", ".utc"),
            "arl101cr_undead"
        );
        assert_eq!(
            super::strip_extension("arl101cr_undead", ".utc"),
            "arl101cr_undead"
        );
    }

    #[test]
    fn an_item_gets_its_cost_base_item_and_its_stack() {
        let mut world = world_with(vec![("sword", "uti", item_blueprint("sword_tag"))]);
        let id = world.new_item("sword", "", 3, at([0.0; 3]));
        assert_eq!(world.object(id).unwrap().tag, "sword_tag");
        assert_eq!(world.rules.items[&id].base_item, 5);
        let info = &world.creation.items[&id];
        assert_eq!(info.cost, 120);
        assert_eq!(info.stack, 3);
    }

    #[test]
    fn an_item_takes_its_blueprints_var_table_as_its_locals() {
        // A gift's APP_ITEM_MOTIVATION is a local of the item (rules_core reads it with GetLocalInt on the gift);
        // the blueprint's VarTable is where it comes from.
        let blueprint = gff(b"UTI ", |top| {
            top.add_exostring("Tag", "gift");
            let vars = top.add_list("VarTable");
            let entry = vars.add_struct(0);
            entry.add_exostring("Name", "APP_ITEM_MOTIVATION");
            entry.add_uint32("Type", 1);
            entry.add_sint32("Value", 8);
        });
        let mut world = world_with(vec![("gen_im_gift_ale", "uti", blueprint)]);
        let id = world.new_item("gen_im_gift_ale", "", 1, at([0.0; 3]));
        let motivation = world
            .object(id)
            .and_then(|o| o.vars.get("APP_ITEM_MOTIVATION"));
        assert_eq!(motivation.and_then(|v| v.as_int().ok()), Some(8));
    }

    /// GetItemMaterialProgression (0x66a060) answers the item cell at +0x518 that the item loader (0x7572d0) fills from the
    /// blueprint's `MaterialProgress` (the Dragonbone gear has 46, a plain letter 1). The port read a property no loader
    /// set, so it answered 0 for every item.
    #[test]
    fn an_item_answers_its_blueprints_material_progress() {
        use crate::script::host::testing::invoke;
        use nwscript::Variable;
        let progress = |value: Option<i32>| {
            gff(b"UTI ", |top| {
                top.add_exostring("Tag", "armor");
                if let Some(value) = value {
                    top.add_sint32("MaterialProgress", value);
                }
            })
        };
        let mut world = world_with(vec![
            ("dragon_armor", "uti", progress(Some(46))),
            ("plain_armor", "uti", progress(None)),
        ]);
        let dragon = world.new_item("dragon_armor", "", 1, at([0.0; 3]));
        let plain = world.new_item("plain_armor", "", 1, at([0.0; 3]));
        let mut h = crate::script::host::DaHost::dao(&mut world);
        let ask = |h: &mut crate::script::host::DaHost<'_>, item| {
            invoke(
                h,
                "GetItemMaterialProgression",
                vec![Variable::Object(item)],
            )
        };
        assert_eq!(ask(&mut h, dragon), Variable::Int(46));
        assert_eq!(ask(&mut h, plain), Variable::Int(0));
    }

    #[test]
    fn an_item_property_is_decoded_from_its_itemprps_row() {
        use crate::rules::effects::MODIFY_PROPERTY;
        use crate::rules::items::ItemPropertyDef;
        let mut world = world_with(vec![("sword", "uti", item_blueprint("sword_tag"))]);
        // The blueprint's property 7 (power 3) is a bonus of 0.5 a power to property 30.
        world.rules.tables.item_properties.insert(
            7,
            ItemPropertyDef {
                id: 7,
                effect: MODIFY_PROPERTY,
                int0: 30,
                float0: 0.5,
                ..Default::default()
            },
        );
        let id = world.new_item("sword", "", 1, at([0.0; 3]));
        let props = &world.rules.items[&id].properties;
        assert_eq!(props.len(), 1);
        assert_eq!((props[0].property_id, props[0].power), (7, 3));
        assert_eq!(props[0].property_modifier(), Some((30, 1.5)));
    }

    /// Pass 262: an item's on-hit property (`OnHitEffectID`, an `itemprps` row) names the visual it plays on its wearer
    /// (the row's `VFX`): the flaming axe's 4001 is the flaming crust 1067, the plain axe's 4000 has none.
    #[test]
    fn an_items_on_hit_property_names_the_visual_it_plays_when_worn() {
        use crate::rules::items::ItemPropertyDef;
        let on_hit = |id: i32| {
            gff(b"UTI ", |top| {
                top.add_exostring("Tag", "axe");
                top.add_sint32("BaseItem", 5);
                top.add_sint32("OnHitEffectID", id);
                top.add_sint32("OnHitPower", 5);
            })
        };
        let mut world = world_with(vec![
            ("flame_axe", "uti", on_hit(4001)),
            ("plain_axe", "uti", on_hit(4000)),
            ("none_axe", "uti", on_hit(200_000)),
        ]);
        for (id, vfx) in [(4000, 0), (4001, 1067)] {
            world.rules.tables.item_properties.insert(
                id,
                ItemPropertyDef {
                    id,
                    vfx,
                    ..Default::default()
                },
            );
        }
        let flame = world.new_item("flame_axe", "", 1, at([0.0; 3]));
        let plain = world.new_item("plain_axe", "", 1, at([0.0; 3]));
        let none = world.new_item("none_axe", "", 1, at([0.0; 3]));
        assert_eq!(world.item_visual_rows(flame), [1067]);
        assert!(world.item_visual_rows(plain).is_empty(), "4000 has no VFX");
        assert!(world.item_visual_rows(none).is_empty(), "200000 is none");
    }

    #[test]
    fn an_item_with_no_blueprint_keeps_the_tag_and_stack_it_was_given() {
        let mut world = world_with(vec![]);
        let id = world.new_item("nosuch", "tagged", 0, at([0.0; 3]));
        assert_eq!(world.object(id).unwrap().tag, "tagged");
        assert_eq!(
            world.creation.items[&id].stack, 1,
            "a stack is at least one"
        );
        assert_eq!(world.creation.items[&id].cost, 0);
    }

    #[test]
    fn a_waypoint_is_made_bare_at_its_position() {
        let mut world = world_with(vec![]);
        let id = world
            .spawn(object_type::WAYPOINT, "", "wp", at([7.0, 8.0, 9.0]))
            .unwrap();
        assert_eq!(world.object(id).unwrap().position, [7.0, 8.0, 9.0]);
        assert_eq!(world.objects_with_tag("wp"), &[id]);
    }

    #[test]
    fn destroying_a_creature_takes_its_items_and_clears_the_tag_index() {
        let mut world = world_with(vec![
            ("guard", "utc", creature_blueprint("guard_tag", 0)),
            ("sword", "uti", item_blueprint("sword_tag")),
        ]);
        let creature = world
            .spawn(object_type::CREATURE, "guard", "", at([0.0; 3]))
            .unwrap();
        let item = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        assert!(world.contains(item));

        world.destroy(creature);
        assert!(!world.contains(creature));
        assert!(
            !world.contains(item),
            "the carried item goes with its owner"
        );
        assert!(world.objects_with_tag("guard_tag").is_empty());
        assert!(world.objects_with_tag("sword_tag").is_empty());
        assert!(!world.rules.items.contains_key(&item));
        assert!(!world.creation.items.contains_key(&item));
    }

    #[test]
    fn destroying_an_item_takes_it_out_of_its_owners_inventory() {
        let mut world = world_with(vec![
            ("guard", "utc", creature_blueprint("guard_tag", 0)),
            ("sword", "uti", item_blueprint("sword_tag")),
        ]);
        let creature = world
            .spawn(object_type::CREATURE, "guard", "", at([0.0; 3]))
            .unwrap();
        let item = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        world.destroy(item);
        assert!(!world.contains(item));
        assert!(world.rules.creatures[&creature]
            .inventory
            .all()
            .next()
            .is_none());
    }

    #[test]
    fn a_delayed_destruction_waits_for_its_time_and_a_cancelled_one_does_not_fire() {
        let mut world = world_with(vec![("chest", "utp", placeable_blueprint("chest_tag"))]);
        let early = world
            .spawn(object_type::PLACEABLE, "chest", "", at([0.0; 3]))
            .unwrap();
        let late = world
            .spawn(object_type::PLACEABLE, "chest", "", at([0.0; 3]))
            .unwrap();
        world.destroy_after(early, 2000);
        world.destroy_after(late, 5000);
        world.tick(1.0);
        assert!(world.contains(early), "not yet due at one second");
        world.tick(1.0);
        assert!(!world.contains(early), "due at two seconds");
        assert!(world.contains(late));
        assert!(world.objects_with_tag("chest_tag").len() == 1);
        // Removing an object with a pending destruction drops that destruction.
        world.remove(late);
        assert!(world.creation.pending_destroy.is_empty());
    }

    #[test]
    fn a_zero_delay_destroys_at_once() {
        let mut world = world_with(vec![("chest", "utp", placeable_blueprint("chest_tag"))]);
        let id = world
            .spawn(object_type::PLACEABLE, "chest", "", at([0.0; 3]))
            .unwrap();
        world.destroy_after(id, 0);
        assert!(!world.contains(id));
    }

    #[test]
    fn a_body_bag_is_made_at_the_creature_and_found_while_it_exists() {
        let mut world = world_with(vec![
            ("guard", "utc", creature_blueprint("guard_tag", 0)),
            (BODY_BAG_TEMPLATE, "utp", placeable_blueprint("bag")),
        ]);
        let creature = world
            .spawn(object_type::CREATURE, "guard", "", at([3.0, 0.0, 0.0]))
            .unwrap();
        let item = world.new_item("sword", "", 1, at([0.0, 0.0, 0.0]));
        world.give_item(creature, item);
        let bag = world.spawn_body_bag(creature, false).unwrap();
        assert_eq!(world.object(bag).unwrap().position, [3.0, 0.0, 0.0]);
        assert_eq!(world.body_bag_of(creature), Some(bag));
        assert!(
            world
                .inventory_of(bag)
                .is_some_and(|inv| inv.contains(item)),
            "the creature's item goes into its bag"
        );
        assert!(!world.inventory_of(creature).unwrap().contains(item));
        world.destroy(bag);
        assert_eq!(world.body_bag_of(creature), None);
        assert!(
            world.spawn_body_bag(bag, false).is_none(),
            "a placeable has no body bag"
        );
    }

    /// Pass 703: a saved placeable of a template the area file has none of (a treasure drop a script made) is made again at its
    /// place on a load, as a body bag is; one of a template the file has is not made twice.
    #[test]
    fn a_saved_run_time_placeable_is_made_again_on_a_load() {
        use crate::save_session::PlaceableSave;
        let mut world = world_with(vec![
            ("lt_drop", "utp", placeable_blueprint("lt_drop_tag")),
            ("chest", "utp", placeable_blueprint("chest_tag")),
        ]);
        let area = world.insert(Object::new(object_type::AREA, "area"));
        world.current_area = Some(area);
        world
            .spawn(object_type::PLACEABLE, "chest", "", at([50.0, 0.0, 0.0]))
            .unwrap();
        let saved = |template: &str, tag: &str, x: f32| PlaceableSave {
            trap_detected: false,
            id: 7,
            tag: tag.into(),
            template: template.into(),
            state: 0,
            useable: 1,
            active: 1,
            health: Some(0),
            orientation: None,
            initial_fields: Default::default(),
            position: [x, 0.0, 0.0],
            items: Vec::new(),
            variables: Vec::new(),
        };
        let placeables = [
            saved("lt_drop.utp", "drop_tag", 3.0),
            saved("chest.utp", "chest_far", 9.0),
        ];
        let mut warnings = Vec::new();
        world.restore_area_records(&placeables, &[], None, &mut warnings);
        let at_3 = world
            .area_instances()
            .into_iter()
            .find(|&id| world.object(id).is_some_and(|o| o.position[0] == 3.0));
        let made = world.object(at_3.expect("the drop is made")).unwrap();
        assert_eq!(
            (made.resref.as_str(), made.tag.as_str()),
            ("lt_drop", "drop_tag")
        );
        assert_eq!(
            world.area_instances().len(),
            2,
            "the chest of a template the file has stays one: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("chest_far")),
            "{warnings:?}"
        );
    }

    /// The engine's rule (0x6a91e0, 0x6a90d0): a body with nothing to loot gets no bag unless the script forces one, and
    /// only the droppable items go into a bag (the ten dead soldiers on Ostagar's ridge keep their records in Slot_3,
    /// whose blueprint gear is all `Droppable` 0).
    #[test]
    fn only_a_body_with_something_droppable_gets_a_bag_unless_forced() {
        let mut world = world_with(vec![
            ("guard", "utc", creature_blueprint("guard_tag", 0)),
            (BODY_BAG_TEMPLATE, "utp", placeable_blueprint("bag")),
        ]);
        let spawn_with = |world: &mut World, droppable: i32| {
            let creature = world
                .spawn(object_type::CREATURE, "guard", "", at([1.0, 0.0, 0.0]))
                .unwrap();
            let item = world.new_item("sword", "", 1, at([0.0; 3]));
            world.give_item(creature, item);
            world.game.set_int(item, "ItemDroppable", droppable);
            (creature, item)
        };
        let (kept, armour) = spawn_with(&mut world, 0);
        assert_eq!(world.spawn_body_bag(kept, false), None, "nothing to loot");
        assert!(
            world.inventory_of(kept).unwrap().contains(armour),
            "the gear stays on the body"
        );
        let bag = world.spawn_body_bag(kept, true).expect("a forced bag");
        assert!(
            world.inventory_of(kept).unwrap().contains(armour),
            "a forced bag takes no undroppable item"
        );
        assert_eq!(
            world.spawn_body_bag(kept, false),
            Some(bag),
            "the bag it has is used again"
        );

        let (looted, sword) = spawn_with(&mut world, 1);
        let other = world.new_item("boots", "", 1, at([0.0; 3]));
        world.give_item(looted, other);
        world.game.set_int(other, "ItemDroppable", 0);
        let bag = world
            .spawn_body_bag(looted, false)
            .expect("a droppable item makes a bag");
        assert!(world.inventory_of(bag).unwrap().contains(sword));
        assert!(!world.inventory_of(bag).unwrap().contains(other));
        assert!(world.inventory_of(looted).unwrap().contains(other));
    }
}

#[cfg(test)]
mod real_data {
    use std::path::PathBuf;
    use std::sync::Arc;

    use aurora::dao::index_dao_with_names;

    use super::*;
    use crate::area::load_area;
    use crate::campaigns::Campaigns;
    use crate::rules::tables::HEALTH;
    use crate::world::World;

    /// Real data: a creature made from its blueprint has the maximum the exe gives: the blueprint's base, plus 5 for
    /// each point of Constitution (health) or Willpower (mana or stamina) above 10, plus the modifier. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_blueprint_creatures_maximum_is_its_base_plus_the_attribute_bonus() {
        use crate::rules::tables::{CONSTITUTION, MANA_STAMINA, WILLPOWER};
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node(&campaign.entry_area)
            .expect("entry area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("entry area");

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let area_id = world.enter_area(&area).expect("enter area");
        let at = Placement {
            area: Some(area_id),
            position: [10.0, 20.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        // Enemies (the Ostagar and Lothering blueprints) and companions and casters, all made from their blueprints.
        for resref in [
            "genlock_axe",
            "hurlock_lsword",
            "bdn110cr_mandar_dace",
            "cli400cr_soldier_cheer1",
            "gen00fl_alistair",
            "gen00fl_morrigan",
        ] {
            let id = world
                .spawn(object_type::CREATURE, resref, "", at)
                .expect("creature blueprint");
            for (prop, attribute) in [(HEALTH, CONSTITUTION), (MANA_STAMINA, WILLPOWER)] {
                let base = world.rules.base(id, prop);
                let bonus = (world.rules.value(id, attribute) - 10.0).max(0.0) * 5.0;
                let modifier = world.rules.modifier(id, prop);
                let expected = base + bonus + modifier;
                let max = world.creature_property(id, prop, 1);
                println!(
                    "{resref} prop {prop}: base {base} bonus {bonus} modifier {modifier} -> maximum {max}"
                );
                assert!(
                    (max - expected).abs() < 1e-3,
                    "{resref} prop {prop}: maximum {max}, the formula gives {expected}"
                );
            }
        }
    }

    /// Real data: enter the Single Player entry area, then create a creature, a placeable and an
    /// item from their install blueprints at a location in it. Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn blueprints_from_the_install_make_objects_in_a_loaded_area() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node(&campaign.entry_area)
            .expect("entry area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("entry area");

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let area_id = world.enter_area(&area).expect("enter area");

        let at = Placement {
            area: Some(area_id),
            position: [10.0, 20.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };

        let guard = world
            .spawn(object_type::CREATURE, "gen00fl_alistair", "", at)
            .expect("creature blueprint");
        let o = world.object(guard).unwrap();
        assert_eq!(o.position, [10.0, 20.0, 0.0]);
        assert_eq!(o.area, Some(area_id));
        let tag = o.tag.clone();
        assert!(world.objects_with_tag(&tag).contains(&guard));
        assert!(world.creature_property(guard, HEALTH, 0) > 0.0);
        let worn = world
            .blueprint("gen00fl_alistair", "utc", b"UTC ")
            .expect("creature blueprint")
            .top()
            .list("Equip_ItemList")
            .map_or(0, |list| list.len());
        assert!(worn > 0, "the blueprint names worn gear");
        assert_eq!(
            world.inventory_of(guard).unwrap().equipped.len(),
            worn,
            "every worn item of the blueprint is made and worn"
        );

        let chest = world
            .spawn(object_type::PLACEABLE, "arl000ip_unusable_crate", "", at)
            .expect("placeable blueprint");
        let p = world.object(chest).unwrap();
        assert_eq!(p.object_type, object_type::PLACEABLE);
        assert_eq!(p.resref, "arl000ip_unusable_crate");
        assert_eq!(p.area, Some(area_id));

        // The iron chest of Redcliffe: its script and stock come from the UTP.
        let iron = world
            .spawn(object_type::PLACEABLE, "arl130ip_chest_iron", "", at)
            .expect("chest blueprint");
        assert_eq!(
            world.object(iron).unwrap().script.as_deref(),
            Some("arl130ip_chest")
        );
        world.stock_on_first_use(iron);
        assert_eq!(
            world.rules.containers[&iron].all().count(),
            4,
            "four ItemList stacks"
        );

        let ring = world.new_item("arl100it_signet_ring", "", 1, at);
        let info = world.creation.items[&ring].clone();
        assert_eq!(world.object(ring).unwrap().resref, "arl100it_signet_ring");
        assert!(
            !world.object(ring).unwrap().tag.is_empty(),
            "the blueprint's tag"
        );
        assert_eq!(info.stack, 1);
        eprintln!(
            "creature tag {tag:?} health {}, placeable {:?}, item cost {} with {} properties",
            world.creature_property(guard, HEALTH, 0),
            world.object(chest).unwrap().tag,
            info.cost,
            world.rules.items[&ring].properties.len()
        );

        assert!(world.objects_in_order().contains(&guard));
        world.destroy(guard);
        assert!(!world.contains(guard));
    }

    /// Real data: the Redcliffe doors are placeables whose scripts and conversations live in their
    /// UTP. Once the area is loaded, each door object carries them, as the USE event needs.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn redcliffe_doors_carry_their_scripts_and_conversations() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("arl100ar_redcliffe_village")
            .expect("Redcliffe area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("Redcliffe");

        let door = |resref: &str| {
            area.placeables
                .iter()
                .find(|p| p.template_resref == resref)
                .unwrap_or_else(|| panic!("no {resref} in Redcliffe"))
        };
        let dwyn = door("arl100ip_door_dwyn");
        assert_eq!(dwyn.script.as_deref(), Some("arl100ip_dwyn_door"));
        assert_eq!(dwyn.conversation, "arl100ip_dwyn_door");
        assert!(dwyn.usable);
        let kaitlyn = door("arl100ip_door_kaitlyn");
        assert_eq!(kaitlyn.script.as_deref(), Some("placeable_core"));
        assert!(kaitlyn.conversation.is_empty());

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        let area_id = world.enter_area(&area).expect("enter Redcliffe");
        let dwyn_object = world
            .area_instances()
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "arl100ip_door_dwyn")
            })
            .expect("the door is an object of the area");
        let o = world.object(dwyn_object).unwrap();
        assert_eq!(o.script.as_deref(), Some("arl100ip_dwyn_door"));
        assert_eq!(o.conversation, "arl100ip_dwyn_door");
        assert!(o.usable);
        assert_eq!(o.area, Some(area_id));

        // Using the door runs its USE script, which starts its conversation (BeginConversation).
        world.fire(dwyn_object, EventType::USE, pc);
        for _ in 0..10 {
            world.tick(0.1);
        }
        let talks = world.take_conversations();
        eprintln!("USE on the door queued {talks:?}");
        // The script begins the conversation of the door itself (an empty resref, listener the
        // door), which the play layer resolves to the door's `Conversation`.
        assert!(
            talks
                .iter()
                .any(|t| t.listener == dwyn_object && t.resref.is_empty()),
            "the door's USE script begins its own conversation"
        );
    }

    /// Real data: a creature's own conversation is its DialogResRef, which an empty-resref
    /// BeginConversation runs (the Prelude's cook talks after the rats through a trigger that
    /// begins the conversation with an empty resref). The cook's blueprint has `bhn100cr_cook`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_castle_cook_has_its_dialog_resref_as_conversation_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let found = Campaigns::discover(&game);
        let campaign = found
            .campaign("Single Player")
            .expect("single player campaign");
        let node = campaign
            .area_node("bhn100ar_castle_cousland")
            .expect("the Cousland castle area node");
        let area = load_area(&rm, &node.area, &node.environment).expect("the castle");

        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).expect("module");
        let pc = world.create_fake_pc();
        world.enter_module(pc);
        world.enter_area(&area).expect("enter the castle");
        let cook = world
            .area_instances()
            .into_iter()
            .find(|&id| {
                world
                    .object(id)
                    .is_some_and(|o| o.resref == "bhn100cr_cook")
            })
            .expect("the cook is an object of the castle");
        assert_eq!(world.object(cook).unwrap().conversation, "bhn100cr_cook");
    }

    /// Real data: a creature made by `spawn` (a party member `play party` adds, Gorim) has its UTC's
    /// `DialogResRef` as its conversation, so the empty-resref BeginConversation of his door talk runs.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_spawned_creature_has_its_dialog_resref_as_conversation_on_real_data() {
        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _names) = index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        let at = Placement {
            area: None,
            position: [0.0, 0.0, 0.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let gorim = world
            .spawn(object_type::CREATURE, "bdn120cr_gorim", "", at)
            .expect("Gorim's blueprint");
        assert_eq!(world.object(gorim).unwrap().conversation, "bdn120_gorim");
    }

    #[test]
    fn a_cutscene_hides_an_object_until_it_shows_it_again() {
        let resources =
            std::sync::Arc::new(aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64));
        let mut world = World::new(resources);
        let id = ObjectId(5);
        assert!(!world.is_cutscene_hidden(id));
        world.set_cutscene_hidden(id, true);
        assert!(world.is_cutscene_hidden(id));
        world.set_cutscene_hidden(id, false);
        assert!(!world.is_cutscene_hidden(id));
    }

    #[test]
    fn a_cutscene_controls_the_two_hands_until_it_releases_them() {
        let resources =
            std::sync::Arc::new(aurora::resman::ResMan::new(aurora::hash::HashAlgo::Fnv64));
        let mut world = World::new(resources);
        let id = ObjectId(5);
        assert_eq!(world.cutscene_weapons(id), None);
        world.set_cutscene_weapons(id, Some([true, false]));
        assert_eq!(world.cutscene_weapons(id), Some([true, false]));
        world.set_cutscene_weapons(id, Some([false, false]));
        assert_eq!(world.cutscene_weapons(id), Some([false, false]));
        world.set_cutscene_weapons(id, None);
        assert_eq!(world.cutscene_weapons(id), None);
    }
}
