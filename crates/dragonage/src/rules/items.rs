//! Items: what an item is in the rules layer (its base item and its decoded properties), and the
//! item tables they read: `bitm_base` (base items, with the slots they can go in) and `itemprps`
//! (item properties). Inventories are in [`crate::inventory`].
//!
//! Property decoding. A blueprint's `PropertiesList` holds `PropertyID` and `PropertyPower` pairs.
//! The `PropertyID` is the `ID` of an `itemprps` row. Its `Effect` is the effect type (1012 is
//! MODIFY_PROPERTY), its `Int0` the property the bonus changes (the ids of the `properties` table),
//! and its `Float0` the amount per power. The row labels say so: "Increase Combat Stamina Regen
//! (0.25 per power)" is 6074, with Float0 0.25. So the amount is `Float0 * PropertyPower`. An
//! `Int0` of [`ALL_ATTRIBUTES`] is "Increase All Attributes", which is read here as the six
//! attributes. Both readings are from the table and its labels, not checked in the binary.

use nwscript::ObjectId;

use crate::det::HashMap;
use aurora::gda::Table;

pub use crate::inventory::Inventory;

use super::effects::MODIFY_PROPERTY;
use super::tables::ATTRIBUTES;

/// Equip slots. They are the struct ids of a creature's `Equip_ItemList`, and the bit numbers of a
/// base item's `EquippableSlots`. These are the `InventorySlot` values of
/// `src/engines/dragonage/types.h`, and the `bitm_base` masks agree with them (a helm is bit 5,
/// boots bit 6, rings 9 and 10, the amulet 11, the belt 12).
pub mod slot {
    pub const MAIN_HAND: u32 = 0;
    pub const OFF_HAND: u32 = 1;
    pub const RANGED_AMMO: u32 = 2;
    pub const CHEST: u32 = 4;
    pub const HEAD: u32 = 5;
    pub const BOOTS: u32 = 6;
    pub const GLOVES: u32 = 7;
    pub const CLOAK: u32 = 8;
    pub const RING1: u32 = 9;
    pub const RING2: u32 = 10;
    pub const NECK: u32 = 11;
    pub const BELT: u32 = 12;
    pub const BITE: u32 = 13;
    pub const SHALE_SHOULDERS: u32 = 14;
    pub const SHALE_CHEST: u32 = 15;
    pub const SHALE_RIGHT_ARM: u32 = 16;
    pub const SHALE_LEFT_ARM: u32 = 17;
    pub const DOG_WARPAINT: u32 = 18;
    pub const DOG_COLLAR: u32 = 19;
    /// The slots each weapon set has its own of: the main hand, the off hand and the ammunition. The armour and the
    /// accessories are shared by both sets. The save's real layout holds items of set 1 in these three slots (Slot_12:
    /// a bow in the main hand, and quivers in both sets), and in no other slot that is a weapon.
    pub const WEAPON_SET: [u32; 3] = [MAIN_HAND, OFF_HAND, RANGED_AMMO];
}

/// The `PropertyID` of "Increase All Attributes" (`itemprps` `Int0` -1000).
pub const ALL_ATTRIBUTES: i32 = -1000;

/// One property of an item, decoded from a blueprint entry and its `itemprps` row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ItemProperty {
    /// The blueprint's `PropertyID`, a row of `itemprps`. Zero for a bonus a script added.
    pub property_id: i32,
    /// The blueprint's `PropertyPower`.
    pub power: i32,
    /// The effect type the property applies while equipped (`Effect`). Zero when the id is not
    /// in the table.
    pub effect: i32,
    /// `Int0`. For a property effect this is the property the bonus changes.
    pub int0: i32,
    /// The amount: `Float0` times the power for a blueprint property. For a property effect this
    /// is the bonus.
    pub float0: f32,
    /// One of the six attribute entries an [`ALL_ATTRIBUTES`] property expands to. The save writes that property once, as
    /// the blueprint has it (`Int0` -1000 with the amount; see `World::saved_effects`), not as six records.
    pub all_attributes: bool,
}

