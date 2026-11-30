//! Creature instance record (fields of an ARE `CreatureList` element).
//!
//! Port of `Creature::loadProperties` in `src/engines/dragonage/creature.cpp`. The UTC
//! blueprint named by `TemplateResRef` is not merged in, and no models are chosen from the
//! appearance worksheets.

use aurora::gff3::Struct;
use aurora::locstring::LocString;
use aurora::Result;

use crate::object;

#[derive(Debug, Clone, PartialEq)]
pub struct Creature {
    pub tag: String,
    /// UTC blueprint resref.
    pub template_resref: String,
    /// `LocName`.
    pub name: LocString,
    /// `Description`.
    pub description: LocString,
    /// `DialogResRef`.
    pub dialog_resref: String,
    /// `Active`. Inactive creatures are static.
    pub active: bool,
    /// `IsSelectable`.
    pub is_selectable: bool,
    /// `Appearance`, the row in the appearances worksheet.
    pub appearance: Option<u32>,
    /// `Appearance Data`, if present.
    pub appearance_data: Option<AppearanceData>,
    /// `Equip_ItemList`.
    pub equipped: Vec<EquippedItem>,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub orientation: [f32; 4],
    pub script: Option<String>,
    /// `TeamId`, the instance's team. None if the element has no such field.
    pub team_id: Option<i64>,
    /// `Rank`, the instance's rank: it overrides the blueprint's (pass 421; the saves hold the instance's rank). None if
    /// the element has no such field.
    pub rank: Option<i64>,
    /// `WeaponsDrawn`: the instance starts with its weapons out (the object reader `0x6c06f0` stores it in the weapon-set
    /// record's byte +10). 787 of the install's 6332 area creature instances set it (pass 676).
    pub weapons_drawn: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceData {
    /// `Appearance_Type`. Overrides `Appearance` when present.
    pub appearance_type: Option<i64>,
    /// `Gender`.
    pub gender: Option<u32>,
    /// `HeadMorph`, a MOR resref. Empty if absent.
    pub head_morph: String,
    /// `PartList`: one `PartVariation` per element. `None` where the element has no value.
    pub part_variations: Vec<Option<u32>>,
    /// The head's model parts, chosen in character creation (see `chargen::head_of`). When not
    /// empty they replace the `HeadMorph` and the `PartList`. Not a field of the file.
    pub head_parts: Vec<String>,
    /// The tint files of the chosen head (`.tnt` resrefs). Not a field of the file.
    pub head_tints: Vec<String>,
    /// The nodes of the head's morph that set a texture or a material parameter (a face, eye, hair
    /// or lash node with its own textures and tint colours). Not a field of the file: the morph
    /// of a save's hero or a `HeadMorph` fills it.
    pub head_nodes: Vec<crate::morph::MorphTarget>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EquippedItem {
    /// The inventory slot, which is the element's struct ID.
    pub slot: u32,
    /// UTI blueprint resref.
    pub template_resref: String,
    pub stealable: bool,
    pub droppable: bool,
    /// The material of the live item. Blueprint entries take it from the UTI.
    pub material: Option<u32>,
    /// `SetNumber`, -1 if absent.
    pub set_number: i64,
}

impl Creature {
    /// Read one element of an ARE `CreatureList`.
    pub fn from_gff3(gff: &Struct<'_>) -> Result<Creature> {
        let appearance_data = if gff.has_field("Appearance Data") {
            Some(AppearanceData::from_gff3(&gff.strukt("Appearance Data")?)?)
        } else {
            None
        };

        let equipped = if gff.has_field("Equip_ItemList") {
            gff.list("Equip_ItemList")?
                .iter()
                .map(|item| EquippedItem::from_gff3(&item))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };

        Ok(Creature {
            tag: gff.get_string("Tag")?.unwrap_or_default(),
            template_resref: gff.get_string("TemplateResRef")?.unwrap_or_default(),
            name: object::locstring(gff, "LocName"),
            description: object::locstring(gff, "Description"),
            dialog_resref: gff.get_string("DialogResRef")?.unwrap_or_default(),
            active: gff.get_bool("Active")?.unwrap_or(false),
            is_selectable: gff.get_bool("IsSelectable")?.unwrap_or(false),
            appearance: gff.get_uint("Appearance")?.map(|v| v as u32),
            appearance_data,
            equipped,
            position: object::position(gff)?,
            orientation: object::orientation(gff)?,
            script: object::script(gff)?,
            team_id: gff.get_sint("TeamId")?,
            rank: gff.get_sint("Rank")?,
            weapons_drawn: gff.get_bool("WeaponsDrawn")?.unwrap_or(false),
        })
    }
}

impl AppearanceData {
    fn from_gff3(gff: &Struct<'_>) -> Result<AppearanceData> {
        let part_variations = if gff.has_field("PartList") {
            gff.list("PartList")?
                .iter()
                .map(|part| part.get_uint("PartVariation").map(|v| v.map(|v| v as u32)))
                .collect::<Result<Vec<_>>>()?
        } else {
            Vec::new()
        };

        Ok(AppearanceData {
            appearance_type: gff.get_sint("Appearance_Type")?,
            gender: gff.get_uint("Gender")?.map(|v| v as u32),
            head_morph: gff.get_string("HeadMorph")?.unwrap_or_default(),
            part_variations,
            head_parts: Vec::new(),
            head_tints: Vec::new(),
            head_nodes: Vec::new(),
        })
    }
}

impl EquippedItem {
    fn from_gff3(gff: &Struct<'_>) -> Result<EquippedItem> {
        Ok(EquippedItem {
            slot: gff.id(),
            template_resref: gff.get_string("TemplateResRef")?.unwrap_or_default(),
            stealable: gff.get_bool("Stealable")?.unwrap_or(false),
            droppable: gff.get_bool("Droppable")?.unwrap_or(false),
            material: None,
            set_number: gff.get_sint("SetNumber")?.unwrap_or(-1),
        })
    }
}

#[cfg(test)]
mod tests {
    use aurora::dao::index_dao_with_names;
    use aurora::filetype;
    use aurora::gff3::Gff3;

    use crate::rules::tables::Tables;

    /// Pass 662 sweep for the ranged rule of `0x6b6f60` (no slot-2 item, no projectile): which creature blueprints of the
    /// install wear a ranged main-hand weapon (a base item with `Range` > 0), and whether the same list wears a slot-2
    /// item. Prints the count per base item; the assertion is that the sweep found the bows.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_archers_carry_their_ammunition() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = index_dao_with_names(&game).expect("index the install");
        let tables = Tables::load(&rm);
        let utc = filetype::from_extension("utc").unwrap();
        let uti = filetype::from_extension("uti").unwrap();
        let base_of = |resref: &str| -> Option<i32> {
            let data = rm.get(resref, uti).ok()?;
            let gff = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTI ")).ok()?;
            Some(gff.top().get_sint("BaseItem").ok().flatten()? as i32)
        };
        let mut by_base = std::collections::BTreeMap::<String, (usize, usize, Vec<String>)>::new();
        for (name, _) in names.iter().filter(|(_, t)| *t == utc) {
            let Ok(data) = rm.get(name, utc) else {
                continue;
            };
            let Ok(gff) = Gff3::parse_expecting(&data, u32::from_be_bytes(*b"UTC ")) else {
                continue;
            };
            let Ok(creature) = super::Creature::from_gff3(&gff.top()) else {
                continue;
            };
            let bow = creature
                .equipped
                .iter()
                .filter(|item| item.slot == 0 && item.set_number <= 0)
                .filter_map(|item| tables.base_item(base_of(&item.template_resref)?))
                .find(|base| base.range > 0.0);
            let Some(bow) = bow else { continue };
            let ammo = creature
                .equipped
                .iter()
                .any(|item| item.slot == 2 && item.set_number <= 0);
            let entry = by_base.entry(bow.label.clone()).or_default();
            if ammo {
                entry.0 += 1;
            } else {
                entry.1 += 1;
                entry.2.push(name.to_string());
            }
        }
        for (label, (with, without, names)) in &by_base {
            println!(
                "{label}: {with} blueprints with a slot-2 item, {without} without {:?}",
                &names[..names.len().min(6)]
            );
        }
        assert!(!by_base.is_empty(), "the install has archers");
    }
}
