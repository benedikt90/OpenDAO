//! Inventories: the items an owner carries and the ones it has equipped. A creature's inventory is
//! in its rules record. A placeable's or store's is in `Rules::containers`, made on first use.
//!
//! Equipping checks the item's base item against `bitm_base` (`EquippableSlots`, one bit per slot;
//! see [`crate::rules::items::slot`]). A base item with no row in the table, as in a world with no
//! install, fits any slot. The equipped items are also given as data: [`World::equipment_of`]
//! returns the `Equip_ItemList` entries that `creature_model` reads, so the models follow the
//! inventory without the renderer knowing about it.

use std::collections::BTreeMap;

use nwscript::ObjectId;

use crate::creature::EquippedItem;
use crate::events::{Event, EventType};
use crate::rules::items::slot;
use crate::world::World;

/// How many weapon sets a creature has (0x7977b0 counts the list at creature+0xbe0; two sets, numbered 0 and 1).
pub const WEAPON_SETS: i32 = 2;

/// The item-acquired event (module event 1020). `player_core` sends it, not the engine (see
/// [`World::fire_inventory_added`]). `sp_module.ncs` hands it to `sp_module_item_acq.ncs`, then `module_core.ncs`
/// (verified by disassembly). Event object 0 is the item. Event 1032 takes the same handler in `sp_module.ncs`.
pub const ITEM_ACQUIRED: i32 = 1020;
/// The item-lost event (1034), which `sp_module.ncs` hands to `sp_module_item_lost.ncs`.
pub const ITEM_LOST: i32 = 1034;

/// What one owner carries, and what is equipped in each slot.
///
/// Slots are the slot numbers of [`crate::rules::items::slot`], which are the struct ids of a
/// creature's `Equip_ItemList`. An equipped item is in `equipped` and not in `carried`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inventory {
    pub carried: Vec<ObjectId>,
    /// The worn items: the armour and the accessories, and the weapons of the active weapon set.
    pub equipped: BTreeMap<u32, ObjectId>,
    /// The weapons of the other weapon set, by slot (only the slots of [`slot::WEAPON_SET`]). A switch of the weapon
    /// set swaps them with the worn ones of those slots. The set number is the other one of the creature's active set.
    pub other_set: BTreeMap<u32, ObjectId>,
}

impl Inventory {
    /// Every item the owner has, carried, worn or in the other weapon set.
    pub fn all(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.carried
            .iter()
            .copied()
            .chain(self.equipped.values().copied())
            .chain(self.other_set.values().copied())
    }

    pub fn contains(&self, item: ObjectId) -> bool {
        self.all().any(|id| id == item)
    }

    /// Take `item` out of the inventory, from wherever it is. Returns true if it was there.
    pub fn take(&mut self, item: ObjectId) -> bool {
        let before = self.carried.len();
        self.carried.retain(|&id| id != item);
        let mut removed = self.carried.len() != before;
        let slots: Vec<u32> = self
            .equipped
            .iter()
            .filter(|(_, &id)| id == item)
            .map(|(&slot, _)| slot)
            .collect();
        for slot in slots {
            self.equipped.remove(&slot);
            removed = true;
        }
        let other: Vec<u32> = self
            .other_set
            .iter()
            .filter(|(_, &id)| id == item)
            .map(|(&slot, _)| slot)
            .collect();
        for slot in other {
            self.other_set.remove(&slot);
            removed = true;
        }
        removed
    }

    /// Equip `item` in `slot`, which must be carried by this owner. An item already in the slot
    /// goes back to the carried list. Returns false if the item is not carried.
    pub fn equip(&mut self, item: ObjectId, slot: u32) -> bool {
        let Some(pos) = self.carried.iter().position(|&id| id == item) else {
            return false;
        };
        self.carried.remove(pos);
        if let Some(previous) = self.equipped.insert(slot, item) {
            self.carried.push(previous);
        }
        true
    }

    /// Move the item in `slot` back to the carried list. Returns it, or None if the slot is empty.
    pub fn unequip(&mut self, slot: u32) -> Option<ObjectId> {
        let item = self.equipped.remove(&slot)?;
        self.carried.push(item);
        Some(item)
    }
}

/// The slot of the rune at position `i` of the item's rune list (see `Item::rune_slots`).
fn rune_slot(record: &crate::rules::items::Item, i: usize) -> usize {
    record.rune_slots.get(i).copied().unwrap_or(i)
}

impl World {
    /// The inventory of `owner`: a creature's, or a container's if one has been made.
    pub(crate) fn inventory_of(&self, owner: ObjectId) -> Option<&Inventory> {
        match self.rules.creatures.get(&owner) {
            Some(creature) => Some(&creature.inventory),
            None => self.rules.containers.get(&owner),
        }
    }

    /// The inventory of `owner` for changing it. A creature's record must already be loaded.
    pub(crate) fn inventory_mut(&mut self, owner: ObjectId) -> Option<&mut Inventory> {
        if self.rules.creatures.contains_key(&owner) {
            return self
                .rules
                .creatures
                .get_mut(&owner)
                .map(|creature| &mut creature.inventory);
        }
        self.rules.containers.get_mut(&owner)
    }

    /// The object that carries `item` (a creature, placeable or store), if any.
    pub fn owner_of(&self, item: ObjectId) -> Option<ObjectId> {
        let creature = self
            .rules
            .creatures
            .iter()
            .find(|(_, c)| c.inventory.contains(item))
            .map(|(&owner, _)| owner);
        creature.or_else(|| {
            self.rules
                .containers
                .iter()
                .find(|(_, inv)| inv.contains(item))
                .map(|(&owner, _)| owner)
        })
    }

    /// Put `item` in the carried list of `owner`. A creature gets its record loaded first. Any
    /// other object that exists gets a container. False if `owner` is missing.
    pub(crate) fn give_item(&mut self, owner: ObjectId, item: ObjectId) -> bool {
        if self.ensure_creature(owner) {
            if let Some(creature) = self.rules.creatures.get_mut(&owner) {
                creature.inventory.carried.push(item);
            }
            true
        } else if self.contains(owner) {
            self.rules
                .containers
                .entry(owner)
                .or_default()
                .carried
                .push(item);
            true
        } else {
            false
        }
    }

    /// The slot `item` is equipped in on `owner`, if it is.
    pub(crate) fn equipped_slot(&self, owner: ObjectId, item: ObjectId) -> Option<u32> {
        self.inventory_of(owner)?
            .equipped
            .iter()
            .find(|(_, &id)| id == item)
            .map(|(&slot, _)| slot)
    }

    /// Whether `item` may go in `slot`: its base item's `EquippableSlots` has the bit. An item
    /// whose base item has no row in the table fits any slot.
    pub(crate) fn fits_slot(&self, item: ObjectId, slot: u32) -> bool {
        let base = self
            .rules
            .items
            .get(&item)
            .and_then(|record| self.rules.tables.base_item(record.base_item));
        match base {
            Some(def) => def.fits(slot),
            None => true,
        }
    }

    /// The lowest slot `item` can be equipped in, from its base item's `EquippableSlots`. None when the base item
    /// is not in the table or allows no slot.
    pub(crate) fn first_fitting_slot(&self, item: ObjectId) -> Option<u32> {
        let def = self
            .rules
            .items
            .get(&item)
            .and_then(|record| self.rules.tables.base_item(record.base_item))?;
        (0..32).find(|&slot| def.fits(slot))
    }

    /// Whether the restriction scripts of `item`'s properties let `creature` use it: the exe's loop in `0x6ae8b0` (and
    /// the one-property form `0x6acf60`). For each property whose `itemprps` row has `IPType` 3 it clears the creature's
    /// can-use-item flag (creature `+0xc70`, the cell `SetCanUseItem` writes), sends ITEM_ON_TEST_USABLE (70, event
    /// object 0 the item, 1 the creature) to the row's `ConditionScript` (`ip_restrict_*`: class, race, companion), and
    /// refuses the creature as soon as the flag is still clear after a script.
    pub(crate) fn item_restrictions_allow(&mut self, creature: ObjectId, item: ObjectId) -> bool {
        let scripts: Vec<String> = self
            .item_restriction_rows(item)
            .into_iter()
            .filter_map(|(_, script)| (!script.is_empty()).then_some(script))
            .collect();
        scripts
            .iter()
            .all(|script| self.restriction_script_allows(creature, item, script))
    }