impl ItemProperty {
    /// The property this bonus changes and by how much, or None if it changes none.
    pub fn property_modifier(&self) -> Option<(i32, f32)> {
        (self.effect == MODIFY_PROPERTY).then_some((self.int0, self.float0))
    }
}

/// The rules data of one item.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// The base item id (`bitm_base` and `itemstats`). 0 when the blueprint could not be read.
    pub base_item: i32,
    /// The blueprint's `Material` (a `materialtypes` row): the grade that scales the item's stats in GetItemStat.
    /// What GetItemMaterialType and SetItemMaterialType read and write.
    pub material: i32,
    pub tag: String,
    pub resref: String,
    /// The decoded blueprint properties, and any a script added with AddItemProperty.
    pub properties: Vec<ItemProperty>,
    /// Where the item was worn when its owner's gear was stored in a container (StoreFollowerInventory). Set by
    /// the store and used by the restore, which puts the item back in that slot when its weapon set is active.
    /// None for an item that was carried, or that no store has moved.
    pub stowed: Option<Stowed>,
    /// The creature whose StoreFollowerInventory moved the item into a container. RestoreFollowerInventory takes back
    /// only the items its creature stored (the exe's restore, 0x639290, looks each item up in the store's record map
    /// and acts only on a record whose owner is the restoring creature): what the container held of its own, such as
    /// the loot a placeable rolled at its spawn, stays in it.
    pub stored_from: Option<ObjectId>,
    /// The `vfx_base` rows of the visual effects the item applies while it is worn (the type-4 effects of its effect
    /// list): the item's visual starts when it is equipped and ends when it is taken off (`inventory`). The engine
    /// starts it from the item's on-hit property (pass 262, `FUN_00759190` mode 2 and `FUN_00758fd0`): the item's
    /// `OnHitEffectID` is a row of `itemprps`, whose `VFX` column is the row, applied to the wearer as an
    /// `EffectVisualEffect` with the item as its creator. A blueprint gives its own property's row here; a save gives
    /// the rows of its effect list (an upgrade's on-hit property replaces the blueprint's, so the saved list is the
    /// truth for an item with upgrades).
    pub visual_rows: Vec<i32>,
    /// The runes set in the item (a save's `ItemSubitemsResRefs`, 1019: the hero's Veshialle axe in the sample saves
    /// holds the Dweomer, Frost and Flame runes), as blueprint resrefs, and their blueprints' properties. A rune's
    /// bonus is the item's while it is worn: the save's effect list holds the Dweomer rune's spell resistance +10 with
    /// the axe as its creator, next to the axe's own bonuses.
    pub runes: Vec<String>,
    /// The slot each rune of `runes` sits in (the item-upgrade movie's slot index; the exe's item holds a slot vector
    /// with -1 for an empty one, so a rune dropped on the third slot leaves the first two empty, `0x759b00`). Empty
    /// until a rune is set from the screen: a save lists only the runes, which then sit in slots 0, 1, 2 in order.
    pub rune_slots: Vec<usize>,
    pub rune_properties: Vec<ItemProperty>,
}

/// The `itemprps` ids of "+N damage vs darkspawn / spirits / Fade creatures" (`IPType` 2, `Effect` 0, `Float0` 2 per power).
/// 6107 (beasts) is the one `rules_core` reads by itself (its ITEM_ON_HIT arm); these three have no reader in any script.
/// GUESSED: the exe adds them to the swing; the port adds them to the impact (`script::funcs_rules::damage_bonus`).
pub const VS_DARKSPAWN: i32 = 1511;
pub const VS_SPIRITS: i32 = 1513;
pub const VS_FADE: i32 = 1514;

/// The elemental damage bonuses (properties 55 to 59, carried by the elemental staves: `itemprps` 10007 to 10011, "+2.5% per
/// power"): the `damagetypes` row of the damage effect's integer 0 (verified for fire: a fireball's damage effect carries
/// 2) and the creature property its bonus is kept under. GUESSED mapping of the other rows from the table's colours: 3 cold,
/// 4 lightning, 5 nature, 8 spirit.
pub const ELEMENT_BONUSES: [(i32, i32); 5] = [(2, 55), (8, 56), (3, 57), (5, 58), (4, 59)];

