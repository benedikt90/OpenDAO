//! Item fields restored by saved object identity: ability (1011), damage (16225), stealable (16231), and infinite stock (16232).
//!
//! Measured on Slots 5 and 12 (pass 783): every item record carries both as a Uint8; stealable is 1 on a handful of
//! creature-carried items (10 and 18 records), infinite is 1 only on store lines (17 and 28). The port keeps them as the
//! item's `ItemStealable` and `InfiniteStock` variables: a load sets them on each restored item whose saved id is mapped
//! (`saved_ids`), the next save writes them on the item records it makes (matched by id and blueprint), and a creature
//! blueprint's `Stealable` entry sets the first (`World::make_gear`). The exe's reader is the item loader `0x758340`; no
//! game rule reads either flag in the port (`IsItemStealable` reads the variable, 1 when unset; DA:O has no pickpocket
//! screen), so the flags are carried, not acted on. GUESSED: the writers beside the reader (not traced).
//! Fresh item records also need the material, cost and properties that the original would save for the same item.

use crate::save_session::{
    int_of, ITEM_MATERIAL, ITEM_PROPERTY_IDS, ITEM_PROPERTY_POWERS, ITEM_SUBITEMS,
};
use crate::world::World;
use aurora::gff4::FieldType;
use aurora::gff4_write::{Record, Value};
use nwscript::ObjectId;

const ITEM_DAMAGED: u32 = 16225;
const ITEM_PLOT: u32 = 16250;
const ITEM_COST: u32 = 1001;
const ITEM_PROPERTY_EXTRA_A: u32 = 1015;
const ITEM_PROPERTY_EXTRA_B: u32 = 1018;
const ITEM_BASE_COST: u32 = 1021;
pub(crate) const ITEM_STEALABLE: u32 = 16231;
pub(crate) const ITEM_INFINITE: u32 = 16232;
/// The saved object id of an item record (label 23).
const OBJECT_ID: u32 = 23;

fn template_of(record: &Record) -> Option<&str> {
    match record.get(crate::save_session::ITEM_TEMPLATE) {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => match record.get(crate::das::label::TEMPLATERESREF) {
            Some(Value::String(s)) if !s.is_empty() => Some(s),
            _ => None,
        },
    }
}

impl World {
    /// The fields the save's item records hold, put on the restored items their ids map to. A record maps when the id is a
    /// saved one and the item it names has the record's blueprint.
    pub(crate) fn restore_item_fields(&mut self, tree: &Record) {
        use crate::save_session::ITEM_ABILITY;

        tree.visit_records(&mut |r| {
            let flag = |label| r.get(label).and_then(int_of).unwrap_or(0) as i32;
            let plot = r.get(ITEM_PLOT).and_then(int_of);
            let damaged = flag(ITEM_DAMAGED);
            let (stealable, infinite) = (flag(ITEM_STEALABLE), flag(ITEM_INFINITE));
            // Older Rust saves wrote zero for item abilities before they were
            // persisted. Treat zero as absent so the blueprint's ability survives;
            // the original's explicit empty ability is 200000 and remains authoritative.
            let ability = r
                .get(ITEM_ABILITY)
                .and_then(int_of)
                .map(|value| value as i32)
                .filter(|&value| value != 0);
            let sockets = match r.get(ITEM_SUBITEMS) {
                Some(Value::List(_, rows)) if !rows.is_empty() => Some(rows),
                _ => None,
            };
            if ability.is_none()
                && plot.is_none()
                && sockets.is_none()
                && damaged == 0
                && stealable == 0
                && infinite == 0
            {
                return;
            }
            let (Some(saved), Some(template)) = (r.get(OBJECT_ID).and_then(int_of), template_of(r))
            else {
                return;
            };
            let Some(&item) = self.saved_ids.get(&(saved as u32)) else {
                return;
            };
            if self.object(item).is_some_and(|o| {
                o.object_type == crate::world::object_type::ITEM
                    && o.resref.eq_ignore_ascii_case(template)
            }) {
                // A plot-list member is authoritative, including older files with a zero flag.
                // Other items can explicitly clear a blueprint's Plot flag at runtime.
                if let (Some(plot), Some(object)) = (plot, self.object_mut(item)) {
                    object.overrides.plot.get_or_insert(plot != 0);
                }
                // Backpack, carried and stowed items also have socket lists.
                // The active equipment has already been restored with its material and properties.
                if sockets.is_some()
                    && self
                        .rules
                        .items
                        .get(&item)
                        .is_some_and(|i| i.runes.is_empty())
                {
                    self.restore_socket_item(item, r);
                }
                if let Some(ability) = ability {
                    self.game.set_int(item, "ItemAbility", ability);
                }
                if damaged != 0 {
                    self.game.set_int(item, "ItemDamaged", damaged);
                }
                if stealable != 0 {
                    self.game.set_int(item, "ItemStealable", stealable);
                }
                if infinite != 0 {
                    self.game.set_int(item, "InfiniteStock", infinite);
                }
            }
        });
    }