    /// The restriction rows of `item`: (the `itemprps` row, its `ConditionScript`) for each property of `IPType` 3, in
    /// the item's order (the exe's loop of `0x715440` and `0x6ae8b0`; an "all attributes" property is six entries of one
    /// blueprint property and is not of this type).
    pub(crate) fn item_restriction_rows(&self, item: ObjectId) -> Vec<(i32, String)> {
        let mut rows = Vec::new();
        let mut last = None;
        for property in self
            .rules
            .items
            .get(&item)
            .map_or(&[][..], |i| &i.properties)
        {
            if last == Some(property.property_id) {
                continue;
            }
            last = Some(property.property_id);
            if let Some(def) = self.rules.tables.item_property(property.property_id) {
                if def.ip_type == 3 {
                    rows.push((property.property_id, def.condition_script.clone()));
                }
            }
        }
        rows
    }

    /// One restriction script (`0x6acf60`): clear the can-use-item flag, send ITEM_ON_TEST_USABLE and read the flag back.
    pub(crate) fn restriction_script_allows(
        &mut self,
        creature: ObjectId,
        item: ObjectId,
        script: &str,
    ) -> bool {
        self.ai.set_can_use_item(creature, false);
        let mut event = Event::new(EventType::ITEM_ON_TEST_USABLE, creature, item);
        event.set_object(0, item);
        event.set_object(1, creature);
        let value = event.into_value();
        self.as_fresh_event(|world| world.run_script(script, &value));
        self.ai.can_use_item(creature)
    }

    /// Equip `item`, which `owner` carries, in `slot`. The item in that slot goes back to the
    /// carried list. False if the owner is not a creature, does not carry the item, or the item
    /// does not fit the slot.
    pub(crate) fn equip_carried_item(
        &mut self,
        owner: ObjectId,
        item: ObjectId,
        slot: u32,
    ) -> bool {
        if !self.ensure_creature(owner) || !self.fits_slot(item, slot) {
            return false;
        }
        // The item in the slot goes back to the carried list: its visuals end
        let displaced = self
            .rules
            .creatures
            .get(&owner)
            .and_then(|creature| creature.inventory.equipped.get(&slot).copied())
            .filter(|&old| old != item);
        let equipped = self
            .rules
            .creatures
            .get_mut(&owner)
            .is_some_and(|creature| creature.inventory.equip(item, slot));
        if equipped {
            if let Some(old) = displaced {
                self.worn_visuals_changed(owner, old, false);
                if slot == slot::RANGED_AMMO && self.is_default_ammunition(old) {
                    self.destroy_object(old);
                }
            }
            self.worn_visuals_changed(owner, item, true);
        }
        equipped
    }

    /// The equip handler's ammunition rule (exe `0x797d10`, pass 686). Once a weapon is worn, its base item's `Ammo`
    /// column names the base item of its ammunition; when slot 2 holds no item of that base the handler makes one
    /// (`0x6a0750` over `0x756a40`, an item built from the base item alone, with no blueprint) and equips it there
    /// (`0x6bc7f0`). So a creature with a bow, a crossbow or a staff always has something to shoot. The stack size of the
    /// made item is not read (the base item's `StackSize` here, GUESSED); the exe's spending per shot (`0x6a6740`) is
    /// [`World::spend_ammunition`] (pass 719).
    /// The original save omits generated projectiles. The Denerim equipment observer sees
    /// gen_im_arrow in the inactive bow set and gen_im_staff_projectile on the active staff.
    pub(crate) fn make_ammunition(&mut self, owner: ObjectId, weapon: ObjectId) {
        let ammo = self
            .rules
            .items
            .get(&weapon)
            .and_then(|record| self.rules.tables.base_item(record.base_item))
            .map_or(0, |def| def.ammo);
        if ammo <= 0 {
            return;
        }
        let Some(inventory) = self.inventory_of(owner) else {
            return;
        };
        let other = inventory.other_set.get(&slot::MAIN_HAND) == Some(&weapon);
        let equipment = if other {
            &inventory.other_set
        } else {
            &inventory.equipped
        };
        let previous = equipment.get(&slot::RANGED_AMMO).copied();
        if previous
            .and_then(|id| self.rules.items.get(&id))
            .is_some_and(|record| record.base_item == ammo)
        {
            return;
        }
        // The stack is the ammunition base item's `StackSize` (99 arrows or bolts, 1 staff projectile): the natural reading
        // of an item built from its base item alone (`0x756a40`); the exe's own count is not read (GUESSED).
        let (stack, resource) = self
            .rules
            .tables
            .base_item(ammo)
            .map(|def| (def.max_stack.max(1), def.default_resource.clone()))
            .unwrap_or_default();
        let Some(made) = self.create_item(owner, &resource, &resource, stack.max(1)) else {
            return;
        };
        if let Some(record) = self.rules.items.get_mut(&made) {
            record.base_item = ammo;
        }
        // 0x6a07d2 sets the new item's DefaultAmmo property (+0x5d0) to one.
        self.game.set_int(made, "DefaultAmmo", 1);
        // The ammunition's own base item has no `Ammo`, so this does not recurse
        let set = self.active_weapon_set_of(owner);
        let destination = if other { 1 - set } else { set };
        if !self.equip_carried_item_in_set(owner, made, slot::RANGED_AMMO, destination) {
            self.destroy_object(made);
            return;
        }
    }

    pub(crate) fn restore_default_ammunition(&mut self, owner: ObjectId) {
        let Some(inventory) = self.inventory_of(owner) else {
            return;
        };
        let weapons = [
            inventory.equipped.get(&slot::MAIN_HAND).copied(),
            inventory.other_set.get(&slot::MAIN_HAND).copied(),
        ];
        for weapon in weapons.into_iter().flatten() {
            self.make_ammunition(owner, weapon);
        }
    }

    /// Free ammunition created by the engine (+0x5d0). The inventory writer skips it
    /// (0x761db0), even when it is worn or stowed in the other weapon set.
    pub fn is_default_ammunition(&self, item: ObjectId) -> bool {
        self.game.int(item, "DefaultAmmo") != 0
    }

    /// The ammunition `owner` shoots with: the item in slot 2 when its base item is the main-hand weapon's `Ammo`, and its
    /// stack. None for a creature with no ranged weapon or no such item (a bow with none shoots nothing in the exe,
    /// `0x6b6f60` returns before a projectile).
    pub fn ammunition_of(&self, owner: ObjectId) -> Option<(ObjectId, i32)> {
        let ammo = self.rules.weapon_base(owner, 1)?.ammo;
        let item = *self.inventory_of(owner)?.equipped.get(&slot::RANGED_AMMO)?;
        (ammo > 0 && self.rules.items.get(&item)?.base_item == ammo)
            .then(|| (item, self.item_stack_of(item).unwrap_or(1)))
    }

    /// What the exe does after a shot (`0x6a6740`, vtable entry `0xb10578`; read in pass 722, Ghidra): with a slot-2 item
    /// whose base item has a `Projectile`, take ONE off its stack (`0x762100(.., item, 1)`; a result flag of 1 deletes the
    /// removed item through its destructor, vtable slot 0 with argument 1), and with slot 2 then empty make a fresh stack
    /// from the main hand's `Ammo` (`0x6a0750`, the equip handler's call): arrows count down by one a shot and a new stack
    /// of them appears when the last is gone, so an archer never runs dry. A base item of stack size 1 (the staff
    /// projectile) would be destroyed and made again each shot; the port leaves it, the same state without the new object ids.
    pub(crate) fn spend_ammunition(&mut self, owner: ObjectId) {
        let Some((item, stack)) = self.ammunition_of(owner) else {
            return;
        };
        let max_stack = self
            .rules
            .items
            .get(&item)
            .and_then(|record| self.rules.tables.base_item(record.base_item))
            .map_or(1, |def| def.max_stack);
        if max_stack <= 1 {
            return;
        }
        if stack > 1 {
            self.set_item_stack(item, stack - 1);
            return;
        }
        let Some(weapon) = self.rules.weapon_item(owner, 1) else {
            return;
        };
        self.unequip_item_of(owner, item);
        self.destroy_object(item);
        self.make_ammunition(owner, weapon);
    }