impl Item {
    /// The flat damage this item adds against a creature of `race` (`race_base` id; GUESSED: 7 darkspawn, 6 fantastical
    /// (spirits), 4 demons, see `heroic::kill_rows`): the sum of its "damage vs" properties that name the race.
    pub fn damage_vs_race(&self, race: i32) -> f32 {
        self.bonuses()
            .filter(|p| match p.property_id {
                VS_DARKSPAWN => race == 7,
                VS_SPIRITS => race == 6,
                VS_FADE => race == 4 || race == 6,
                _ => false,
            })
            .map(|p| p.float0)
            .sum()
    }

    /// The item's properties and its runes', the bonuses it gives while it is worn.
    pub fn bonuses(&self) -> impl Iterator<Item = &ItemProperty> {
        self.properties.iter().chain(&self.rune_properties)
    }
}

/// The slot and weapon set an item was worn in when the store took it off (see [`Item::stowed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stowed {
    pub slot: u32,
    pub weapon_set: i32,
}

/// One base item from `bitm_base`: what it is, and the slots it can be equipped in.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct BaseItemDef {
    pub id: i32,
    pub label: String,
    /// `DefaultIcon`: used when the item's blueprint does not provide an icon.
    pub default_icon: String,
    /// The slots the item can go in, one bit per slot number (see [`slot`]). Zero for an item that
    /// cannot be equipped.
    pub equippable_slots: u32,
    /// `ArmorType`: 1 light, 2 medium, 3 heavy, 4 massive, 5 clothing. Zero for other items.
    pub armor_type: i32,
    /// `StackSize`: the most items one stack holds. A guess at the maximum (see NOTES.md).
    pub max_stack: i32,
    /// `WeaponWield`: 3 is a two-handed weapon (the engine's combat script tests it).
    pub weapon_wield: i32,
    /// `PiercingType`: the finishing-blow selection accepts 1 (bladed) or 2 (blunt).
    pub piercing_type: i32,
    /// `CombatRating`, `StrengthModifier` and `BaseDamage`: the columns GetWeaponAttackRating,
    /// GetWeaponStrengthModifier and GetWeaponBaseDamage read in the engine (verified).
    pub combat_rating: f32,
    pub strength_modifier: f32,
    pub base_damage: i32,
    /// `Range` (metres): the distance a ranged weapon attacks from. Zero for a melee weapon. A bow, a crossbow and
    /// the mage's staff have 45 (`Type` 6 and 5). The staff and the bows attack from this distance, not from melee
    /// reach (see `World::ranged_reach`).
    pub range: f32,
    /// `Type`: 1 other, 2 melee weapon, 3 shield, 4 armour (with the helmets, gloves, boots and clothing), 5 staff,
    /// 6 ranged weapon, 7 ammunition, 8 rune. Zero for the invalid row.
    pub item_type: i32,
    /// `NameStrRef`: the name an item of this base takes when its blueprint has no name of its own (the "Other -
    /// Generic" row is "Generic"). Zero or the invalid reference when the row has none.
    pub name_str_ref: u32,
    /// `ReqProp1` and `ReqProp2` with their `ReqProp1Val` and `ReqProp2Val`: an attribute (1 Strength to 6
    /// Constitution, see `rules::tables`) the wearer needs, and how much. Zero for none.
    pub req_props: [(i32, i32); 2],
    /// `ShowMaterial`: 1 for the base items whose material is shown and scaled with the wearer's level (weapons, shields,
    /// armour, helmets, gloves and boots); 0 for rings, amulets, belts, ammunition, clothing and the creature weapons.
    /// `ScaleEquippedItems` leaves an item with 0 alone (see [`scaled_material`]).
    pub show_material: bool,
    /// `RuneSlots`: on a rune's base item (`Type` 8) the mask of equipment slots the rune goes in (3, main and off hand,
    /// for "Rune - Weapon"; 18, the shield and the chest, for "Rune - Armor"); the movie reads it as the rune's
    /// `RuneSlotMask` and tests it against the item's `EquippableSlots`. Zero for every other base item.
    pub rune_slot_mask: u32,
    /// `RuneCount`: 0 on the melee weapons and -100 on every other row of the install; the item's rune slots are this
    /// plus the material grade's `RuneCount` (see [`super::tables::Tables::rune_slot_capacity`]).
    pub rune_count: i32,
    /// `Ammo` (hash `0xe6203b7e`): the base item of the ammunition a ranged weapon shoots (27 "Ammunition - Arrow" for
    /// both bows, 35 "Bolt" for the crossbow, 101 "Staff Projectile" for the staves), 0 for any other base item. The
    /// equip handler `0x797d10` reads it (see `World::make_ammunition`).
    pub ammo: i32,
    /// `DefaultResource`, used for the engine-created ammunition in this row.
    pub default_resource: String,
    /// `Projectile` (hash `0x15032bb`): the `PRJ_base` row an ammunition base item flies (1 Arrow for 27, 3 Bolt for 35, 6 the
    /// mage's staff bolt for 101); 0 for any other base item. `0x6b6f60` reads it off the slot-2 item for a basic attack.
    pub projectile: i32,
}