    /// Persist live item properties after matching the merged record to its saved identity.
    pub(crate) fn write_item_flags(
        &self,
        root: &mut Record,
        write_ids: &std::collections::HashMap<u32, u32>,
    ) {
        // The completed tree has already been remapped to save IDs. Include newly
        // allocated IDs that collided with a retained object from an unloaded area.
        let live: std::collections::HashMap<_, _> = write_ids
            .iter()
            .map(|(&runtime, &saved)| (saved, ObjectId(runtime)))
            .collect();
        root.visit_records_mut(&mut |r| {
            let Some(id) = r.get(OBJECT_ID).and_then(int_of) else {
                return;
            };
            if r.get(crate::save_session::ITEM_DROPPABLE).is_none() {
                return;
            }
            let id = id as u32;
            let item = match live.get(&id) {
                Some(&item) => item,
                None if !write_ids.contains_key(&id) => ObjectId(id),
                None => return,
            };
            let Some(template) = template_of(r) else {
                return;
            };
            if !self.object(item).is_some_and(|o| {
                o.object_type == crate::world::object_type::ITEM
                    && o.resref.eq_ignore_ascii_case(template)
            }) {
                return;
            }
            use crate::save_session::{ITEM_ABILITY, NO_ITEM_PROPERTY};
            let plot = crate::script::funcs_query::is_plot_of(self, item);
            if plot || r.get(ITEM_PLOT).is_some() {
                r.set(ITEM_PLOT, Value::Uint8(u8::from(plot)));
            }
            let stored = r.get(ITEM_ABILITY).and_then(int_of);
            let desired = self
                .game
                .int_set(item, "ItemAbility")
                .unwrap_or_else(|| stored.map_or(NO_ITEM_PROPERTY, |value| value as i32));
            if stored != Some(i64::from(desired)) {
                let value = match r.get(ITEM_ABILITY) {
                    Some(Value::Sint32(_)) => Value::Sint32(desired),
                    _ => Value::Uint32(desired as u32),
                };
                r.set(ITEM_ABILITY, value);
            }
            if let (Some(info), Some(record)) =
                (self.creation.items.get(&item), self.rules.items.get(&item))
            {
                // New records lack the ITL1 fields carried forward from a loaded item.
                // The original writes the actual material, price and authored property rows.
                if r.get(ITEM_MATERIAL).is_none() {
                    r.set(ITEM_MATERIAL, Value::Sint32(record.material));
                }
                if r.get(ITEM_BASE_COST).is_none() {
                    r.set(ITEM_BASE_COST, Value::Sint32(info.cost));
                }
                if r.get(ITEM_PROPERTY_IDS).is_none() {
                    let props = record
                        .properties
                        .iter()
                        .filter(|p| {
                            p.property_id != 0
                                && (!p.all_attributes || p.int0 == crate::rules::tables::STRENGTH)
                        })
                        .map(|p| (Value::Sint32(p.property_id), Value::Sint32(p.power)))
                        .chain(
                            info.other_price_properties
                                .iter()
                                .map(|&(id, power)| (Value::Sint32(id), Value::Sint32(power))),
                        );
                    let (ids, powers): (Vec<_>, Vec<_>) = props.unzip();
                    if !ids.is_empty() {
                        // The stock ITL1 record has one -1 per authored property in these two lists.
                        let extras = vec![Value::Sint32(-1); ids.len()];
                        for (label, values) in [
                            (ITEM_PROPERTY_IDS, ids),
                            (ITEM_PROPERTY_POWERS, powers),
                            (ITEM_PROPERTY_EXTRA_A, extras.clone()),
                            (ITEM_PROPERTY_EXTRA_B, extras),
                        ] {
                            r.set(label, Value::List(FieldType::Sint32, values));
                        }
                    }
                }
                let has_runes = !record.runes.is_empty();
                // An equipped weapon moved to the backpack may have no old item record there.
                if info.runes_changed || (has_runes && r.get(ITEM_SUBITEMS).is_none()) {
                    let count = self.rune_slot_count(item);
                    let mut sockets = vec![Value::String(String::new()); count];
                    for (index, rune) in record.runes.iter().enumerate() {
                        let slot = record.rune_slots.get(index).copied().unwrap_or(index);
                        if let Some(socket) = sockets.get_mut(slot) {
                            *socket = Value::String(rune.clone());
                        }
                    }
                    r.set(ITEM_SUBITEMS, Value::List(FieldType::String, sockets));
                }
                // Original F5 recomputes the intrinsic cost on load. A socket
                // still grants its property after its live price contribution expires.
                if info.runes_changed || has_runes || r.get(ITEM_COST).is_none() {
                    let cost = self.item_cost(item);
                    if r.get(ITEM_COST).and_then(int_of) != Some(i64::from(cost)) {
                        let stored = match r.get(ITEM_COST) {
                            Some(Value::Uint32(_)) => Value::Uint32(cost as u32),
                            _ => Value::Sint32(cost),
                        };
                        r.set(ITEM_COST, stored);
                    }
                }
            }
            for (label, key) in [
                (ITEM_DAMAGED, "ItemDamaged"),
                (ITEM_STEALABLE, "ItemStealable"),
                (ITEM_INFINITE, "InfiniteStock"),
            ] {
                if let Some(value) = self.game.int_set(item, key) {
                    r.set(label, Value::Uint8(u8::from(value != 0)));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::items::{decode_properties, ItemPropertyDef};
    use crate::rules::tables::ATTRIBUTES;

    #[test]
    fn legacy_zero_ability_keeps_the_blueprint_but_explicit_values_override_it() {
        let mut world = crate::world::test_world();
        let item = world.new_item("gen_im_qck_health_101", "", 1, Default::default());
        world.game.set_int(item, "ItemAbility", 200010);
        world.saved_ids.insert(589, item);
        let mut row = Record::new();
        row.set(OBJECT_ID, Value::Sint32(589));
        row.set(
            crate::save_session::ITEM_TEMPLATE,
            Value::String("gen_im_qck_health_101".into()),
        );
        row.set(crate::save_session::ITEM_ABILITY, Value::Sint32(0));
        world.restore_item_fields(&row);
        assert_eq!(world.usable_item_ability(item), Some(200010));
        row.set(crate::save_session::ITEM_ABILITY, Value::Sint32(200000));
        world.restore_item_fields(&row);
        assert_eq!(world.usable_item_ability(item), None);
        row.set(crate::save_session::ITEM_ABILITY, Value::Sint32(200011));
        world.restore_item_fields(&row);
        assert_eq!(world.usable_item_ability(item), Some(200011));
    }

    #[test]
    fn a_new_reward_record_holds_the_items_material_and_properties() {
        let mut world = crate::world::test_world();
        let item = world.new_item("reward_helm", "", 1, Default::default());
        let rule = world.rules.items.get_mut(&item).unwrap();
        rule.material = 1;
        rule.properties = ATTRIBUTES
            .into_iter()
            .map(|int0| crate::rules::items::ItemProperty {
                property_id: 1000,
                power: 3,
                int0,
                all_attributes: true,
                ..Default::default()
            })
            .chain(decode_properties(
                &crate::det::HashMap::<i32, ItemPropertyDef>::default(),
                &[(1002, 1), (1005, 1)],
            ))
            .collect();
        world.creation.items.get_mut(&item).unwrap().cost = 3000;

        let mut row = Record::new();
        row.set(
            crate::save_session::ITEM_TEMPLATE,
            Value::String("reward_helm".into()),
        );
        row.set(crate::save_session::ITEM_DROPPABLE, Value::Uint8(1));
        row.set(OBJECT_ID, Value::Sint32(item.0 as i32));
        world.write_item_flags(&mut row, &Default::default());

        let numbers = |ids: &[i32]| {
            Some(Value::List(
                FieldType::Sint32,
                ids.iter().copied().map(Value::Sint32).collect(),
            ))
        };
        assert_eq!(row.get(ITEM_MATERIAL), Some(&Value::Sint32(1)));
        assert_eq!(row.get(ITEM_BASE_COST), Some(&Value::Sint32(3000)));
        assert_eq!(row.get(ITEM_COST), Some(&Value::Sint32(3000)));
        assert_eq!(
            row.get(ITEM_PROPERTY_IDS),
            numbers(&[1000, 1002, 1005]).as_ref()
        );
        assert_eq!(row.get(ITEM_PROPERTY_POWERS), numbers(&[3, 1, 1]).as_ref());
        assert_eq!(
            row.get(ITEM_PROPERTY_EXTRA_A),
            numbers(&[-1, -1, -1]).as_ref()
        );
        assert_eq!(
            row.get(ITEM_PROPERTY_EXTRA_B),
            numbers(&[-1, -1, -1]).as_ref()
        );
    }
}