    /// `EquipItem`'s weapon-set argument (`nWeaponSet`, default -1): equip `item`, which `owner` carries, in `slot` of
    /// weapon set `set`. -1, the set in use, and any slot that is not a weapon slot are the plain equip
    /// ([`World::equip_carried_item`]). A weapon slot of the other set takes the item into the other set's slot (it is
    /// not worn, so no visual starts), and the item that was there goes back to the carried list. The shipped scripts
    /// build a creature's two sets this way: `arl100pt_siege` puts a dagger in set 0 and a short bow in set 1 of every
    /// militiaman, then `SwitchWeaponSet(.., 1)` (the arguments of the exe's equip command, 0x6bc7f0, carry the set).
    pub(crate) fn equip_carried_item_in_set(
        &mut self,
        owner: ObjectId,
        item: ObjectId,
        slot: u32,
        set: i32,
    ) -> bool {
        let in_use = self.active_weapon_set_of(owner);
        if !(0..WEAPON_SETS).contains(&set) || set == in_use || !slot::WEAPON_SET.contains(&slot) {
            return self.equip_carried_item(owner, item, slot);
        }
        if !self.ensure_creature(owner) || !self.fits_slot(item, slot) {
            return false;
        }
        let Some(inventory) = self.inventory_mut(owner) else {
            return false;
        };
        let Some(pos) = inventory.carried.iter().position(|&id| id == item) else {
            return false;
        };
        inventory.carried.remove(pos);
        if let Some(previous) = inventory.other_set.insert(slot, item) {
            inventory.carried.push(previous);
            if slot == slot::RANGED_AMMO && self.is_default_ammunition(previous) {
                self.destroy_object(previous);
            }
        }
        true
    }

    /// The visuals an item applies while worn start (`start`) or end on `owner`: one change per row of the item.
    fn worn_visuals_changed(&mut self, owner: ObjectId, item: ObjectId, start: bool) {
        let rows = self
            .rules
            .items
            .get(&item)
            .map(|record| record.visual_rows.clone())
            .unwrap_or_default();
        for row in rows {
            self.push_worn_visual_change(owner, row, start);
        }
    }

    /// Set the visual rows an item applies while worn (see `Item::visual_rows`).
    pub(crate) fn set_item_visual_rows(&mut self, item: ObjectId, rows: Vec<i32>) {
        self.rules.items.entry(item).or_default().visual_rows = rows;
    }

    /// The inventory slot of the item `owner` wears that applies the visual row `vfx` while worn (see
    /// `Item::visual_rows`), if one does: the slot of the flaming axe for row 1067. The window binds that item's
    /// visual to the item's own model (a weapon crust burns on the weapon).
    pub fn worn_visual_slot(&self, owner: ObjectId, vfx: i32) -> Option<u32> {
        let creature = self.rules.creatures.get(&owner)?;
        creature
            .inventory
            .equipped
            .iter()
            .find_map(|(&slot, item)| {
                let record = self.rules.items.get(item)?;
                record.visual_rows.contains(&vfx).then_some(slot)
            })
    }

    /// The visual rows an item applies while worn (see `Item::visual_rows`); empty for none.
    pub fn item_visual_rows(&self, item: ObjectId) -> Vec<i32> {
        self.rules
            .items
            .get(&item)
            .map(|record| record.visual_rows.clone())
            .unwrap_or_default()
    }

    /// The runes set in an item, as blueprint resrefs (see `Item::runes`); empty for none.
    pub fn item_runes(&self, item: ObjectId) -> Vec<String> {
        self.rules
            .items
            .get(&item)
            .map(|record| record.runes.clone())
            .unwrap_or_default()
    }

    /// Set the rune `rune` (a blueprint resref) in the item's first free slot. Its properties join the item's bonuses
    /// (`Item::bonuses`), so a worn item's bonuses change at once. False when the item has no record, its slots are
    /// full, or the rune's blueprint is not found.
    pub fn insert_rune(&mut self, item: ObjectId, rune: &str) -> bool {
        let Some(slot) =
            (0..self.rune_slot_count(item)).find(|&s| self.rune_in_slot(item, s).is_none())
        else {
            return false;
        };
        self.insert_rune_at(item, rune, slot)
    }

    /// Set the rune `rune` in slot `slot` of the item, as the screen's attach names it (the exe's handler takes the slot
    /// of its message and needs it empty). False when the item has no record, the slot is outside its slots or taken,
    /// or the rune's blueprint is not found.
    pub fn insert_rune_at(&mut self, item: ObjectId, rune: &str, slot: usize) -> bool {
        if !self.rules.items.contains_key(&item)
            || slot >= self.rune_slot_count(item)
            || self.rune_in_slot(item, slot).is_some()
            || self.blueprint(rune, "uti", b"UTI ").is_none()
        {
            return false;
        }
        let record = &self.rules.items[&item];
        let mut slots: Vec<usize> = (0..record.runes.len())
            .map(|i| rune_slot(record, i))
            .collect();
        let mut runes = record.runes.clone();
        runes.push(rune.to_string());
        slots.push(slot);
        self.set_runes(item, runes, slots);
        true
    }

    /// The position in `Item::runes` of the rune that sits in slot `slot` of the item, None when the slot is empty.
    pub fn rune_in_slot(&self, item: ObjectId, slot: usize) -> Option<usize> {
        let record = self.rules.items.get(&item)?;
        (0..record.runes.len()).find(|&i| rune_slot(record, i) == slot)
    }

    /// Take the rune at position `index` of the item's rune list out of it, and return its resref. Its properties leave
    /// the item's bonuses. None when the item has no record or no rune there.
    pub fn remove_rune(&mut self, item: ObjectId, index: usize) -> Option<String> {
        let record = self.rules.items.get(&item)?;
        if index >= record.runes.len() {
            return None;
        }
        let mut slots: Vec<usize> = (0..record.runes.len())
            .map(|i| rune_slot(record, i))
            .collect();
        let mut runes = record.runes.clone();
        let removed = runes.remove(index);
        slots.remove(index);
        self.set_runes(item, runes, slots);
        Some(removed)
    }

    /// How many rune slots an item has, as the item-upgrade screen lists them (`<item>.RuneSlots`, counted with
    /// GetNumMembers): none unless the item's `ITEM_RUNE_ENABLED` variable (the blueprint's VarTable; the exe's variable
    /// 0xd) is set, then the base item's and the material grade's `RuneCount` added, 0 to 5 (exe `0x753d90`, see
    /// [`crate::rules::tables::Tables::rune_slot_capacity`]). Never below the runes the item holds, so a saved item
    /// keeps its runes. ponytail: the material is the blueprint's; the exe reads the item's current one
    /// (`ScaleEquippedItems` may have changed it, `0x756540` calls this function).
    pub fn rune_slot_count(&self, item: ObjectId) -> usize {
        let Some(record) = self.rules.items.get(&item) else {
            return 0;
        };
        let enabled = self
            .object(item)
            .and_then(|o| o.vars.get("ITEM_RUNE_ENABLED"))
            .is_some_and(|v| matches!(v, nwscript::Variable::Int(n) if *n != 0));
        let capacity = if enabled {
            self.rules
                .tables()
                .rune_slot_capacity(record.base_item, record.material)
        } else {
            0
        };
        capacity.max(record.runes.len())
    }

    /// Whether the rune item `rune` goes in `item`: the rune's base item `RuneSlots` mask meets the item's
    /// `EquippableSlots` (the item-upgrade movie's RuneList test, `<rune>.RuneSlotMask` BitAnd the selected item's
    /// `.EquippableSlots`), and a weapon rune (mask has the main hand, 1) goes only in an item that can be held in the
    /// main hand. The second part is the movie's own split of its tooltips (`EquippableSlots & EQUIP_SLOT_MASK_MELEE_MAIN`
    /// picks the weapon or the armour rune text); the mask test alone lets an armour rune (18, off hand and chest) into
    /// a one-handed weapon (3) and a weapon rune (3) into a shield (2). False for anything that is not a rune.
    pub fn rune_fits(&self, rune: ObjectId, item: ObjectId) -> bool {
        let tables = self.rules.tables();
        let mask = |object: ObjectId, rune_mask: bool| {
            self.rules
                .items
                .get(&object)
                .and_then(|record| tables.base_item(record.base_item))
                .map_or(0, |def| {
                    if rune_mask {
                        def.rune_slot_mask
                    } else {
                        def.equippable_slots
                    }
                })
        };
        let (rune_mask, slots) = (mask(rune, true), mask(item, false));
        rune_mask & slots != 0 && (rune_mask & 1 != 0) == (slots & 1 != 0)
    }

    /// The item-upgrade screen's attach: the rune item `rune` of the party's backpack is set in slot `slot` of `item`
    /// and used up (the rune is a blueprint in the slot, no longer an object). False when it is not in the backpack,
    /// does not fit, or the slot is outside the item's slots or holds a rune.
    pub fn attach_rune_item(&mut self, item: ObjectId, rune: ObjectId, slot: usize) -> bool {
        if !self.in_backpack(rune) || !self.rune_fits(rune, item) {
            return false;
        }
        let Some(resref) = self.object(rune).map(|o| o.resref.clone()) else {
            return false;
        };
        if !self.insert_rune_at(item, &resref, slot) {
            return false;
        }
        self.destroy_object(rune);
        true
    }