impl BaseItemDef {
    /// Whether the item can be equipped in `slot`.
    pub fn fits(&self, slot: u32) -> bool {
        slot < 32 && self.equippable_slots & (1 << slot) != 0
    }
}

/// One row of `itemprps`: the bonus a blueprint property gives.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ItemPropertyDef {
    pub id: i32,
    pub label: String,
    pub effect: i32,
    pub int0: i32,
    /// `Int1` (the codex-XP row 6076 holds its 25 percent here).
    pub int1: i32,
    /// The amount per power.
    pub float0: f32,
    /// `VFX`: the `vfx_base` row of the visual the property plays on the wearer while the item is worn (1067 for the
    /// fire properties 4001 and 4002, 1068 cold, 1069 electricity). 0 for none. See [`Item::visual_rows`].
    pub vfx: i32,
    /// `IPType`: 3 for the restriction rows ("Required: Mage", "Restriction: Morrigan"; 6001 to 6064, 10005 to 10018), whose
    /// `ConditionScript` the exe runs to ask whether a creature may use the item (`0x6ae8b0`, see
    /// `World::item_restrictions_allow`).
    pub ip_type: i32,
    /// `ConditionScript`: the restriction script (`ip_restrict_*`), empty when the row has none.
    pub condition_script: String,
    /// `NameStrID`: the talk-table string of the row's name ("Required: Mage"), which the exe's requirement list shows
    /// for a restriction row (`0x715440`); 0 for none.
    pub name_str_id: u32,
    /// `BaseCost` (hash 0xb28db889): the copper a power of the property adds to the item's value (5,000 for +1 of an
    /// attribute, 350 to 30,000 over the table). See [`crate::rules::tables::Tables::item_value`].
    pub base_cost: i32,
}

/// The slots `ScaleEquippedItems` scales: the twelve it walks (exe 0x6a88f0, the list at 0xb0f880), each through the
/// creature's current equipment (the active weapon set for the three weapon slots).
pub const SCALED_SLOTS: [u32; 12] = [
    slot::MAIN_HAND,
    slot::OFF_HAND,
    slot::RANGED_AMMO,
    slot::CHEST,
    slot::HEAD,
    slot::BOOTS,
    slot::GLOVES,
    slot::RING1,
    slot::RING2,
    slot::NECK,
    slot::BELT,
    slot::BITE,
];

/// The `TS_Material` (M2DA 199) column hashes `Material1` to `Material8` (exe table 0xb0f860): the column the scaling
/// reads is `level / 3`.
pub const SCALING_COLUMNS: [u32; 8] = [
    0xee7d_8e65,
    0xc550_dda6,
    0xdc4b_ece7,
    0x930a_7a20,
    0x8a11_4b61,
    0xa13c_18a2,
    0xb827_29e3,
    0x3fbf_352c,
];

/// The column of `TS_Material` that a creature of `level` reads: `level / 3`, which the exe's signed division (0x6a8993)
/// truncates toward zero, valid for 0 to 7 (an unsigned compare against 7 at 0x6a89a3 skips the rest). So levels 24 and
/// above, and levels below -2, scale nothing.
pub fn scaling_tier(level: i32) -> Option<usize> {
    usize::try_from(level / 3).ok().filter(|&tier| tier < 8)
}

/// What `ScaleEquippedItems` makes of an item's material (exe 0x6a88f0 -> 0x756540): the `TS_Material` cell in the row
/// the item's `MaterialProgress` names and the column of the creature's level (`cell` reads the column `Material1` to
/// `Material8` by index). A cell of 0 (a row or column the sheet lacks reads as 0) leaves the material alone. The item
/// is scaled only when its base item shows a material (`ShowMaterial`, [`BaseItemDef::show_material`]).
pub fn scaled_material(
    show_material: bool,
    level: i32,
    mut cell: impl FnMut(usize) -> i32,
) -> Option<i32> {
    if !show_material {
        return None;
    }
    let material = cell(scaling_tier(level)?);
    (material != 0).then_some(material)
}

/// Read `bitm_base` into base items, keyed by their `ID` column. A repeated id keeps the first row.
pub fn read_base_items(table: &Table) -> HashMap<i32, BaseItemDef> {
    let mut items = HashMap::default();
    for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
        let id = row.int("ID");
        items.entry(id).or_insert_with(|| BaseItemDef {
            id,
            label: row.string("Label").to_string(),
            default_icon: row.string("DefaultIcon").to_string(),
            equippable_slots: row.int("EquippableSlots") as u32,
            armor_type: row.int("ArmorType"),
            max_stack: row.int("StackSize"),
            weapon_wield: row.int("WeaponWield"),
            piercing_type: row.int("PiercingType"),
            combat_rating: row.float("CombatRating"),
            strength_modifier: row.float("StrengthModifier"),
            base_damage: row.int("BaseDamage"),
            range: row.float("Range"),
            item_type: row.int("Type"),
            name_str_ref: row.int("NameStrRef") as u32,
            req_props: [
                // The values are float columns in the install (type 2): `row.int` read them as 0, so no item showed a
                // requirement line (pass 592)
                (row.int("ReqProp1"), row.float("ReqProp1Val") as i32),
                (row.int("ReqProp2"), row.float("ReqProp2Val") as i32),
            ],
            show_material: row.int("ShowMaterial") != 0,
            rune_slot_mask: row.int("RuneSlots") as u32,
            rune_count: row.int("RuneCount"),
            ammo: row.int("Ammo"),
            default_resource: row.string("DefaultResource").to_owned(),
            projectile: row.int("Projectile"),
        });
    }
    items
}

/// Read `itemprps` into item property definitions, keyed by their `ID` column.
pub fn read_item_properties(table: &Table) -> HashMap<i32, ItemPropertyDef> {
    let mut defs = HashMap::default();
    for row in (0..table.row_count()).filter_map(|i| table.row(i)) {
        let id = row.int("ID");
        defs.entry(id).or_insert_with(|| ItemPropertyDef {
            id,
            label: row.string("Label").to_string(),
            effect: row.int("Effect"),
            int0: row.int("Int0"),
            int1: row.int("Int1"),
            float0: row.float("Float0"),
            vfx: row.int("VFX"),
            ip_type: row.int("IPType"),
            condition_script: match row.string("ConditionScript") {
                "****" => String::new(),
                script => script.to_string(),
            },
            name_str_id: row.int("NameStrID") as u32,
            base_cost: row.int("BaseCost"),
        });
    }
    defs
}

/// Decode blueprint property entries, each a `(PropertyID, PropertyPower)` pair, into the item's
/// properties. An id with no `itemprps` row is kept with no effect, so it is still listed.
pub fn decode_properties(
    defs: &HashMap<i32, ItemPropertyDef>,
    entries: &[(i32, i32)],
) -> Vec<ItemProperty> {
    let mut decoded = Vec::new();
    for &(property_id, power) in entries {
        let Some(def) = defs.get(&property_id) else {
            decoded.push(ItemProperty {
                property_id,
                power,
                ..Default::default()
            });
            continue;
        };
        let amount = def.float0 * power as f32;
        if def.effect == MODIFY_PROPERTY && def.int0 == ALL_ATTRIBUTES {
            for &attribute in ATTRIBUTES.iter() {
                decoded.push(ItemProperty {
                    property_id,
                    power,
                    effect: def.effect,
                    int0: attribute,
                    float0: amount,
                    all_attributes: true,
                });
            }
        } else {
            decoded.push(ItemProperty {
                property_id,
                power,
                effect: def.effect,
                int0: def.int0,
                float0: amount,
                all_attributes: false,
            });
        }
    }
    decoded
}