    /// The item-upgrade screen's detach: the rune in slot `slot` of `item` comes out as a new item in the party's
    /// backpack. False when the slot holds none, or the rune cannot be made.
    pub fn detach_rune_item(&mut self, item: ObjectId, slot: usize) -> bool {
        let Some(index) = self.rune_in_slot(item, slot) else {
            return false;
        };
        let Some(resref) = self.remove_rune(item, index) else {
            return false;
        };
        if self.give_hero_item(&resref).is_some() {
            return true;
        }
        // The rune cannot be made (no hero): put it back in its slot rather than lose it
        self.insert_rune_at(item, &resref, slot);
        false
    }

    /// The original writes one resref per socket, with an empty string for a
    /// vacant socket before a later rune. Keep these gaps out of the bonus list.
    pub(crate) fn restore_runes(&mut self, item: ObjectId, sockets: &[String]) {
        let (slots, runes): (Vec<_>, Vec<_>) = sockets
            .iter()
            .enumerate()
            .filter(|(_, rune)| !rune.is_empty())
            .map(|(slot, rune)| (slot, rune.clone()))
            .unzip();
        let (properties, _) = self.rune_bonuses(&runes);
        if let Some(record) = self.rules.items.get_mut(&item) {
            record.runes = runes;
            record.rune_slots = slots;
            record.rune_properties = properties;
        }
    }

    /// Set an item's runes with the slot of each, and their blueprints' properties as its rune properties.
    fn set_runes(&mut self, item: ObjectId, runes: Vec<String>, slots: Vec<usize>) {
        let (properties, value) = self.rune_bonuses(&runes);
        if let Some(info) = self.creation.items.get_mut(&item) {
            info.rune_value = value;
            info.runes_changed = true;
        }
        if let Some(record) = self.rules.items.get_mut(&item) {
            record.runes = runes;
            record.rune_slots = slots;
            record.rune_properties = properties;
        }
    }

    /// Move `item` from its slot on `owner` back to the carried list. False if it is not equipped.
    pub(crate) fn unequip_item_of(&mut self, owner: ObjectId, item: ObjectId) -> bool {
        if !self.ensure_creature(owner) {
            return false;
        }
        let Some(slot) = self.equipped_slot(owner, item) else {
            return false;
        };
        let unequipped = self
            .rules
            .creatures
            .get_mut(&owner)
            .and_then(|creature| creature.inventory.unequip(slot))
            .is_some();
        if unequipped {
            self.keep_worn_item_template(item);
            self.worn_visuals_changed(owner, item, false);
        }
        unequipped
    }

    /// The equipped items of `owner` as its `Equip_ItemList`: each slot with its item's blueprint
    /// resref, in slot order. This is the data `creature_model` reads (`Creature::equipped`), so
    /// an appearance follows the inventory when it is built from this list. Empty for an owner
    /// with no creature record.
    pub fn equipment_of(&self, owner: ObjectId) -> Vec<EquippedItem> {
        self.visible_gear(owner)
            .map(|(slot, template, material)| EquippedItem {
                slot,
                template_resref: template.to_owned(),
                stealable: false,
                droppable: false,
                material,
                set_number: -1,
            })
            .collect()
    }

    /// Compare only fields that affect the model. A stack change (including a
    /// freshly generated stack with a new item ID) needs no scene rebuild.
    pub fn equipment_matches(&self, owner: ObjectId, shown: &[EquippedItem]) -> bool {
        self.visible_gear(owner).eq(shown.iter().map(|i| {
            (i.slot, i.template_resref.as_str(), i.material)
        }))
    }

    fn visible_gear(&self, owner: ObjectId) -> impl Iterator<Item = (u32, &str, Option<u32>)> {
        self.rules.creatures.get(&owner)
            .into_iter()
            .flat_map(|creature| &creature.inventory.equipped)
            .map(|(&slot, item)| {
                let record = self.rules.items.get(item);
                let template = record.map_or("", |r| r.resref.as_str());
                let material = record.and_then(|r| u32::try_from(r.material).ok());
                (slot, template, material)
            })
    }

    /// The worn items of `owner` by slot, with their object ids (the save writes each one's id, label 23).
    pub fn equipped_of(&self, owner: ObjectId) -> Vec<(u32, ObjectId)> {
        self.rules
            .creatures
            .get(&owner)
            .map(|creature| {
                creature
                    .inventory
                    .equipped
                    .iter()
                    .map(|(&slot, &item)| (slot, item))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Report the starting equipment once the created hero's player script is active.
    pub fn fire_starting_equipment(&mut self, owner: ObjectId) {
        for (slot, item) in self.equipped_of(owner) {
            self.fire_equipment_at_owner(EventType::EQUIP, owner, item, slot as i32);
        }
    }

    /// The owner receives equipment events with the item and slot. `player_core` uses them to
    /// update the bonuses for the complete set of equipped items.
    pub(crate) fn fire_equipment_at_owner(
        &mut self,
        kind: EventType,
        owner: ObjectId,
        item: ObjectId,
        slot: i32,
    ) {
        let mut event = Event::new(kind, owner, owner);
        event.set_object(0, item);
        event.set_int(0, slot);
        self.dispatch(event);
    }

    /// The weapons of `owner`'s other weapon set, by slot (see [`Inventory::other_set`]); empty for an owner with none.
    pub fn other_set_of(&self, owner: ObjectId) -> Vec<(u32, ObjectId)> {
        self.inventory_of(owner)
            .map(|inventory| {
                inventory
                    .other_set
                    .iter()
                    .map(|(&slot, &item)| (slot, item))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The items `owner` carries, not worn (the save's backpack list of a creature, 16210). Empty for an owner with none.
    pub fn carried_of(&self, owner: ObjectId) -> Vec<ObjectId> {
        self.rules
            .creatures
            .get(&owner)
            .map(|creature| creature.inventory.carried.clone())
            .unwrap_or_default()
    }

    /// The weapon set `owner` uses (its `weapon_set`, 0 when it has none, and for an owner that is not a creature).
    pub fn active_weapon_set_of(&self, owner: ObjectId) -> i32 {
        self.rules
            .creatures
            .get(&owner)
            .and_then(|creature| creature.weapon_set)
            .unwrap_or(0)
    }

    /// SwitchWeaponSet: make `set` (0 or 1; -1 the next one) the set `owner` uses. In each weapon slot the worn item goes to
    /// the other set and the other set's item is worn, so the worn weapons are the new set's; the armour and the accessories
    /// stay. The visuals of the weapons that come off end and those that go on start (see `worn_visuals_changed`). False
    /// if `owner` is not a creature or `set` is neither set. A switch to the set in use changes nothing.
    pub fn switch_weapon_set(&mut self, owner: ObjectId, set: i32) -> bool {
        if !self.ensure_creature(owner) {
            return false;
        }
        let current = self.active_weapon_set_of(owner);
        let target = if set == -1 {
            (current + 1) % WEAPON_SETS
        } else {
            set
        };
        if !(0..WEAPON_SETS).contains(&target) {
            return false;
        }
        if target == current {
            return true;
        }
        let Some(creature) = self.rules.creatures.get_mut(&owner) else {
            return false;
        };
        let mut leaving = Vec::new();
        let mut arriving = Vec::new();
        for slot in slot::WEAPON_SET {
            let worn = creature.inventory.equipped.remove(&slot);
            let other = creature.inventory.other_set.remove(&slot);
            if let Some(item) = worn {
                creature.inventory.other_set.insert(slot, item);
                leaving.push(item);
            }
            if let Some(item) = other {
                creature.inventory.equipped.insert(slot, item);
                arriving.push(item);
            }
        }
        creature.weapon_set = Some(target);
        for item in leaving {
            self.worn_visuals_changed(owner, item, false);
        }
        for item in arriving {
            self.worn_visuals_changed(owner, item, true);
        }
        true
    }

    /// Whether `owner`'s weapons are drawn (GetWeaponsUnsheathedStatus, handler 0x668a20 -> 0x7c34c0: the main-hand
    /// flag of the creature's weapon-set record, and the off-hand flag too for a dual or two-handed style). Sheathed
    /// until a draw command. The exe's trigger is the combat state: the setter 0x6ae0a0 draws on a change into combat
    /// and sheathes on a change out of it ([`World::set_combat_state`]); a creature whose combat state a save set
    /// directly counts as drawn through `combat_state` here. The player's view of the weapons (`play/combat.rs`) and
    /// the conditional passive rows (`rules::stats`) read this same state.
    pub fn weapons_unsheathed(&self, owner: ObjectId) -> bool {
        self.rules
            .creatures
            .get(&owner)
            .is_some_and(|c| c.weapons_drawn || c.combat_state != 0)
    }

    /// Draw (`true`) or sheathe (`false`) the weapons of `owner` (CommandUnsheatheWeapons, CommandSheatheWeapons). A
    /// sheathe does not hold in combat (see [`World::weapons_unsheathed`]).
    pub fn set_weapons_unsheathed(&mut self, owner: ObjectId, drawn: bool) {
        let creature = self.rules.creatures.entry(owner).or_default();
        creature.weapons_drawn = drawn;
        if drawn {
            // The draw routine 0x6a7f30 clears the placed-drawn byte
            creature.kept_drawn = false;
        }
    }

    /// Put `item`, which `owner` carries, in the other weapon set's `slot`. A save's other-set weapons come back this way.
    /// The recorded slot remains authoritative for a saved item whose blueprint cannot be read.
    pub(crate) fn stow_in_other_set(&mut self, owner: ObjectId, item: ObjectId, slot: u32) -> bool {
        if !slot::WEAPON_SET.contains(&slot)
            || (!self.fits_slot(item, slot)
                && self
                    .object(item)
                    .is_some_and(|item| self.blueprint(&item.resref, "uti", b"UTI ").is_some()))
        {
            return false;
        }
        if !self.ensure_creature(owner) {
            return false;
        }
        let Some(inventory) = self.inventory_mut(owner) else {
            return false;
        };
        if inventory.other_set.contains_key(&slot) || !inventory.carried.contains(&item) {
            return false;
        }
        inventory.carried.retain(|&id| id != item);
        inventory.other_set.insert(slot, item);
        true
    }
}

/// The party's items, as the party backpack screens show them. The party backpack is the items no creature
/// holds. The party members' carried items (not equipped) are pooled with it, since the game lists them in the
/// same place. The pool is the backpack, then each party member's carried items in party order.
impl World {
    /// The items of the party backpack (carried by no creature).
    pub fn backpack(&self) -> &Inventory {
        &self.rules.backpack
    }

    /// Capacity of the party's ordinary backpack. The native repository accepts -1 as unlimited.
    pub fn backpack_capacity(&self) -> i32 {
        self.party_leader()
            .and_then(|id| self.game.int_set(id, "MaxInventory"))
            .filter(|&limit| limit > 0 || limit == -1)
            .unwrap_or(crate::screens_backend::inventory::DEFAULT_BACKPACK_MAX)
    }

    /// The ordinary stacks shown in the backpack. Plot items occupy a separate repository in the
    /// original (Inventory::CanAdd, 0x73f600), and worn items occupy equipment slots.
    pub fn backpack_slots_used(&self) -> usize {
        self.party_pool()
            .into_iter()
            .filter(|&id| !crate::script::funcs_query::is_plot_of(self, id))
            .count()
    }

    /// Whether `item` is in the party backpack.
    pub fn in_backpack(&self, item: ObjectId) -> bool {
        self.rules.backpack.carried.contains(&item)
    }

    /// Ability type 4 is supplied by usable items. Active companions share the
    /// backpack with the Warden; other creatures use their own carried items.
    fn accessible_ability_items(&self, owner: ObjectId) -> Vec<ObjectId> {
        if self.party_members().contains(&owner) {
            self.party_pool()
        } else {
            self.carried_of(owner)
        }
    }

    pub(crate) fn usable_item_ability(&self, item: ObjectId) -> Option<i32> {
        self.game
            .int_set(item, "ItemAbility")
            .filter(|&id| id > 0 && id != crate::save_session::NO_ITEM_PROPERTY)
    }

    pub(crate) fn item_abilities_for(&self, owner: ObjectId) -> Vec<i32> {
        let mut abilities: Vec<i32> = self
            .accessible_ability_items(owner)
            .into_iter()
            .filter_map(|id| self.usable_item_ability(id))
            .collect();
        abilities.sort_unstable();
        abilities.dedup();
        abilities
    }

    /// Consumables register their ability by item tag. Arbitrary names for learned
    /// abilities do not identify entries in the native cooldown lookup (0x71c250).
    pub(crate) fn has_item_ability(&self, owner: ObjectId, ability: i32, name: &str) -> bool {
        ability > 0
            && ability != crate::save_session::NO_ITEM_PROPERTY
            && self
                .accessible_ability_items(owner)
                .into_iter()
                .any(|item| {
                    self.game.int_set(item, "ItemAbility") == Some(ability)
                        && self
                            .object(item)
                            .is_some_and(|o| o.tag.eq_ignore_ascii_case(name))
                })
    }

    /// The pool of party items in list order: the backpack, then the carried items of each party member.
    pub fn party_pool(&self) -> Vec<ObjectId> {
        let mut pool = self.rules.backpack.carried.clone();
        for member in self.party_members() {
            if let Some(inventory) = self.inventory_of(member) {
                pool.extend(inventory.carried.iter().copied());
            }
        }
        pool
    }

    /// Take `item` out of whatever holds it (a creature, a placeable or store, or the backpack). It is then
    /// held by nothing until it is given to a holder again.
    pub(crate) fn remove_from_holder(&mut self, item: ObjectId) {
        if let Some(owner) = self.owner_of(item) {
            if let Some(inventory) = self.inventory_mut(owner) {
                inventory.take(item);
            }
        }
        self.rules.backpack.take(item);
    }

    /// Move `item` into the party backpack, out of its holder. False if the item does not exist.
    pub fn put_in_backpack(&mut self, item: ObjectId) -> bool {
        if !self.contains(item) {
            return false;
        }
        if self.in_backpack(item) {
            return true;
        }
        self.remove_from_holder(item);
        self.rules.backpack.carried.push(item);
        true
    }

    /// The base item of the money items (`bitm_base` row 17, "Money - Copper", `StackSize` 1000000).
    pub const CURRENCY_BASE_ITEM: i32 = 17;

    /// The base item for recipe scrolls, consumed when the party acquires one.
    pub(crate) const RECIPE_BASE_ITEM: i32 = 108;

    /// Take loot if the shared backpack has room. Copper adds directly to party gold.
    pub(crate) fn take_loot_if_room(&mut self, item: ObjectId, acquirer: ObjectId) -> bool {
        let money = self
            .rules
            .items
            .get(&item)
            .is_some_and(|record| record.base_item == Self::CURRENCY_BASE_ITEM);
        let capacity = self.backpack_capacity();
        if !money && capacity >= 0 && self.rules.backpack.carried.len() >= capacity as usize {
            self.inventory_full();
            return false;
        }
        self.take_into_backpack(item, acquirer)
    }

    /// Put `item` into the party backpack in play, as a container take or a store purchase does. When the item
    /// was held elsewhere, INVENTORY_REMOVED fires at its old holder and INVENTORY_ADDED at `acquirer` (see
    /// [`World::fire_inventory_added`]). False if the item does not exist.
    pub(crate) fn take_into_backpack(&mut self, item: ObjectId, acquirer: ObjectId) -> bool {
        if !self.contains(item) {
            return false;
        }
        if self.in_backpack(item) {
            return true;
        }
        let from = self.owner_of(item);
        // Copper is money: a pile taken from a container or a body adds its stack to the party's gold, and the pile
        // goes. The exe's inventory add (`0x740950`, vtable 0xb1b978) does it for any item whose base item word
        // (item+0x464) is 17, "Money - Copper": the stack (item+0x5f0) goes onto the owner's money (`0x7c9fe0`, current
        // plus amount) and the item is deleted, when the inventory belongs to the player's character. Not read: whether
        // a script's CreateItemOnObject reaches this add (the port converts only the container and body take).
        if self
            .rules
            .items
            .get(&item)
            .is_some_and(|record| record.base_item == Self::CURRENCY_BASE_ITEM)
        {
            let stack = self.item_stack_of(item).unwrap_or(1);
            if let Some(from) = from {
                self.fire_inventory_removed(item, from);
            }
            self.give_party_gold(stack);
            self.destroy(item);
            return true;
        }
        // Native inventory admission (0x740a58) learns and consumes base item 108, including duplicates.
        if self
            .rules
            .items
            .get(&item)
            .is_some_and(|record| record.base_item == Self::RECIPE_BASE_ITEM)
        {
            let recipe = self.creation.items.get(&item).map_or(0, |info| info.recipe);
            self.learn_recipe(recipe);
            if let Some(from) = from {
                self.fire_inventory_removed(item, from);
            }
            self.destroy(item);
            return true;
        }
        self.put_in_backpack(item);
        self.mark_new_item(item);
        if let Some(from) = from {
            self.fire_inventory_removed(item, from);
        }
        self.fire_inventory_added(item, acquirer);
        true
    }

    /// The item flag `Unique` (`GetItemUnique`, the movie's name colour): a script's `ItemUnique` when set, else the
    /// blueprint's `Unique`.
    pub fn item_unique(&self, item: ObjectId) -> bool {
        self.game.int_set(item, "ItemUnique").map_or_else(
            || crate::script::funcs_query::blueprint_int(self, item, "Unique") != 0,
            |flag| flag != 0,
        )
    }

    /// The item flag `Irremovable` (`SetItemIrremovable`, scripts only): the radial's Unequip is greyed and refused.
    pub fn item_irremovable(&self, item: ObjectId) -> bool {
        self.game.int(item, "ItemIrremovable") != 0
    }

    /// The item flag `Indestructible` (`SetItemIndestructible`): a script's flag when set, else true for a plot item
    /// (a quest item, the blueprint's `Plot`), which cannot be destroyed or sold. GUESSED: the engine's rule that makes a
    /// plot item indestructible (the movie only reads `.Indestructible`) is not read.
    pub fn item_indestructible(&self, item: ObjectId) -> bool {
        self.game.int_set(item, "ItemIndestructible").map_or_else(
            || crate::script::funcs_query::is_plot_of(self, item),
            |flag| flag != 0,
        )
    }

    /// Unique recipes available to the crafting screen. The save retains acquisition order.
    pub fn known_recipes(&self) -> std::collections::BTreeSet<i32> {
        self.known_recipe_ids().into_iter().collect()
    }

    /// Whether `item` is new: acquired into the party's items (a take, a purchase, a craft, a `give`) and not yet
    /// seen in the inventory. The inventory shows a new item's glow; its entry's roll-over clears the mark
    /// (`GUIInventory.ClearNewlyAcquiredFlag`, see [`World::clear_new_item`]). A restore does not mark an item (it
    /// keeps the saved marks; see `save_session`).
    pub fn is_new_item(&self, item: ObjectId) -> bool {
        self.rules.new_items.contains(&item)
    }

    /// Mark `item` as acquired: new until the inventory sees it.
    pub(crate) fn mark_new_item(&mut self, item: ObjectId) {
        if !self.rules.new_items.contains(&item) {
            self.rules.new_items.push(item);
        }
    }

    /// The inventory has seen `item` (its entry was rolled over): it is no longer new.
    pub fn clear_new_item(&mut self, item: ObjectId) {
        self.rules.new_items.retain(|&id| id != item);
    }

    /// The party's new items, in the order they were acquired (the save writes them).
    pub(crate) fn new_items(&self) -> &[ObjectId] {
        &self.rules.new_items
    }

    /// INVENTORY_ADDED (6) at `owner`, the item's new holder. The exe's sender (0x763100, called from the creature's
    /// add-item 0x6313a0 and the placeable's 0x6a2ee0) makes the owner the event's target and creator and the item
    /// its object 0. ITEM_ACQUIRED (1020) is not the engine's: the owner's `player_core` signals it at the module
    /// for an item whose `ITEM_SEND_ACQUIRED_EVENT` is set (171 of the 1260 item blueprints; 0x607C), and
    /// `sp_module_item_acq` runs the area's `<prefix>ev_item_acquired` (traced, `tests/item_events_real.rs`). Not fired for the spawn set-up of a
    /// creature's gear, nor for a save's restore (the exe sets the suppress bit, 0xc371b4 & 2).
    pub(crate) fn fire_inventory_added(&mut self, item: ObjectId, owner: ObjectId) {
        self.fire_inventory_event(crate::events::EventType::INVENTORY_ADDED, item, owner);
    }

    /// INVENTORY_REMOVED (7) at `owner`, the item's old holder (0x763240, the counterpart of
    /// [`World::fire_inventory_added`]). `player_core` signals ITEM_LOST (1034) for an item whose
    /// `ITEM_SEND_LOST_EVENT` is set (4 blueprints).
    pub(crate) fn fire_inventory_removed(&mut self, item: ObjectId, owner: ObjectId) {
        self.fire_inventory_event(crate::events::EventType::INVENTORY_REMOVED, item, owner);
    }

    fn fire_inventory_event(
        &mut self,
        kind: crate::events::EventType,
        item: ObjectId,
        owner: ObjectId,
    ) {
        if !self.contains(owner) {
            return;
        }
        let mut event = crate::events::Event::new(kind, owner, owner);
        event.set_object(0, item);
        self.dispatch(event);
    }

    /// Give `item` to `to` (a creature, placeable or store), out of the holder it has now. False, with the
    /// item back in the backpack, if `to` cannot hold it.
    pub fn move_item_to(&mut self, item: ObjectId, to: ObjectId) -> bool {
        if !self.contains(item) {
            return false;
        }
        if self.inventory_of(to).is_some_and(|inv| inv.contains(item)) {
            return true;
        }
        self.remove_from_holder(item);
        if self.give_item(to, item) {
            return true;
        }
        self.rules.backpack.carried.push(item);
        false
    }

    /// Make an item of blueprint `resref` for the hero and put it in the party backpack. A test and debug helper
    /// (the play view's `give` op). None if there is no hero or the blueprint cannot be made.
    pub fn give_hero_item(&mut self, resref: &str) -> Option<ObjectId> {
        let hero = self.hero()?;
        let item = self.create_item(hero, resref, "", 1)?;
        self.put_in_backpack(item);
        self.mark_new_item(item);
        Some(item)
    }

    /// Make an item of blueprint `resref` and have the hero acquire it into the party backpack as a pickup does: the
    /// item is made outside any holder, so INVENTORY_ADDED fires at the hero (and the module's item-acquired script runs
    /// for an item that asks for it). A debug helper (the play view's `acquire` op). None if there is no hero or the
    /// blueprint cannot be made.
    pub fn acquire_hero_item(&mut self, resref: &str) -> Option<ObjectId> {
        let hero = self.hero()?;
        let item = self.create_item(hero, resref, "", 1)?;
        self.remove_from_holder(item);
        self.take_into_backpack(item, hero);
        Some(item)
    }

    /// Make an item of blueprint `resref` for the hero and wear it in the first slot it fits. A test and debug
    /// helper (the play view's `wear` op). None if there is no hero, the blueprint cannot be made, or nothing fits.
    pub fn wear_hero_item(&mut self, resref: &str) -> Option<ObjectId> {
        let hero = self.hero()?;
        let item = self.create_item(hero, resref, "", 1)?;
        let slot = self.first_fitting_slot(item)?;
        self.equip_carried_item(hero, item, slot).then_some(item)
    }

    /// Create an item of `resref` for `owner` and wear it. In `slot` when it fits there (a saved
    /// worn item keeps its slot), else in the first slot that fits. None if it cannot be worn.
    pub fn wear_item_of(
        &mut self,
        owner: ObjectId,
        resref: &str,
        slot: Option<u32>,
    ) -> Option<ObjectId> {
        let item = self.create_item(owner, resref, "", 1)?;
        let slot = match slot.filter(|&s| self.fits_slot(item, s)) {
            Some(slot) => slot,
            None => self.first_fitting_slot(item)?,
        };
        self.equip_carried_item(owner, item, slot).then_some(item)
    }

    /// Make the stock of a placeable or store that is opened for the first time (its UTP `ItemList`).
    pub fn open_container(&mut self, id: ObjectId) {
        self.stock_on_first_use(id);
    }

    /// The party's gold: the `Money` each party member carries. Which creature holds the party money is open
    /// (gaps/items-and-interaction.md, question 11), so the sum is a port guess.
    pub fn party_gold(&self) -> i32 {
        self.party_members()
            .iter()
            .map(|&member| self.game.int_or(member, "Money", 0))
            .sum()
    }

    /// Pay `amount` gold out of the party's money, starting with the leader. False, with nothing paid, if the
    /// party has less.
    pub fn spend_party_gold(&mut self, amount: i32) -> bool {
        if amount < 0 || self.party_gold() < amount {
            return false;
        }
        let mut members = self.party_members();
        if let Some(leader) = self.party_leader() {
            members.retain(|&m| m != leader);
            members.insert(0, leader);
        }
        let mut left = amount;
        for member in members {
            let have = self.game.int_or(member, "Money", 0);
            let paid = have.min(left);
            self.game.set_int(member, "Money", have - paid);
            left -= paid;
            if left == 0 {
                break;
            }
        }
        true
    }

    /// Add `amount` gold to the party's money, to the leader (see [`World::party_gold`]).
    pub fn give_party_gold(&mut self, amount: i32) {
        if let Some(leader) = self.party_leader() {
            let have = self.game.int_or(leader, "Money", 0);
            self.game
                .set_int(leader, "Money", have.saturating_add(amount));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_party_pool_is_the_backpack_then_the_members_carried_items() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        let potion = world.create_item(hero, "potion", "potion_tag", 1).unwrap();
        let gold = world.create_item(hero, "gold", "gold_tag", 5).unwrap();
        let armour = world.create_item(hero, "armour", "armour_tag", 1).unwrap();
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        assert!(world.equip_carried_item(hero, armour, slot::CHEST));
        assert!(world.put_in_backpack(potion));
        assert!(world.in_backpack(potion));
        assert!(!world.in_backpack(gold));
        // The worn armour is not in the pool; the backpack's potion comes first, then the carried gold
        assert_eq!(world.party_pool(), vec![potion, gold]);
    }

    #[test]
    fn a_worn_items_visual_starts_on_equip_and_ends_on_unequip() {
        use crate::effects_visual::WornVisualChange;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        let axe = world.create_item(hero, "axe", "axe_tag", 1).unwrap();
        world.set_item_visual_rows(axe, vec![1067]);
        assert!(world.equip_carried_item(hero, axe, slot::CHEST));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: true
            }]
        );
        assert!(world.unequip_item_of(hero, axe));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: false
            }]
        );
        // A failed unequip (the item is carried now) queues nothing
        assert!(!world.unequip_item_of(hero, axe));
        assert!(world.take_worn_visual_changes().is_empty());
    }

    #[test]
    fn an_item_with_no_visual_changes_nothing_and_the_one_it_displaces_ends_its_visual() {
        use crate::effects_visual::WornVisualChange;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::CHEST,
                ..Default::default()
            },
        );
        let plain = world.create_item(hero, "plain", "", 1).unwrap();
        let axe = world.create_item(hero, "axe", "", 1).unwrap();
        world.set_item_visual_rows(axe, vec![1067]);
        assert!(world.equip_carried_item(hero, plain, slot::CHEST));
        assert!(world.take_worn_visual_changes().is_empty());
        // The axe takes the chest slot: the plain item goes back to the carried list, and the axe's visual starts
        assert!(world.equip_carried_item(hero, axe, slot::CHEST));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: true
            }]
        );
        // The axe replaced by the plain item: its visual ends
        assert!(world.equip_carried_item(hero, plain, slot::CHEST));
        assert_eq!(
            world.take_worn_visual_changes(),
            [WornVisualChange {
                target: hero,
                vfx: 1067,
                start: false
            }]
        );
    }

    #[test]
    fn an_item_moves_between_holders_and_the_backpack() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        assert!(world.move_item_to(coin, hero));
        assert_eq!(world.owner_of(coin), Some(hero));
        assert!(world.put_in_backpack(coin));
        assert!(world.in_backpack(coin));
        assert_eq!(world.owner_of(coin), None);
        assert!(!world.move_item_to(coin, ObjectId::INVALID));
        assert!(
            world.in_backpack(coin),
            "the item stays in the backpack when the target cannot hold it"
        );
    }

    #[test]
    fn party_gold_is_paid_from_the_leader_first_and_refused_when_short() {
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.give_party_gold(40);
        assert_eq!(world.party_gold(), 40);
        assert!(!world.spend_party_gold(41));
        assert_eq!(world.party_gold(), 40, "a refused payment takes nothing");
        assert!(world.spend_party_gold(15));
        assert_eq!(world.party_gold(), 25);
    }

    use crate::rules::items::{slot, BaseItemDef};
    use crate::world::{object_type, test_world, Object};

    fn id(n: u32) -> ObjectId {
        ObjectId(0x200 + n)
    }

    #[test]
    fn equip_moves_the_item_and_swaps_the_slot() {
        let mut inv = Inventory {
            carried: vec![id(1), id(2)],
            ..Default::default()
        };
        assert!(inv.equip(id(1), 3));
        assert_eq!(inv.carried, vec![id(2)]);
        assert_eq!(inv.equipped.get(&3), Some(&id(1)));

        // Equipping another item into slot 3 sends the first one back.
        assert!(inv.equip(id(2), 3));
        assert_eq!(inv.carried, vec![id(1)]);
        assert_eq!(inv.equipped.get(&3), Some(&id(2)));
    }

    #[test]
    fn equip_refuses_an_item_that_is_not_carried() {
        let mut inv = Inventory::default();
        assert!(!inv.equip(id(9), 1));
        assert!(inv.equipped.is_empty());
    }

    #[test]
    fn unequip_returns_the_item_to_the_carried_list() {
        let mut inv = Inventory {
            carried: vec![id(1)],
            ..Default::default()
        };
        inv.equip(id(1), 4);
        assert_eq!(inv.unequip(4), Some(id(1)));
        assert_eq!(inv.unequip(4), None);
        assert_eq!(inv.carried, vec![id(1)]);
    }

    #[test]
    fn take_removes_from_either_list() {
        let mut inv = Inventory {
            carried: vec![id(1)],
            ..Default::default()
        };
        inv.equip(id(1), 2);
        inv.carried.push(id(3));
        assert!(inv.take(id(1)));
        assert!(inv.take(id(3)));
        assert!(!inv.take(id(3)));
        assert!(inv.all().next().is_none());
    }

    #[test]
    fn equipping_checks_the_base_items_slots_and_the_creature() {
        let mut world = test_world();
        let creature = world.insert(Object::new(object_type::CREATURE, "c"));
        let sword = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        // A one-handed weapon: bit 0, the main hand.
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: 1 << slot::MAIN_HAND,
                ..Default::default()
            },
        );
        assert!(!world.equip_carried_item(creature, sword, slot::CHEST));
        assert!(world.equip_carried_item(creature, sword, slot::MAIN_HAND));
        assert_eq!(world.equipped_slot(creature, sword), Some(slot::MAIN_HAND));
        assert!(world.unequip_item_of(creature, sword));
        assert!(!world.unequip_item_of(creature, sword));
        assert!(world
            .inventory_of(creature)
            .unwrap()
            .carried
            .contains(&sword));
    }

    #[test]
    fn equipment_is_given_as_the_creature_equip_list() {
        let mut world = test_world();
        let creature = world.insert(Object::new(object_type::CREATURE, "c"));
        let sword = world
            .create_item(creature, "sword", "sword_tag", 1)
            .unwrap();
        assert!(world.equip_carried_item(creature, sword, slot::MAIN_HAND));
        let equipment = world.equipment_of(creature);
        assert_eq!(equipment.len(), 1);
        assert_eq!(equipment[0].slot, slot::MAIN_HAND);
        assert_eq!(equipment[0].template_resref, "sword");
        assert!(world.equipment_of(ObjectId::INVALID).is_empty());
    }

    #[test]
    fn a_switch_of_the_weapon_set_wears_the_other_sets_weapons_and_keeps_the_armour() {
        use crate::effects_visual::WornVisualChange;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: u32::MAX,
                ..Default::default()
            },
        );
        let sword = world.create_item(hero, "sword", "", 1).unwrap();
        let bow = world.create_item(hero, "bow", "", 1).unwrap();
        let arrows = world.create_item(hero, "arrows", "", 20).unwrap();
        let armour = world.create_item(hero, "armour", "", 1).unwrap();
        world.set_item_visual_rows(sword, vec![1067]);
        world.set_item_visual_rows(bow, vec![1068]);
        assert!(world.equip_carried_item(hero, sword, slot::MAIN_HAND));
        assert!(world.equip_carried_item(hero, armour, slot::CHEST));
        // The bow is the other set's: it sits in the main hand of set 1, and is no longer carried
        assert!(world.stow_in_other_set(hero, bow, slot::MAIN_HAND));
        assert!(world.stow_in_other_set(hero, arrows, slot::RANGED_AMMO));
        assert!(!world.equipment_of(hero).iter().any(|item| item.slot == slot::RANGED_AMMO));
        assert!(
            !world.stow_in_other_set(hero, armour, slot::CHEST),
            "armour is not a weapon of a set"
        );
        assert!(
            !world.stow_in_other_set(hero, bow, slot::MAIN_HAND),
            "not carried any more"
        );
        let inventory = |w: &World| w.inventory_of(hero).unwrap().clone();
        assert_eq!(
            inventory(&world).equipped.get(&slot::MAIN_HAND),
            Some(&sword)
        );
        assert_eq!(
            inventory(&world).other_set.get(&slot::MAIN_HAND),
            Some(&bow)
        );
        assert!(
            inventory(&world).contains(bow),
            "the other set's weapon is still the hero's"
        );
        assert!(inventory(&world).carried.is_empty());
        // Setting the weapons up queued the sword's and the bow's visuals only through the equip: clear that
        world.take_worn_visual_changes();

        // SwitchWeaponSet to set 1: the sword comes off (its visual ends), the bow goes on (its visual starts), the
        // armour stays
        assert!(world.switch_weapon_set(hero, 1));
        assert_eq!(world.active_weapon_set_of(hero), 1);
        assert_eq!(inventory(&world).equipped.get(&slot::MAIN_HAND), Some(&bow));
        assert!(world.equipment_of(hero).iter().any(|item| item.slot == slot::RANGED_AMMO && item.template_resref == "arrows"));
        assert_eq!(inventory(&world).equipped.get(&slot::CHEST), Some(&armour));
        assert_eq!(
            inventory(&world).other_set.get(&slot::MAIN_HAND),
            Some(&sword)
        );
        assert_eq!(
            world.take_worn_visual_changes(),
            [
                WornVisualChange {
                    target: hero,
                    vfx: 1067,
                    start: false
                },
                WornVisualChange {
                    target: hero,
                    vfx: 1068,
                    start: true
                },
            ]
        );
        // -1 is the next set (back to 0): the bow comes off, the sword goes on
        assert!(world.switch_weapon_set(hero, -1));
        assert_eq!(world.active_weapon_set_of(hero), 0);
        assert!(!world.equipment_of(hero).iter().any(|item| item.slot == slot::RANGED_AMMO));
        assert_eq!(
            inventory(&world).equipped.get(&slot::MAIN_HAND),
            Some(&sword)
        );
        assert_eq!(
            world.take_worn_visual_changes(),
            [
                WornVisualChange {
                    target: hero,
                    vfx: 1068,
                    start: false
                },
                WornVisualChange {
                    target: hero,
                    vfx: 1067,
                    start: true
                },
            ]
        );
        // A value that is neither set changes nothing; switching to the set in use changes nothing and queues nothing
        assert!(!world.switch_weapon_set(hero, 7));
        assert_eq!(world.active_weapon_set_of(hero), 0);
        assert!(world.switch_weapon_set(hero, 0));
        assert!(world.take_worn_visual_changes().is_empty());
        assert!(
            !world.switch_weapon_set(ObjectId::INVALID, 1),
            "not a creature"
        );
    }

    /// Pass 477: `arl100pt_siege` arms every militiaman with `EquipItem(.., dagger, MAIN_HAND, 0)` and
    /// `EquipItem(.., short bow, MAIN_HAND, 1)`, then `SwitchWeaponSet(.., 1)`. The fourth argument is the weapon set,
    /// which the port ignored: both items went to the worn main hand (the bow displacing the dagger), so the set was
    /// never built and the switch did nothing.
    #[test]
    fn equip_item_with_a_weapon_set_builds_the_other_set() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "militia"));
        world.rules.tables.base_items.insert(
            0,
            BaseItemDef {
                id: 0,
                equippable_slots: u32::MAX,
                ..Default::default()
            },
        );
        let old = world.create_item(hero, "old", "", 1).unwrap();
        assert!(world.equip_carried_item(hero, old, slot::MAIN_HAND));
        let dagger = world.create_item(hero, "dagger", "", 1).unwrap();
        let bow = world.create_item(hero, "bow", "", 1).unwrap();
        let equip = |world: &mut World, item: ObjectId, set: i32| {
            let args = vec![
                Variable::Object(hero),
                Variable::Object(item),
                Variable::Int(slot::MAIN_HAND as i32),
                Variable::Int(set),
            ];
            let mut host = DaHost::dao(world);
            invoke(&mut host, "EquipItem", args)
        };
        // Set 0 is in use: the dagger is worn in set 0 (it replaces the old item), the bow waits in set 1
        assert_eq!(equip(&mut world, dagger, 0), Variable::Int(1));
        assert_eq!(equip(&mut world, bow, 1), Variable::Int(1));
        let inventory = world.inventory_of(hero).unwrap().clone();
        assert_eq!(inventory.equipped.get(&slot::MAIN_HAND), Some(&dagger));
        assert_eq!(inventory.other_set.get(&slot::MAIN_HAND), Some(&bow));
        assert_eq!(inventory.carried, vec![old], "the replaced item is carried");
        // SwitchWeaponSet(.., 1) now wears the bow and puts the dagger away
        assert!(world.switch_weapon_set(hero, 1));
        let inventory = world.inventory_of(hero).unwrap().clone();
        assert_eq!(inventory.equipped.get(&slot::MAIN_HAND), Some(&bow));
        assert_eq!(inventory.other_set.get(&slot::MAIN_HAND), Some(&dagger));
        // Set 1 is in use now: an equip into set 0 goes to the other set, an equip with -1 is worn
        let spare = world.create_item(hero, "spare", "", 1).unwrap();
        assert_eq!(equip(&mut world, spare, 0), Variable::Int(1));
        let inventory = world.inventory_of(hero).unwrap().clone();
        assert_eq!(inventory.other_set.get(&slot::MAIN_HAND), Some(&spare));
        assert!(inventory.carried.contains(&dagger), "the dagger went back");
        let worn = world.create_item(hero, "worn", "", 1).unwrap();
        assert_eq!(equip(&mut world, worn, -1), Variable::Int(1));
        assert_eq!(
            world
                .inventory_of(hero)
                .unwrap()
                .equipped
                .get(&slot::MAIN_HAND),
            Some(&worn)
        );
    }

    #[test]
    fn a_placeable_holds_items_and_they_go_with_it() {
        let mut world = test_world();
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        assert_eq!(world.owner_of(coin), Some(chest));
        assert!(world.inventory_of(chest).unwrap().contains(coin));
        assert!(
            world.rules.creatures.is_empty(),
            "a placeable has no creature record"
        );
        world.destroy(chest);
        assert!(!world.contains(coin));
        assert!(world.rules.containers.is_empty());
    }

    /// A take from a container sends INVENTORY_REMOVED (7) to the container and INVENTORY_ADDED (6) to the taker,
    /// each with the item as object 0; ITEM_ACQUIRED is the taker's script's to send. A second take of the same item
    /// is a no-op and fires nothing.
    #[test]
    fn taking_an_item_sends_removed_to_the_container_and_added_to_the_taker_once() {
        use crate::events::EventType;
        let mut world = test_world();
        world.ensure_module();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let coin = world.create_item(chest, "gold", "", 5).unwrap();
        world.dispatched.clear();
        assert!(world.take_into_backpack(coin, hero));
        assert!(world.in_backpack(coin));
        assert_eq!(
            world.dispatched,
            vec![
                (chest, EventType::INVENTORY_REMOVED),
                (hero, EventType::INVENTORY_ADDED)
            ],
        );
        world.dispatched.clear();
        assert!(world.take_into_backpack(coin, hero));
        assert!(world.dispatched.is_empty(), "already carried: no event");
    }

    #[test]
    fn a_pile_of_copper_taken_from_a_container_is_party_gold() {
        use crate::events::EventType;
        let mut world = test_world();
        world.ensure_module();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        world.join_party(hero);
        world.set_hero_for_tests(hero);
        let chest = world.insert(Object::new(object_type::PLACEABLE, "chest"));
        let copper = world.create_item(chest, "gen_im_copper", "", 1250).unwrap();
        world.rules.items.get_mut(&copper).unwrap().base_item = World::CURRENCY_BASE_ITEM;
        world.dispatched.clear();
        assert!(world.take_into_backpack(copper, hero));
        assert_eq!(world.party_gold(), 1250);
        assert!(!world.contains(copper), "the pile is money, not an item");
        assert_eq!(world.inventory_of(chest).unwrap().all().count(), 0);
        assert!(world
            .dispatched
            .contains(&(chest, EventType::INVENTORY_REMOVED)));
    }
}