#[cfg(test)]
mod tests {
    use super::super::tables::testing::table;
    use super::*;

    fn defs(rows: &[ItemPropertyDef]) -> HashMap<i32, ItemPropertyDef> {
        rows.iter().map(|d| (d.id, d.clone())).collect()
    }

    fn modify(id: i32, int0: i32, float0: f32) -> ItemPropertyDef {
        ItemPropertyDef {
            id,
            label: String::new(),
            effect: MODIFY_PROPERTY,
            int0,
            int1: 0,
            float0,
            vfx: 0,
            ip_type: 0,
            condition_script: String::new(),
            name_str_id: 0,
            base_cost: 0,
        }
    }

    #[test]
    fn only_modify_property_gives_a_modifier() {
        let bonus = ItemProperty {
            effect: MODIFY_PROPERTY,
            int0: 2,
            float0: 1.5,
            ..Default::default()
        };
        assert_eq!(bonus.property_modifier(), Some((2, 1.5)));
        let other = ItemProperty {
            effect: 1027,
            ..Default::default()
        };
        assert_eq!(other.property_modifier(), None);
    }

    #[test]
    fn a_damage_vs_property_counts_against_its_race_only() {
        let item = Item {
            properties: vec![
                ItemProperty {
                    property_id: VS_DARKSPAWN,
                    float0: 4.0,
                    ..Default::default()
                },
                ItemProperty {
                    property_id: VS_FADE,
                    float0: 2.0,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(item.damage_vs_race(7), 4.0);
        assert_eq!(item.damage_vs_race(4), 2.0);
        assert_eq!(item.damage_vs_race(5), 0.0);
    }

    #[test]
    fn the_amount_is_the_float_times_the_power() {
        // "Increase Combat Stamina Regen (0.25 per power)": property 30, 0.25 a power.
        let defs = defs(&[modify(6074, 30, 0.25)]);
        let decoded = decode_properties(&defs, &[(6074, 10)]);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].property_id, 6074);
        assert_eq!(decoded[0].power, 10);
        assert_eq!(decoded[0].property_modifier(), Some((30, 2.5)));
    }

    #[test]
    fn all_attributes_is_read_as_the_six_attributes() {
        let defs = defs(&[modify(1006, ALL_ATTRIBUTES, 1.0)]);
        let decoded = decode_properties(&defs, &[(1006, 2)]);
        let mods: Vec<(i32, f32)> = decoded
            .iter()
            .filter_map(|p| p.property_modifier())
            .collect();
        assert_eq!(
            mods,
            vec![(1, 2.0), (2, 2.0), (3, 2.0), (4, 2.0), (5, 2.0), (6, 2.0)]
        );
    }

    #[test]
    fn an_unknown_id_is_kept_with_no_effect() {
        let decoded = decode_properties(&HashMap::default(), &[(9999, 3)]);
        assert_eq!(
            decoded,
            vec![ItemProperty {
                property_id: 9999,
                power: 3,
                ..Default::default()
            }]
        );
        assert_eq!(decoded[0].property_modifier(), None);
    }

    #[test]
    fn a_base_item_fits_the_slots_in_its_mask() {
        // A longsword: main hand and off hand (bits 0 and 1), as bitm_base gives it.
        let longsword = BaseItemDef {
            equippable_slots: 3,
            ..Default::default()
        };
        assert!(longsword.fits(slot::MAIN_HAND));
        assert!(longsword.fits(slot::OFF_HAND));
        assert!(!longsword.fits(slot::CHEST));
        assert!(!BaseItemDef::default().fits(slot::MAIN_HAND));
    }

    #[test]
    fn base_items_are_read_by_column_name() {
        let t = table(
            "ID Label EquippableSlots ArmorType StackSize DefaultIcon\n\
             2 Longsword 3 0 1 ico_longsword\n\
             16375 Clothing 16 5 99 ico_clothing\n",
        );
        let items = read_base_items(&t);
        assert_eq!(items[&2].equippable_slots, 3);
        assert_eq!(items[&2].label, "Longsword");
        assert_eq!(items[&2].default_icon, "ico_longsword");
        assert_eq!(items[&2].max_stack, 1);
        assert_eq!(items[&16375].armor_type, 5);
        assert_eq!(items[&16375].max_stack, 99);
    }

    #[test]
    fn base_items_give_their_name_and_their_attribute_requirements() {
        // The longsword needs 11 Strength (ReqProp1 1), the dagger 10 Dexterity (2), the light armour 10 Strength
        let t = table(
            "ID Label NameStrRef ReqProp1 ReqProp1Val ReqProp2 ReqProp2Val\n\
             2 Longsword 238277 1 11 0 0\n\
             3 Dagger 238278 2 10 0 0\n\
             50 Generic 246384 0 0 0 0\n",
        );
        let items = read_base_items(&t);
        assert_eq!(items[&2].name_str_ref, 238277);
        assert_eq!(items[&2].req_props, [(1, 11), (0, 0)]);
        assert_eq!(items[&3].req_props, [(2, 10), (0, 0)]);
        assert_eq!(items[&50].req_props, [(0, 0), (0, 0)]);
    }

    /// `TS_Material` row 43 ("Weapon, All Metal") is Iron, Gray Iron, Steel, Veridium, Red Steel, Silverite, Dragonbone and
    /// then Dragonbone: materials 40, 41, 43, 42, 44, 45, 46, 46. Loghain (Slot_17, level 20) wields a longsword whose
    /// blueprint is Iron (40) and whose save holds 46: column `20 / 3` is the seventh, Dragonbone.
    #[test]
    fn a_levelled_weapon_takes_the_material_its_level_names() {
        let row_43 = [40, 41, 43, 42, 44, 45, 46, 46];
        let cell = |tier: usize| row_43[tier];
        assert_eq!(scaled_material(true, 20, cell), Some(46));
        // The other levels of the same row, and the revenant's (Slot_7, level 13: column 4, Red Steel)
        assert_eq!(scaled_material(true, 1, cell), Some(40));
        assert_eq!(scaled_material(true, 13, cell), Some(44));
        assert_eq!(scaled_material(true, 23, cell), Some(46));
        // A level of 24 or more is past the eighth column, a base item without a shown material is left alone
        assert_eq!(scaled_material(true, 24, cell), None);
        assert_eq!(scaled_material(false, 20, cell), None);
        // A cell of 0 (no such row) changes nothing
        assert_eq!(scaled_material(true, 20, |_| 0), None);
    }

    #[test]
    fn the_scaling_column_is_the_level_over_three_as_the_exe_divides() {
        assert_eq!(scaling_tier(0), Some(0));
        assert_eq!(scaling_tier(2), Some(0));
        assert_eq!(scaling_tier(3), Some(1));
        assert_eq!(scaling_tier(23), Some(7));
        assert_eq!(scaling_tier(24), None);
        // The unset target level (-1) divides to 0, as the exe's does; below -2 the column is negative
        assert_eq!(scaling_tier(-1), Some(0));
        assert_eq!(scaling_tier(-2), Some(0));
        assert_eq!(scaling_tier(-3), None);
    }

    #[test]
    fn item_properties_are_read_by_column_name() {
        let t = table(
            "ID Label Effect Int0 Float0 IPType ConditionScript\n\
             6074 CombatStamina 1012 30 0.25 1 ****\n\
             6010 RequiredMage 0 0 0.0 3 ip_restrict_omage\n",
        );
        let defs = read_item_properties(&t);
        let d = &defs[&6074];
        assert_eq!((d.effect, d.int0), (MODIFY_PROPERTY, 30));
        assert!((d.float0 - 0.25).abs() < 1e-6);
        // The restriction rows carry their type and script; "****" is no script
        assert_eq!((d.ip_type, d.condition_script.as_str()), (1, ""));
        assert_eq!(
            (defs[&6010].ip_type, defs[&6010].condition_script.as_str()),
            (3, "ip_restrict_omage")
        );
    }
}
