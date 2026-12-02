//! The models of a creature, and the animation it is posed with.
//!
//! Port of `Creature::load` and its `loadModels*` functions in `src/engines/dragonage/creature.cpp`:
//! - the body is the row's `ModelName` for `S`, `W` and `H`. A `P` row has the naked torso, gloves
//!   and boots instead. Each is replaced by the equipped item's model: the chest for the torso,
//!   then the gloves and the boots, which are left out under clothing (armour type 5) because the
//!   clothing covers them. A `P` row with its own `ModelName` keeps it as the torso, as in the C++;
//! - the helm is the equipped head item's model. Open helmets cover hair; full-face
//!   helmets keep only the eyes, as declared by the variation worksheet;
//! - the head is the part list of the creature's `HeadMorph` (a `.mor`), or else the parts of its
//!   `Head`, `Eyes`, `Hair` and `Beard` sheets with its `PartList` variations;
//! - the idle is the `pause` state of the row's animation tree (`ModelTree`, an ANB file), which
//!   names the ani to pose the skeleton with. Humanoid bodies, and the humanoid tree, use
//!   `cs_player.idle` as before.
//!
//! - the head's tints come from the `.tnt` files of the head morph. They are applied after the
//!   scene is built, by [`apply_head_tints`]: skin uses its mask and tint, HairAlpha materials
//!   keep the original packed texture and receive tint constants, and an eye is mixed towards its
//!   tint by the tint mask (see [`eye_texel`], the `eye0.psh` of the install).
//!
//! - the weapon in the main hand and the one in the off hand (a shield) are drawn at the attach
//!   node of their `WieldR` and `WieldL` column of the base item (`Weapon Parts`, `weaponparts`).
//!   The C++ draws no weapons for creatures, so this is not a port. See [`place_weapons`].
//!
//! Not done: sheathed weapons (the `WearR` and `WearL` nodes), head morph weights (the C++ does
//! not blend them either) and facial animation.

use dragonage::det::HashMap;
use std::ops::Range;

use aurora::filetype;
use aurora::gda::{Row, Table};
use aurora::gff3::Gff3;
use aurora::gff4::Gff4;
use aurora::resman::ResMan;
use dragonage::creature::Creature;
use dragonage::morph::{HeadMorph, MorphTarget};
use glam::{Mat4, Vec3};
use render::anim_dragonage::{transform_matrix, Skeleton};
use render::model_dragonage::MaterialData;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use viewer::assets::{load_skeleton, Placed, SceneBuilder};
use viewer::scene::{Influence, Scene, Texture, WATER_TEXTURE};

use crate::area_scene::Sheets;

/// Type id of the item blueprints (`UTI `), as a GFF3 file type.
const UTI_TYPE: u32 = u32::from_be_bytes(*b"UTI ");
/// Worksheet index of the appearances (`Appearances`, `APR_`), in `m2da_base`.
const WORKSHEET_APPEARANCES: u32 = 2;
/// Worksheet index of the base items (`Items`, `BITM_`), in `m2da_base`.
const WORKSHEET_ITEMS: u32 = 6;
/// Worksheet index of the naked variations (`Naked Variations`), in `m2da_base`.
const WORKSHEET_NAKED: u32 = 80;
/// Worksheet indexes of the body tints (`body_tints`) and the material types (`materialtypes`).
const WORKSHEET_BODY_TINTS: u32 = 88;
const WORKSHEET_MATERIAL_TYPES: u32 = 89;
/// Worksheet index of the weapon parts (`Weapon Parts`, `weaponparts`), in `m2da_base`. A row is
/// a hand or a back position, with the skeleton node it hangs from (`AttachNode`).
pub(crate) const WORKSHEET_WEAPON_PARTS: u32 = 91;
/// Naked rows of the naked worksheet: torso, gloves and boots.
const NAKED_TORSO: u32 = 0;
const NAKED_GLOVES: u32 = 1;
const NAKED_BOOTS: u32 = 2;
/// Inventory slots of the equip list (`InventorySlot` in `src/engines/dragonage/types.h`).
const SLOT_CHEST: u32 = 4;
const SLOT_HEAD: u32 = 5;
const SLOT_BOOTS: u32 = 6;
const SLOT_GLOVES: u32 = 7;
/// The main-hand and off-hand slots, which hold the weapons and the shields.
const SLOT_MAIN_HAND: u32 = 0;
const SLOT_OFF_HAND: u32 = 1;
/// The weapon set a creature draws: `SetNumber` -1 (none) or 0 is the first set. The second set
/// (1) is not drawn, as the creature wields its first.
pub(crate) const WEAPON_SET_FIRST: [i64; 2] = [-1, 0];
/// Armour type of clothing, which covers the hands and feet.
const ARMOR_CLOTHING: i64 = 5;
/// The part of a head morph that contains the eyes.
const HEAD_EYES_PART: usize = 1;
/// The part of a head morph that is the hair (`kHairPart`).
const HEAD_HAIR_PART: usize = 2;
/// The sheet columns of the head parts, in `PartList` order, with the `PartVariation` of each.
const SHEET_COLUMNS: [&str; 4] = [
    "Head_Worksheet",
    "Eyes_Worksheet",
    "Hair_Worksheet",
    "Beard_Worksheet",
];
/// The idle of a humanoid, from `cs_player.idle.ani`.
pub const HUMANOID_IDLE: &str = "cs_player.idle";
/// The animation tree every humanoid shares.
const HUMANOID_TREE: &str = "humanoid.anb";
/// The animation tree state that is a creature's idle.
const IDLE_STATE: &str = "pause";
// Labels of an ANB animation tree: its list of states, and a state's name and ani.
const ANB_STATES: u32 = 4021;
const ANB_STATE_NAME: u32 = 4024;
const ANB_STATE_ANI: u32 = 4025;

/// The models of one creature, and how to place them.
#[derive(Debug, Default, PartialEq)]
pub struct CreatureModels {
    /// Model resrefs, in the order of the C++ (body, equipment, head).
    pub names: Vec<String>,
    /// Multiplier on animated translations from `ModelScaleX/Y/Z` of the appearance row.
    pub scale: Vec3,
    /// Unscaled appearance height in world metres (CCCreature’s cached height).
    pub height: f32,
    /// The ani the models are posed with, if the creature has an idle. The ani's tracks name the
    /// bones they move, so a model whose skeleton lacks them keeps the bind pose for those.
    pub idle: Option<String>,
    /// The tints of the head, from the head morph's tint files. See [`apply_head_tints`].
    pub tints: Vec<HeadTint>,
    /// The tint of each worn armour or clothing model, by its index in `names`: the colours of the
    /// item's material (`materialtypes` `TintFile`). See [`apply_armour_tint`].
    pub armour: Vec<(usize, ArmourTint)>,
    /// The shape of the head's morph: its vertex streams and bone moves. See [`apply_head_shape`].
    pub shape: Option<HeadShape>,
    /// The weapon in the main hand, then the one in the off hand. See [`place_weapons`].
    pub weapons: Vec<Weapon>,
    /// The animation trees of the creature, see [`CreatureTrees`].
    pub trees: CreatureTrees,
}

/// The animation trees of a creature (resrefs, without `.anb`), in the order a combat state is
/// looked up: the weapon style's tree, then the creature's own combat tree, then its exploration
/// tree. The idle (`pause`) of the exploration tree is the peaceful stance; the same state in a
/// combat tree is the ready stance.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CreatureTrees {
    /// `MovementTree` of the appearance row: the locomotion tree whose `walkf` and `runf` states
    /// are the walk and the run (`movement` for a male humanoid, `movement_fem` for a female one).
    pub movement: Option<String>,
    /// `Anim_WalkSpeed` and `Anim_RunSpeed` of the appearance row, in metres a second: the speed
    /// the walk and run clips were made for. A creature's clip time advances by its distance over
    /// this speed (see the play view's `Gait`). 0 when the row has none.
    pub walk_speed: f32,
    pub run_speed: f32,
    /// The weapon style tree: `ow`, `ws`, `tw`, `dw`, `bow`, `cbow` or `staff`. None: unarmed.
    pub weapon: Option<String>,
    /// `CombatModelTree` of the appearance row (`combat_humanoid`).
    pub combat: Option<String>,
    /// `ModelTree` of the appearance row (`humanoid`).
    pub explore: Option<String>,
    /// `OverlayTree` of the appearance row (`humanoid_overlay`): layered poses such as the light
    /// hit reaction.
    pub overlay: Option<String>,
    /// Whether the creature can draw and sheathe a weapon (it has one that hangs somewhere).
    pub sheathes: bool,
    /// The FaceFX actor of its head (`humanmale`), from its model prefix: the face graph the blink
    /// takes its lid poses from (see `face::facefx_blink_clip`). None for a creature with no such head.
    pub face: Option<String>,
}

impl CreatureTrees {
    /// The trees in the order a state is looked up.
    pub fn lookup_order(&self) -> impl Iterator<Item = &str> {
        [&self.weapon, &self.combat, &self.explore, &self.overlay]
            .into_iter()
            .flatten()
            .map(String::as_str)
    }
}

/// The weapon style tree for the weapons a creature holds. The style comes from the base items:
/// a `WieldModel` names the tree itself (`Bow.anb`, `Cbow.anb`, `Staff.anb`); two-handed items
/// (`WeaponWield` 3) use `tw`; a one-handed main hand uses `ws` with a shield in the off hand,
/// `dw` with a second weapon, else `ow` (names read off the trees; the choice is inferred).
pub fn weapon_tree(weapons: &[Weapon]) -> Option<String> {
    let main = weapons.iter().find(|w| w.slot == SLOT_MAIN_HAND)?;
    if !main.tree.is_empty() {
        return Some(main.tree.trim_end_matches(".anb").to_ascii_lowercase());
    }
    if main.wield == 3 {
        return Some("tw".to_owned());
    }
    if main.wield != 2 {
        return None;
    }
    let off = weapons.iter().find(|w| w.slot == SLOT_OFF_HAND);
    Some(
        match off.map(|w| w.wield) {
            Some(4) => "ws",
            Some(2) => "dw",
            _ => "ow",
        }
        .to_owned(),
    )
}

/// A weapon or a shield held in one hand: its model, and the skeleton node it hangs from.
#[derive(Debug, Clone, PartialEq)]
pub struct Weapon {
    /// The model's resref, such as `w_lsw_ls01a` (the `_0` LOD is found by the model loader).
    pub model: String,
    /// The node of the creature's skeleton, such as `Prop01` (the right hand).
    pub node: String,
    /// The node the item hangs from when sheathed (`WearR` or `WearL` of the base item: the back
    /// or a hip), if it has one.
    pub wear_node: Option<String>,
    /// The hand slot the item is in (`SLOT_MAIN_HAND` or `SLOT_OFF_HAND`).
    pub slot: u32,
    /// The base item's `WeaponWield` (2 one-handed, 3 two-handed, 4 shield, 5 and 6 ranged) and
    /// the animation tree its `WieldModel` names (`Bow.anb`, `Staff.anb`), if it has one.
    pub wield: i64,
    pub tree: String,
    /// The colours of the item's material (`T3_WPN_IRN.tnt` for an iron weapon), which the weapon's
    /// tint mask takes (see [`takes_item_tint`]). `None` for an item with no tint file.
    pub tint: Option<ArmourTint>,
    /// The texture of the item's heraldry (`Heraldry` of the blueprint, `heraldry.gda`'s `HeraldryFile`), which
    /// `weapon1.psh` lays over the diffuse (see [`apply_heraldry`]). `None` for an item with none.
    pub heraldry: Option<String>,
}

/// The part of the head a tint colours. The class is found from the draw's material name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TintClass {
    Skin,
    Eyes,
    Hair,
}

/// A tint: the colours of one class of the head, from a `.tnt` file. `colours[i]` is the colour
/// at label `TNT_COLOUR_LABEL + i` (see the slot constants below).
#[derive(Debug, Clone, PartialEq)]
pub struct HeadTint {
    pub class: TintClass,
    pub colours: [[f32; 3]; TNT_COLOURS],
    /// The diffuse texture the head's morph gives this part (`mml_tDiffuse` of its node), which
    /// replaces the model's own (a face texture per character, an eye with its colour in it).
    pub diffuse: Option<String>,
    /// The normal map the morph gives this part (`mml_tNormalMap`).
    pub normal: Option<String>,
    /// What else a face node sets for `face0.psh`: the age map, the tattoo, the facial hair. Only the
    /// skin of a head with a morph has it.
    pub face: Option<Box<FaceParams>>,
}

/// The material parameters of a morph's `FaceM1` that `face0.psh` reads beyond the tint colours:
/// the age blend, the tattoo and the facial hair (pass 293).
#[derive(Debug, Clone, PartialEq)]
pub struct FaceParams {
    /// The age diffuse map the face blends towards (`mml_tAgeDiffuseMap`).
    pub age_diffuse: Option<String>,
    /// The tattoo mask (`mml_tTattooMask`).
    pub tattoo_mask: Option<String>,
    /// `mml_vTattooParameters`: the weights of the mask's four channels, then each channel's colour.
    pub tattoo: [[f32; 4]; 5],
    /// `g_vFacialHairColour`.
    pub hair_colour: [f32; 3],
    /// `g_vFacialHairWeights`: the stubble mask's channel weights for the upper and the lower face.
    pub hair_weights: [[f32; 4]; 2],
    /// `mml_fAgeBlendWeight`: the age blend's weights of the emotion masks (rows 0 and 1) and its constant
    /// (the `w` of row 2).
    pub age: [[f32; 4]; 6],
    /// The age normal map the face blends towards (`mml_tAgeNormalMap`).
    pub age_normal: Option<String>,
    /// `mml_fEmotionsMapWeight`: the weights of the two emotion masks for the emotions normal map.
    pub emotion_weights: [[f32; 4]; 2],
}

/// The slots of a `.tnt`'s colours, named as the C++ names the labels (`gff4fields.h`,
/// `kGFF4TintMask*`).
const TNT_DIFFUSE_R: usize = 0;
const TNT_DIFFUSE_G: usize = 1;
const TNT_DIFFUSE_B: usize = 2;
const TNT_DIFFUSE_A: usize = 6;
const TNT_DIFFUSE_OPACITY: usize = 8;
/// How many colours a `.tnt` has (labels 14000 to 14009).
const TNT_COLOURS: usize = 10;

impl TintClass {
    /// The class of a `.tnt` file, by the name of the file. `t1_skn_004`, `t3_eye_hzl` and
    /// `t3_har_dbl` are the skin, eye and hair tints of a head morph.
    fn of_file(name: &str) -> Option<TintClass> {
        let name = name.to_ascii_lowercase();
        if name.contains("skn") {
            Some(TintClass::Skin)
        } else if name.contains("eye") {
            Some(TintClass::Eyes)
        } else if name.contains("har") {
            Some(TintClass::Hair)
        } else {
            None
        }
    }

    /// Whether a morph's own diffuse and normal textures replace the model's on a draw of this
    /// material: the face (the head's `hed` material) and the eye, not the body's skin or the hair.
    fn takes_texture(self, material: &str) -> bool {
        let material = material.to_ascii_lowercase();
        match self {
            TintClass::Skin => material.contains("hed"),
            TintClass::Eyes => material.contains("eye"),
            TintClass::Hair => false,
        }
    }

    /// Whether a material of this class draws the part: its name has the class's word.
    fn matches(self, material: &str) -> bool {
        let material = material.to_ascii_lowercase();
        match self {
            // The shared bald scalp (`PN_HAR_BLD`) uses Face.mat and its own skin tint mask,
            // despite the `har` name. It is skin, not the packed-strand hair material.
            TintClass::Skin => ["hed", "bas", "ulm", "har_bld"]
                .iter()
                .any(|word| material.contains(word)),
            TintClass::Eyes => material.contains("eye"),
            // A beard is a hair material too (`PM_BRD_ALL`, a HairAlpha with the lilac `um_brd`
            // cards), so it takes the hair tint as well.
            TintClass::Hair => {
                !material.contains("har_bld") && (material.contains("har") || material.contains("brd"))
            },
        }
    }
}

/// The label of the first colour of a `.tnt` file. The colours follow at consecutive labels.
const TNT_COLOUR_LABEL: u32 = 14000;

/// The tint mask of a material (`mml_tTintMask`), the texture the eye shader reads.
const TINT_MASK_SLOT: &str = "mml_tTintMask";

/// The models of `creature` from its appearance row, or `None` if it has no appearance.
pub fn creature_models(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    creature: &Creature,
    decapitated: bool,
) -> Option<CreatureModels> {
    let data = creature.appearance_data.as_ref();
    let id = data
        .and_then(|d| d.appearance_type)
        .or(creature.appearance.map(i64::from))?;
    let appearances = sheets.by_id(WORKSHEET_APPEARANCES)?;
    let row = appearances.find_row("ID", &id.to_string())?;

    // The gender selects the letter of the model prefix, unless the row overrides it. The
    // default gender is 1 (male), as in the C++.
    let gender = data.and_then(|d| d.gender).unwrap_or(1);
    let gender_char = if row.is_empty("ModelGenderOverride") {
        ["N", "M", "F", "N"][gender.min(3) as usize].to_owned()
    } else {
        row.string("ModelGenderOverride").to_owned()
    };
    let prefix = format!("{}{gender_char}", row.string("ModelRace"));

    let model_type = row.string("ModelType");
    let humanoid_body = matches!(model_type, "H" | "P");
    let body = row.string("ModelName");
    let mut names = Vec::new();
    match model_type {
        "S" | "W" | "H" => names.push(body.to_owned()),
        "P" => {
            let (torso, armor) = if !body.is_empty() && model_exists(rm, body) {
                (Some(body.to_owned()), 0)
            } else {
                let chest = equipped_model(rm, sheets, creature, &prefix, SLOT_CHEST);
                let torso = match chest.name {
                    Some(name) if model_exists(rm, &name) => Some(name),
                    _ => naked_part(sheets, &prefix, NAKED_TORSO),
                };
                (torso, chest.armor)
            };
            names.extend(torso);
            if armor != ARMOR_CLOTHING {
                let gloves = equipped_model(rm, sheets, creature, &prefix, SLOT_GLOVES);
                names.extend(match gloves.name {
                    Some(name) if model_exists(rm, &name) => Some(name),
                    _ => naked_part(sheets, &prefix, NAKED_GLOVES),
                });
                let boots = equipped_model(rm, sheets, creature, &prefix, SLOT_BOOTS);
                names.extend(match boots.name {
                    Some(name) if model_exists(rm, &name) => Some(name),
                    _ => naked_part(sheets, &prefix, NAKED_BOOTS),
                });
            }
        }
        _ => return None,
    }

    let headgear = equipped_model(rm, sheets, creature, &prefix, SLOT_HEAD);
    let helm = headgear.name.filter(|name| model_exists(rm, name));
    // A decapitated creature (appearance flag 16325) draws no head, hair, beard or helm. GUESSED: the exe's mechanism is
    // unread (no string names it; the gore is the `mml_tGoreMap` / `mml_fGoreThreshold` material pair), and the install
    // ships no stump model, so the neck is left open.
    let helm = helm.filter(|_| !decapitated);
    let mut tints = Vec::new();
    let mut shape = None;
    let mut weapons = Vec::new();
    if humanoid_body {
        names.extend(helm.clone());
        if !decapitated {
            let coverage = match (&helm, headgear.full_face) {
                (None, _) => HeadgearCoverage::None,
                (Some(_), false) => HeadgearCoverage::Partial,
                (Some(_), true) => HeadgearCoverage::FullFace,
            };
            let (head, head_tints, head_shape) =
                head_parts(rm, sheets, &row, &prefix, creature, coverage);
            names.extend(head);
            tints = head_tints;
            shape = head_shape;
        }
        weapons.extend(held_weapon(rm, sheets, creature, SLOT_MAIN_HAND, "WieldR"));
        weapons.extend(held_weapon(rm, sheets, creature, SLOT_OFF_HAND, "WieldL"));
        // Arrows and bolts name a quiver at WearL (Prop06), independently of weapon draw state.
        weapons.extend(held_weapon(rm, sheets, creature, 2, "WearL"));
    }
    // The female humanoids walk and run with `movement_fem` (its `walkf` and `runf` are the female
    // clips, `fh_m.*`); the choice by gender is inferred from the tree names, not from the engine.
    let movement = tree_name(&row, "MovementTree").map(|tree| {
        if gender == 2 && tree == "movement" {
            "movement_fem".to_owned()
        } else {
            tree
        }
    });
    let speed = |column: &str| {
        if row.is_empty(column) {
            0.0
        } else {
            row.float(column)
        }
    };
    let trees = CreatureTrees {
        movement,
        walk_speed: speed("Anim_WalkSpeed"),
        run_speed: speed("Anim_RunSpeed"),
        weapon: weapon_tree(&weapons),
        combat: tree_name(&row, "CombatModelTree"),
        explore: tree_name(&row, "ModelTree").or_else(|| Some("humanoid".to_owned())),
        overlay: tree_name(&row, "OverlayTree"),
        sheathes: weapons.iter().any(|w| w.wear_node.is_some()),
        face: humanoid_body
            .then(|| crate::face::actor_of_prefix(&prefix))
            .flatten()
            .map(str::to_owned),
    };

    let axis = |column: &str| {
        if row.is_empty(column) {
            1.0
        } else {
            row.float(column)
        }
    };
    let scale = Vec3::new(
        axis("ModelScaleX"),
        axis("ModelScaleY"),
        axis("ModelScaleZ"),
    );
    names.retain(|name| !name.is_empty());
    let armour = armour_tints(rm, sheets, creature, &prefix, &names, humanoid_body);
    if model_log_on() {
        let worn: Vec<String> = creature
            .equipped
            .iter()
            .map(|item| {
                let part = item_part(rm, sheets, &item.template_resref, &prefix);
                format!("{}:{}:{part:?}", item.slot, item.template_resref)
            })
            .collect();
        let held: Vec<&str> = weapons.iter().map(|w| w.model.as_str()).collect();
        println!(
            "[model] {} row {id} scale {scale:?} prefix {prefix} type {model_type} names {names:?} helm {helm:?} morph {:?} parts {:?} weapons {held:?} worn {worn:?}",
            creature.tag,
            data.map(|d| d.head_morph.as_str()).unwrap_or_default(),
            data.map(|d| d.head_parts.as_slice()).unwrap_or_default(),
        );
        for (index, tint) in &armour {
            println!(
                "[model] {} armour tint {} on {}",
                creature.tag, tint.file, names[*index]
            );
        }
    }
    let height_column = if gender == 2 { "Height_F" } else { "Height" };
    let height = if row.is_empty(height_column) {
        1.8
    } else {
        row.float(height_column)
    };
    Some(CreatureModels {
        height,
        names,
        scale,
        idle: idle_ani(rm, &row, humanoid_body),
        tints,
        armour,
        shape,
        weapons,
        trees,
    })
}

/// Whether the model census is on (`DAO_MODEL_LOG`): each creature's race prefix, its body and head
/// parts, its helm and weapons, and every worn item with the part it gives, is printed as a
/// `[model]` line. Read once.
pub fn model_log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DAO_MODEL_LOG").is_some())
}

/// The tree a row column names, without its extension.
fn tree_name(row: &Row<'_>, column: &str) -> Option<String> {
    let name = row.string(column);
    (!name.is_empty() && name != "****").then(|| {
        name.trim_end_matches(".anb")
            .trim_end_matches(".ANB")
            .to_owned()
    })
}

/// The weapon held in `slot` (the main hand or the off hand): the first item of the first weapon
/// set whose model is in the install. `wield` is the base item column of the hand (`WieldR` or
/// `WieldL`), which names the attach node.
fn held_weapon(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    creature: &Creature,
    slot: u32,
    wield: &str,
) -> Option<Weapon> {
    creature
        .equipped
        .iter()
        .filter(|item| item.slot == slot && WEAPON_SET_FIRST.contains(&item.set_number))
        .find_map(|item| {
            weapon_of_item(rm, sheets, &item.template_resref, wield, slot, item.material)
        })
}

/// The weapon of the item blueprint `resref`, held at the hand column `wield` of its base item.
/// `None` if the item has no node for that hand, or its model is not in the install.
fn weapon_of_item(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    resref: &str,
    wield: &str,
    slot: u32,
    material: Option<u32>,
) -> Option<Weapon> {
    let uti = filetype::from_extension("uti")?;
    let data = rm.get(resref, uti).ok()?;
    let gff = Gff3::parse_expecting(&data, UTI_TYPE).ok()?;
    let top = gff.top();
    let base_item = top.get_sint("BaseItem").ok()?.unwrap_or(-1);
    let variation = top.get_uint("ModelVariation").ok()?.unwrap_or(0xFFFF_FFFF);

    let items = sheets.by_id(WORKSHEET_ITEMS)?;
    let base = items.find_row("ID", &base_item.to_string())?;
    let parts = sheets.by_id(WORKSHEET_WEAPON_PARTS)?;
    let node = attach_node_of(&parts, base.int(wield))?;

    let sheet_id = base.int("Variation_Worksheet");
    if sheet_id <= 0 {
        return None;
    }
    let sheet = sheets.by_id(sheet_id as u32)?;
    let part = sheet.find_row("ID", &variation.to_string())?;
    let model = weapon_model_name(&part)?;
    // Sheathed, the item hangs from the node of the same hand's `Wear` column
    let wear = if wield == "WieldL" { "WearL" } else { "WearR" };
    let wear_node = attach_node_of(&parts, base.int(wear)).filter(|n| *n != node);
    let tree = base.string("WieldModel");
    let tree = if tree == "****" || tree.parse::<f32>().is_ok() {
        String::new()
    } else {
        tree.to_owned()
    };
    let body_tint = top.get_uint("BodyTint").ok()?.unwrap_or(0);
    let material = material.map(u64::from).unwrap_or(top.get_uint("Material").ok()?.unwrap_or(0));
    let tint_override = top.get_uint("TintOverride").ok()?.unwrap_or(0);
    let tint = tint_file_of(sheets, tint_override, body_tint, material)
        .and_then(|file| armour_tint(rm, &file));
    let heraldry = top
        .get_uint("Heraldry")
        .ok()
        .flatten()
        .and_then(|id| heraldry_file(rm, id));
    model_exists(rm, &model).then_some(Weapon {
        model,
        node,
        wear_node,
        slot,
        wield: base.int("WeaponWield") as i64,
        tree,
        tint,
        heraldry,
    })
}

/// The texture of heraldry row `id` (`heraldry.gda`'s `HeraldryFile`, without its extension). Row 0 is no heraldry.
fn heraldry_file(rm: &ResMan, id: u64) -> Option<String> {
    if id == 0 {
        return None;
    }
    let gda = filetype::from_extension("gda")?;
    let table = Table::from_gda(&rm.get("heraldry", gda).ok()?).ok()?;
    let row = table.find_row("ID", &id.to_string())?;
    if row.is_empty("HeraldryFile") {
        return None;
    }
    let file = row.string("HeraldryFile");
    Some(file.strip_suffix(".dds").unwrap_or(file).to_owned())
}

/// The skeleton node of the weapon part row `id` (its `AttachNode`, such as `Prop01`). `None` for
/// the rows with no node, which are the unused and the cut ones.
pub(crate) fn attach_node_of(parts: &Table, id: i32) -> Option<String> {
    let row = parts.find_row("ID", &id.to_string())?;
    (!row.is_empty("AttachNode")).then(|| row.string("AttachNode").to_owned())
}

/// The model of a weapon variation row: `w_<ModelType>_<ModelSubType><ModelVariation>`, in lower
/// case, as the install names its weapon and shield models (`w_lsw_ls01a_0.mmh`).
fn weapon_model_name(part: &Row<'_>) -> Option<String> {
    if part.is_empty("ModelType") || part.is_empty("ModelSubType") {
        return None;
    }
    let name = format!(
        "w_{}_{}{}",
        part.string("ModelType"),
        part.string("ModelSubType"),
        part.string("ModelVariation")
    );
    Some(name.to_ascii_lowercase())
}

/// Whether the model `name` has an MMH, or a LOD variant of it does (see `viewer::assets::model_variant`).
fn model_exists(rm: &ResMan, name: &str) -> bool {
    viewer::assets::model_variant(rm, name).is_some()
}

/// The model of the item equipped in `slot` (`Creature::findEquipModel`), and the armour type of
/// the item's base item. The model is that of the first item whose variation resolves; its
/// existence is for the caller to check, as in the C++.
#[derive(Debug, Default)]
struct ItemPart {
    name: Option<String>,
    armor: i64,
    full_face: bool,
}

fn equipped_model(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    creature: &Creature,
    prefix: &str,
    slot: u32,
) -> ItemPart {
    let mut result = ItemPart::default();
    for item in creature.equipped.iter().filter(|item| item.slot == slot) {
        let Some(part) = item_part(rm, sheets, &item.template_resref, prefix) else {
            continue;
        };
        result = part;
        if result.name.is_some() {
            break;
        }
    }
    result
}

/// The armour type and model variation of the item blueprint `resref`. `None` if the
/// blueprint or its base item cannot be read.
fn item_part(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    resref: &str,
    prefix: &str,
) -> Option<ItemPart> {
    let uti = filetype::from_extension("uti")?;
    let data = rm.get(resref, uti).ok()?;
    let gff = Gff3::parse_expecting(&data, UTI_TYPE).ok()?;
    let top = gff.top();
    let base_item = top.get_sint("BaseItem").ok()?.unwrap_or(-1);
    let variation = top.get_uint("ModelVariation").ok()?.unwrap_or(0xFFFF_FFFF);

    let items = sheets.by_id(WORKSHEET_ITEMS)?;
    let base = items.find_row("ID", &base_item.to_string())?;
    let armor = base.int("ArmorType") as i64;
    let sheet_id = base.int("Variation_Worksheet");
    let part = (sheet_id > 0)
        .then(|| sheets.by_id(sheet_id as u32))
        .flatten()
        .and_then(|sheet| {
            let row = sheet.find_row("ID", &variation.to_string())?;
            Some((part_name(prefix, &row), row.int("FullFace") != 0))
        });
    let (name, full_face) = part.unwrap_or_default();
    Some(ItemPart { name, armor, full_face })
}

/// The naked part `index` of the naked worksheet, with the creature's prefix.
fn naked_part(sheets: &mut Sheets<'_>, prefix: &str, index: u32) -> Option<String> {
    let naked = sheets.by_id(WORKSHEET_NAKED)?;
    part_name(prefix, &naked.row(index as usize)?)
}

#[derive(Clone, Copy)]
enum HeadgearCoverage {
    None,
    Partial,
    FullFace,
}

impl HeadgearCoverage {
    fn allows(self, part: usize) -> bool {
        match self {
            Self::None => true,
            Self::Partial => part != HEAD_HAIR_PART,
            Self::FullFace => part == HEAD_EYES_PART,
        }
    }
}

/// The head parts of a humanoid, without the hair under a helm, and the tints of the head. A
/// `HeadMorph` gives the part list of its `.mor` and its tints; without one, or if it does not
/// parse, the parts come from the sheets the row names, with the creature's variation of each.
fn head_parts(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    row: &Row<'_>,
    prefix: &str,
    creature: &Creature,
    coverage: HeadgearCoverage,
) -> (Vec<String>, Vec<HeadTint>, Option<HeadShape>) {
    let Some(data) = creature.appearance_data.as_ref() else {
        return (Vec::new(), Vec::new(), None);
    };
    if !data.head_parts.is_empty() {
        let parts = data
            .head_parts
            .iter()
            .enumerate()
            .filter(|&(index, part)| !part.is_empty() && coverage.allows(index))
            .map(|(_, part)| part.clone())
            .collect();
        let mut tints = node_tints(&data.head_nodes);
        tints.extend(head_tints(rm, &data.head_tints));
        return (parts, tints, HeadShape::of_nodes(&data.head_nodes));
    }
    if let Some(morph) = morph(rm, &data.head_morph) {
        let mut tints = node_tints(&morph.styled_nodes());
        tints.extend(head_tints(rm, &morph.tint_files));
        let parts = morph
            .parts
            .into_iter()
            .enumerate()
            .filter(|&(index, ref part)| !part.is_empty() && coverage.allows(index))
            .map(|(_, part)| part)
            .collect();
        return (parts, tints, HeadShape::of_nodes(&morph.nodes));
    }

    let mut names = Vec::new();
    for (i, column) in SHEET_COLUMNS.iter().enumerate() {
        let sheet_id = row.int(*column);
        if sheet_id <= 0 || !coverage.allows(i) {
            continue;
        }
        let Some(Some(variation)) = data.part_variations.get(i).copied() else {
            continue;
        };
        let Some(sheet) = sheets.by_id(sheet_id as u32) else {
            continue;
        };
        if let Some(part) = sheet.find_row("ID", &variation.to_string()) {
            names.extend(part_name(prefix, &part));
        }
    }
    // ponytail: no tint here; HairColor/SkinTint index hair_tints/skin_tints.gda, whose rows are test tints (0 is none)
    (names, Vec::new(), None)
}

/// Head morph `name` (a `.mor` resref, with or without its extension), if it names one and it
/// parses.
fn morph(rm: &ResMan, name: &str) -> Option<HeadMorph> {
    if name.is_empty() {
        return None;
    }
    let mor = filetype::from_extension("mor")?;
    let name = name.strip_suffix(".mor").unwrap_or(name);
    let bytes = rm.get(name, mor).ok()?;
    HeadMorph::parse(&bytes).ok()
}

/// The ten colours of a `.tnt` (`t1_skn_003`), or `None` when it does not read.
fn tnt_colours(rm: &ResMan, file: &str) -> Option<[[f32; 3]; TNT_COLOURS]> {
    let tnt = filetype::from_extension("tnt")?;
    let name = file.strip_suffix(".tnt").unwrap_or(file);
    let gff = Gff4::parse(rm.get(name, tnt).ok()?).ok()?;
    let mut colours = [[1.0; 3]; TNT_COLOURS];
    for (i, colour) in colours.iter_mut().enumerate() {
        let value = gff
            .top_level()
            .get_vector4(TNT_COLOUR_LABEL + i as u32)
            .ok()??;
        *colour = [value[0], value[1], value[2]];
    }
    Some(colours)
}

/// The tints of a head morph: the colours of each `.tnt` it names, for its class. A tint file
/// that does not read or has no colour at one of its labels is left out. Pass 732: after the twelve of a
/// preset the creator's tattoo (a mask resref and `<tint>#<intensity>`) and make-up tints follow
/// (`chargen::head_of`); they fold into the skin's tint ([`fold_makeup`]).
fn head_tints(rm: &ResMan, files: &[String]) -> Vec<HeadTint> {
    let mut tints: Vec<HeadTint> = files
        .iter()
        .filter_map(|file| {
            let class = TintClass::of_file(file)?;
            Some(HeadTint {
                class,
                colours: tnt_colours(rm, file)?,
                diffuse: None,
                normal: None,
                face: None,
            })
        })
        .collect();
    let extras = files
        .get(dragonage::chargen::TINT_EXTRA..)
        .unwrap_or_default();
    if let Some(skin) = tints.iter_mut().find(|t| t.class == TintClass::Skin) {
        fold_makeup(rm, extras, skin);
    }
    tints
}

/// The creator's tattoo and make-up files (see [`head_tints`]) laid on a skin tint. A make-up `.tnt` carries one colour
/// and its opacity in the channel of the face's tint mask it paints (lips R, eye shadow G, blush B, read from the opacity
/// row), so it replaces that channel's colours and opacity. A tattoo is a mask (`mml_tTattooMask`, the face's tattoo
/// layer) and a colour tint whose first three colours tint the mask's channels; its intensity (0 to 2) scales the weights.
fn fold_makeup(rm: &ResMan, extras: &[String], skin: &mut HeadTint) {
    let mut at = 0;
    while at < extras.len() {
        let name = extras[at].as_str();
        if let Some((tint, level)) = extras.get(at + 1).and_then(|n| n.split_once('#')) {
            // a mask resref, then its colour tint
            if let Some(colours) = tnt_colours(rm, tint) {
                let weight = (level.parse::<f32>().unwrap_or(2.0) + 1.0) / 3.0;
                let w = colours[TNT_DIFFUSE_OPACITY];
                let row = |c: [f32; 3]| [c[0], c[1], c[2], 1.0];
                let mut face = skin.face.take().map_or_else(blank_face, |f| *f);
                face.tattoo_mask = Some(name.to_owned());
                face.tattoo = [
                    [w[0] * weight, w[1] * weight, w[2] * weight, weight],
                    row(colours[0]),
                    row(colours[1]),
                    row(colours[2]),
                    row(colours[0]),
                ];
                skin.face = Some(Box::new(face));
            }
            at += 2;
            continue;
        }
        at += 1;
        let Some(colours) = tnt_colours(rm, name) else {
            continue;
        };
        let opacity = colours[TNT_DIFFUSE_OPACITY];
        let Some(channel) = (0..3).max_by(|&a, &b| opacity[a].total_cmp(&opacity[b])) else {
            continue;
        };
        for slot in [channel, channel + 3] {
            skin.colours[slot] = colours[slot];
        }
        for row in [TNT_DIFFUSE_OPACITY, TNT_DIFFUSE_OPACITY + 1] {
            skin.colours[row][channel] = colours[row][channel];
        }
    }
}

/// A face with no age map, tattoo or facial hair.
fn blank_face() -> FaceParams {
    FaceParams {
        age_diffuse: None,
        tattoo_mask: None,
        tattoo: [[0.0; 4]; 5],
        hair_colour: [0.0; 3],
        hair_weights: [[0.0; 4]; 2],
        age: [[0.0; 4]; 6],
        age_normal: None,
        emotion_weights: [[0.0; 4]; 2],
    }
}

/// The tints a head morph's nodes set (`FaceM1`, `EyesM1`, `HairM1`): the colours of the node's
/// `mml_vTintMaskColours`, which the shader reads in its register order (the diffuse and specular
/// opacity, then each channel's diffuse and specular colour, interleaved: R, G, B, then the skin's
/// A). They are the colours of the `.tnt` files the head names, put on the material by the
/// character's own data, and the textures the node sets with them.
pub fn node_tints(nodes: &[MorphTarget]) -> Vec<HeadTint> {
    let mut out: Vec<HeadTint> = Vec::new();
    for node in nodes {
        let name = node.name.to_ascii_lowercase();
        let class = if name.starts_with("face") {
            TintClass::Skin
        } else if name.starts_with("eyes") {
            TintClass::Eyes
        } else if name.starts_with("hair") {
            TintClass::Hair
        } else {
            continue;
        };
        if out.iter().any(|t| t.class == class) {
            continue;
        }
        let Some(array) = node.parameter("mml_vTintMaskColours") else {
            continue;
        };
        let at = |i: usize| array.get(i).map_or([1.0; 3], |c| [c[0], c[1], c[2]]);
        // The register order of the shader: opacities, then DiffuseR, SpecularR, DiffuseG, ...
        let mut colours = [[1.0; 3]; TNT_COLOURS];
        colours[TNT_DIFFUSE_R] = at(2);
        colours[TNT_DIFFUSE_G] = at(4);
        colours[TNT_DIFFUSE_B] = at(6);
        colours[TNT_DIFFUSE_R + 3] = at(3);
        colours[TNT_DIFFUSE_G + 3] = at(5);
        colours[TNT_DIFFUSE_B + 3] = at(7);
        colours[TNT_DIFFUSE_A] = at(8);
        colours[TNT_DIFFUSE_A + 1] = at(9);
        colours[TNT_DIFFUSE_OPACITY] = at(0);
        colours[TNT_DIFFUSE_OPACITY + 1] = at(1);
        out.push(HeadTint {
            class,
            colours,
            diffuse: node.texture("mml_tDiffuse").map(str::to_owned),
            normal: node.texture("mml_tNormalMap").map(str::to_owned),
            face: (class == TintClass::Skin).then(|| Box::new(face_params(node))),
        });
    }
    out
}

/// The face parameters of a morph's `FaceM1` node (see [`FaceParams`]). What the node lacks is
/// off: no age map, no tattoo, no facial hair.
fn face_params(node: &MorphTarget) -> FaceParams {
    let rows = |name: &str, count: usize| -> Vec<[f32; 4]> {
        let mut rows = vec![[0.0; 4]; count];
        for (row, value) in rows.iter_mut().zip(node.parameter(name).unwrap_or(&[])) {
            *row = *value;
        }
        rows
    };
    let tattoo = rows("mml_vTattooParameters", 5);
    let hair_weights = rows("g_vFacialHairWeights", 2);
    let age = rows("mml_fAgeBlendWeight", 6);
    let hair = node
        .parameter("g_vFacialHairColour")
        .and_then(|v| v.first())
        .map_or([0.0; 3], |c| [c[0], c[1], c[2]]);
    FaceParams {
        age_diffuse: node.texture("mml_tAgeDiffuseMap").map(str::to_owned),
        tattoo_mask: node.texture("mml_tTattooMask").map(str::to_owned),
        tattoo: tattoo.try_into().unwrap_or([[0.0; 4]; 5]),
        hair_colour: hair,
        hair_weights: hair_weights.try_into().unwrap_or([[0.0; 4]; 2]),
        age: age.try_into().unwrap_or([[0.0; 4]; 6]),
        age_normal: node.texture("mml_tAgeNormalMap").map(str::to_owned),
        emotion_weights: rows("mml_fEmotionsMapWeight", 2)
            .try_into()
            .unwrap_or([[0.0; 4]; 2]),
    }
}

/// The shape a head morph gives the head: the vertices of the face and the eyes as the morph puts
/// them, and the offsets of the face bones it moves. A mesh reshaped to moved bones needs the
/// skeleton's inverse binds to follow the bones (pass 293, [`apply_head_shape`]).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HeadShape {
    /// Bone offsets by node name (`eye_Left`, `jawBone`): added to the bind translation.
    pub offsets: Vec<(String, [f32; 3])>,
    /// `FaceM1`: one position for each vertex of the head mesh.
    pub face: Vec<[f32; 3]>,
    /// `EyesM1`: one position for each vertex of the eye mesh.
    pub eyes: Vec<[f32; 3]>,
    /// `LashesM1`: one position for each vertex of the lash mesh.
    pub lashes: Vec<[f32; 3]>,
}

impl HeadShape {
    /// The shape of a morph's nodes, or `None` if they change nothing.
    pub fn of_nodes(nodes: &[MorphTarget]) -> Option<HeadShape> {
        let mut shape = HeadShape::default();
        for node in nodes {
            if node.moves_a_bone() {
                shape.offsets.push((node.name.clone(), node.translation));
            } else if node.name.eq_ignore_ascii_case("FaceM1") {
                shape.face = node.vertices.clone();
            } else if node.name.eq_ignore_ascii_case("EyesM1") {
                shape.eyes = node.vertices.clone();
            } else if node.name.eq_ignore_ascii_case("LashesM1") {
                shape.lashes = node.vertices.clone();
            }
        }
        let empty = shape.offsets.is_empty()
            && shape.face.is_empty()
            && shape.eyes.is_empty()
            && shape.lashes.is_empty();
        (!empty).then_some(shape)
    }
}

/// The eye joints' model-space bind frames, used to match eye surfaces with different UVs.
fn eye_bind_frames(skeleton: &Skeleton) -> Option<[Mat4; 2]> {
    let frame = |name: &str| {
        let bone = skeleton.nodes.iter()
            .find(|node| node.name.eq_ignore_ascii_case(name))?
            .bone?;
        Some(Mat4::from_cols_array(skeleton.inverse_bind.get(bone)?).inverse())
    };
    Some([frame("Eye_Left")?, frame("Eye_Right")?])
}

/// Find distinct surface vertices in the reference eye, weighted by distance.
fn nearby_eye_vertices(at: Vec3, vertices: &[viewer::scene::Vertex]) -> Vec<(usize, f32)> {
    let mut nearest = [(usize::MAX, f32::INFINITY); 3];
    for (i, vertex) in vertices.iter().enumerate() {
        let distance = at.distance_squared(Vec3::from(vertex.position));
        if distance < nearest[2].1 {
            if nearest.iter().any(|&(other, _)| {
                other != usize::MAX && vertices[other].position == vertex.position
            }) {
                continue;
            }
            nearest[2] = (i, distance);
            nearest.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
        }
    }
    nearest.into_iter()
        .filter(|(i, _)| *i != usize::MAX)
        .map(|(i, distance)| (i, distance.max(1e-10).recip()))
        .collect()
}

/// The head the shape targets of a preset (`.mop`, label 23018) make, as the nodes of a head morph (pass 653).
///
/// `targets` are (mesh name, weight): head meshes (`UH_JAW_03a_0`) of the face, of the eyes (`UEM_EYE_04a_0`) and of
/// the lashes (`ULM_EYE_02a_0`). Each group has a base mesh among them (`UH_UHM_BASa_0`, `UH_UEM_BASa_0`,
/// `UH_ULM_BASa_0`) whose weight is the negative of the group's other weights (-9.81 against 9.81 in `HM_CPS_P02`,
/// -1.6 and -2.95 likewise), so the preset is a sum of differences from the base: the creature's own mesh moved by
/// `sum(w * (target - base))`. VERIFIED: that cancellation, in all the shipped presets read. NOT in the exe: how the
/// meshes' vertices correspond (the targets have 2196 to 2262 vertices, the head 2282, the base 2208, and the same
/// count is not the same order), here by the first texture coordinate: a head vertex takes the base and each target
/// vertex that has its uv0 (the nearest one where the uv repeats at a split vertex), a target with no such vertex
/// uses the corresponding eye surface when the eye atlas has changed. `parts` names the head's
/// models, whose face, eye and lash draws are moved.
/// Nodes with a vertex stream per draw that was moved, none when no target loads.
pub fn preset_shape_nodes(
    rm: &ResMan,
    parts: &[String],
    targets: &[(String, f32)],
) -> Vec<MorphTarget> {
    // The uv0 of a vertex as a key (the bits, a uv is copied between meshes, not computed)
    type Key = [u32; 2];
    let key = |v: &viewer::scene::Vertex| [v.uv0[0].to_bits(), v.uv0[1].to_bits()];
    let by_uv = |vertices: &[viewer::scene::Vertex]| {
        let mut map: HashMap<Key, Vec<usize>> = HashMap::default();
        for (i, v) in vertices.iter().enumerate() {
            map.entry(key(v)).or_default().push(i);
        }
        map
    };
    let nearest = |map: &HashMap<Key, Vec<usize>>,
                   vertices: &[viewer::scene::Vertex],
                   at: Key,
                   to: [f32; 3]| {
        let d = |i: &usize| {
            let p = vertices[*i].position;
            (0..3).map(|k| (p[k] - to[k]).powi(2)).sum::<f32>()
        };
        map.get(&at)?
            .iter()
            .copied()
            .min_by(|a, b| d(a).total_cmp(&d(b)))
    };
    // The mesh of each target: its class by the material of its draw, and the draw
    struct Target {
        class: &'static str,
        weight: f32,
        base: bool,
        vertices: Vec<viewer::scene::Vertex>,
        face_bones: HashMap<String, [f32; 3]>,
        eye_frames: Option<[Mat4; 2]>,
    }
    let class_of = |material: &str| {
        let material = material.to_ascii_lowercase();
        if material.contains("hed") {
            Some("FaceM1")
        } else if material.contains("eye") {
            Some("EyesM1")
        } else if material.contains("ulm") {
            Some("LashesM1")
        } else {
            None
        }
    };
    let loaded: Vec<Target> = targets
        .iter()
        .filter_map(|(name, weight)| {
            let (mut scene, skeleton) =
                viewer::assets::load_model_with_skeleton(rm, &name.to_ascii_lowercase()).ok()?;
            let draw = std::mem::take(&mut scene.draws).into_iter().next()?;
            let class = class_of(&draw.material)?;
            let eye_frames = if class == "EyesM1" {
                skeleton.as_ref().and_then(eye_bind_frames)
            } else {
                None
            };
            let mut face_bones = HashMap::default();
            if let Some(skeleton) = skeleton {
                let mut head_branch = Vec::with_capacity(skeleton.nodes.len());
                for node in skeleton.nodes {
                    let below_head = node.parent.is_some_and(|p| head_branch[p]);
                    head_branch.push(below_head || node.name.eq_ignore_ascii_case("Head"));
                    if below_head {
                        face_bones.insert(node.name, node.bind.translation);
                    }
                }
            }
            Some(Target {
                class,
                weight: *weight,
                base: name.to_ascii_lowercase().contains("_bas"),
                vertices: draw.vertices,
                face_bones,
                eye_frames,
            })
        })
        .collect();
    let mut nodes = Vec::new();
    for part in parts.iter().filter(|p| !p.is_empty()) {
        let Ok((scene, skeleton)) =
            viewer::assets::load_model_with_skeleton(rm, &part.to_ascii_lowercase())
        else {
            continue;
        };
        for draw in &scene.draws {
            let Some(class) = class_of(&draw.material) else {
                continue;
            };
            let Some(base) = loaded.iter().find(|t| t.class == class && t.base) else {
                continue;
            };
            let base_map = by_uv(&base.vertices);
            let target_maps: Vec<_> = loaded
                .iter()
                .map(|t| {
                    (t.class == class && !t.base && t.weight != 0.0).then(|| by_uv(&t.vertices))
                })
                .collect();
            let eye_frames = base
                .eye_frames
                .as_ref()
                .zip(skeleton.as_ref().and_then(eye_bind_frames));
            let deltas: Vec<_> = base.vertices.iter().map(|vertex| {
                let mut delta = Vec3::ZERO;
                for (target, map) in loaded.iter().zip(&target_maps) {
                    let Some(map) = map else { continue };
                    if let Some(i) = nearest(map, &target.vertices, key(vertex), vertex.position) {
                        delta += (Vec3::from(target.vertices[i].position) - Vec3::from(vertex.position))
                            * target.weight;
                    }
                }
                delta
            }).collect();
            let vertices = draw.vertices.iter().map(|vertex| {
                let position = Vec3::from(vertex.position);
                let delta = if let Some(i) = nearest(&base_map, &base.vertices, key(vertex), vertex.position) {
                    deltas[i]
                } else if let Some((reference, creature)) = &eye_frames {
                    // The character eye models can use an atlas with no shared UVs at all.
                    // Blend the authored displacements of the closest points around the same eye.
                    let [left, right] =
                        creature.map(|frame| position.distance_squared(frame.w_axis.truncate()));
                    let side = usize::from(right < left);
                    let to_reference = reference[side] * creature[side].inverse();
                    let point = to_reference.transform_point3(position);
                    let samples = nearby_eye_vertices(point, &base.vertices);
                    let weight: f32 = samples.iter().map(|(_, weight)| weight).sum();
                    let offset: Vec3 = samples.iter().map(|&(i, w)| deltas[i] * w).sum();
                    to_reference.inverse().transform_vector3(offset / weight.max(f32::MIN_POSITIVE))
                } else {
                    Vec3::ZERO
                };
                (position + delta).to_array()
            }).collect();
            nodes.push(MorphTarget {
                name: class.to_string(),
                translation: [0.0; 3],
                declared_vertex_count: draw.vertices.len() as u32,
                vertices,
                textures: Vec::new(),
                parameters: Vec::new(),
            });
        }
    }
    // MORP bone translations are offsets in the parent's frame. Each target contributes its
    // change from the matching base head, eye or eyelash skeleton, including unskinned parents.
    let mut offsets = std::collections::BTreeMap::new();
    for target in loaded.iter().filter(|t| !t.base && t.weight != 0.0) {
        let Some(base) = loaded.iter().find(|t| t.base && t.class == target.class) else {
            continue;
        };
        for (name, translation) in &target.face_bones {
            let Some(rest) = base.face_bones.get(name) else {
                continue;
            };
            let offset = offsets.entry(name.as_str()).or_insert([0.0; 3]);
            for axis in 0..3 {
                offset[axis] += target.weight * (translation[axis] - rest[axis]);
            }
        }
    }
    nodes.extend(
        offsets
            .into_iter()
            .filter(|(_, p)| *p != [0.0; 3])
            .map(|(name, translation)| MorphTarget {
                name: name.to_owned(),
                translation,
                declared_vertex_count: 0,
                vertices: Vec::new(),
                textures: Vec::new(),
                parameters: Vec::new(),
            }),
    );
    nodes
}

/// Give the placed model the head's shape: the face and eye meshes take the morph's vertices, and
/// the model's skeleton takes the moved bones with inverse binds rebuilt from them, so the lids
/// and the jaw pivot where the morph put them. A mesh whose vertex count differs from the morph's
/// keeps its own. The skeleton is the creature's own, not the one the cache shares.
pub fn apply_head_shape(scene: &mut Scene, placed: &Placed, shape: &HeadShape) {
    // Harness: `ORIGINS_NO_HEAD_SHAPE=1` leaves the head as the model has it (the "before" of the frames)
    if std::env::var_os("ORIGINS_NO_HEAD_SHAPE").is_some() {
        return;
    }
    for index in placed.draws.clone() {
        let draw = &mut scene.draws[index];
        let material = draw.material.to_ascii_lowercase();
        let target = if material.contains("hed") {
            &shape.face
        } else if material.contains("eye") {
            &shape.eyes
        } else if material.contains("ulm") {
            &shape.lashes
        } else {
            continue;
        };
        if target.len() == draw.vertices.len() {
            for (vertex, position) in draw.vertices.iter_mut().zip(target) {
                vertex.position = *position;
            }
        }
    }
    let Some(pose) = placed.pose.and_then(|p| scene.poses.get_mut(p)) else {
        return;
    };
    let skeleton = &pose.animation.skeleton;
    let moved = shape.offsets.iter().any(|(name, _)| {
        skeleton
            .nodes
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case(name))
    });
    if moved {
        let skeleton = skeleton.with_bind_offsets(&shape.offsets);
        let clip = pose.animation.clip.clone();
        pose.animation = std::sync::Arc::new(viewer::scene::Animation::new(skeleton, clip));
    }
}

/// Harness only: `ORIGINS_HIDE_DRAW=a,b` empties the draws of a head whose material name contains a
/// substring (case-insensitive), and `ORIGINS_ONLY_DRAW=a,b` empties those that contain none, to see a
/// head part alone (the eyes without the lids). `ORIGINS_DRAW_LOG=1` lists the materials.
fn debug_hide_draws(scene: &mut Scene, draws: Range<usize>) {
    let list = |name: &str| -> Vec<String> {
        std::env::var(name)
            .map(|v| v.split(',').map(|p| p.trim().to_lowercase()).collect())
            .unwrap_or_default()
    };
    let (hide, only) = (list("ORIGINS_HIDE_DRAW"), list("ORIGINS_ONLY_DRAW"));
    let log = std::env::var_os("ORIGINS_DRAW_LOG").is_some();
    for index in draws {
        let draw = &mut scene.draws[index];
        let material = draw.material.to_lowercase();
        if log {
            eprintln!(
                "[draw] {index} material {material} vertices {}",
                draw.vertices.len()
            );
        }
        let hidden = hide.iter().any(|h| material.contains(h.as_str()))
            || (!only.is_empty() && !only.iter().any(|o| material.contains(o.as_str())));
        if hidden {
            draw.indices.clear();
            draw.indices.extend([0, 0, 0]);
        }
    }
}

/// Tint the diffuse textures of the draws in `draws` by the tint of their class. A draw is
/// tinted once for its class (an eye once for its material, since the mask is the material's),
/// and each tinted texture is a new texture in the scene, so a texture shared with a draw of
/// another class is not changed. Fallback textures are left alone.
pub fn apply_head_tints(scene: &mut Scene, draws: Range<usize>, tints: &[HeadTint], rm: &ResMan) {
    let mut tinted: HashMap<(usize, TintClass, Option<String>), usize> = HashMap::default();
    let mut loaded: HashMap<String, Option<usize>> = HashMap::default();
    let mut face_normals: HashMap<(usize, String), usize> = HashMap::default();
    debug_hide_draws(scene, draws.clone());
    for index in draws {
        let Some(tint) = tints
            .iter()
            .find(|tint| tint.class.matches(&scene.draws[index].material))
        else {
            continue;
        };
        let mut texture = scene.draws[index].diffuse;
        // The morph's own texture for the part, in place of the model's (the face and the eye)
        if tint.class.takes_texture(&scene.draws[index].material) {
            if let Some(new) = tint
                .diffuse
                .as_deref()
                .and_then(|name| morph_texture(scene, &mut loaded, rm, name))
            {
                texture = new;
                scene.draws[index].diffuse = new;
            }
            if let Some(new) = tint
                .normal
                .as_deref()
                .and_then(|name| morph_texture(scene, &mut loaded, rm, name))
            {
                scene.draws[index].normal = Some(new);
            }
            // The face's own normal map blends the age, emotions and stubble normal maps in
            // (`face0.psh`), baked as the diffuse is.
            if let (Some(normal), Some(face)) = (scene.draws[index].normal, tint.face.as_deref()) {
                let key = (normal, scene.draws[index].material.clone());
                let new = match face_normals.get(&key) {
                    Some(&new) => new,
                    None => {
                        let maps = face_maps(rm, &key.1, tint);
                        let any = maps.age_normal.is_some()
                            || maps.emotions_normal.is_some()
                            || maps.stubble_normal.is_some();
                        let new = (any && normal > WATER_TEXTURE).then(|| {
                            let source = &scene.textures[normal];
                            let rgba = face_normal_pixels(
                                &source.pixels(),
                                (source.width, source.height),
                                &maps,
                                face,
                            );
                            scene.textures.push(Texture {
                                name: format!("{}*FaceNormal", source.name),
                                width: source.width,
                                height: source.height,
                                rgba,
                                compressed: None,
                            });
                            scene.textures.len() - 1
                        });
                        let new = new.unwrap_or(normal);
                        face_normals.insert(key, new);
                        new
                    }
                };
                scene.draws[index].normal = Some(new);
            }
        }
        if tint.class == TintClass::Hair
            && matches!(
                scene.draws[index].surface,
                viewer::scene::Surface::Hair | viewer::scene::Surface::HairLod
            )
        {
            // The first two array rows are opacities. hair0.psh reads the next
            // three diffuse/specular pairs, mixing them by packed green and noise.
            for (row, slot) in [(1, 3), (2, 4), (3, 5), (4, 0), (5, 1), (6, 2)] {
                scene.draws[index].water[row][..3].copy_from_slice(&tint.colours[slot]);
            }
            // Hair0 reads the original packed texture and these tint constants directly.
            // A recoloured level-zero copy loses the authored coverage mip chain.
            continue;
        }
        if texture <= WATER_TEXTURE {
            continue;
        }
        let material = scene.draws[index].material.clone();
        let mask_of = (tint.class != TintClass::Hair).then(|| material.clone());
        let key = (texture, tint.class, mask_of);
        let new = match tinted.get(&key) {
            Some(&new) => new,
            None => {
                let source = &scene.textures[texture];
                let pixels = source.pixels();
                // A face material has a tint mask whose alpha says where the skin tint applies
                let skin_maps = (tint.class == TintClass::Skin)
                    .then(|| face_maps(rm, &material, tint))
                    .filter(|maps| maps.mask.is_some());
                let rgba: Vec<u8> = match tint.class {
                    TintClass::Eyes => {
                        let mask = tint_mask(rm, &material);
                        let mask = mask.as_ref().map(|m| (m.width, m.height, m.pixels()));
                        let mask = mask.as_ref().map(|(w, h, px)| (*w, *h, &px[..]));
                        eye_pixels(&pixels, (source.width, source.height), mask, tint)
                    }
                    TintClass::Skin if skin_maps.is_some() => skin_pixels(
                        &pixels,
                        (source.width, source.height),
                        skin_maps.as_ref().expect("checked"),
                        tint,
                    ),
                    _ => pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .flat_map(|px| {
                            // The hair texture is lilac, so only its luminance takes the colour.
                            let (r, g, b) = (f32::from(px[0]), f32::from(px[1]), f32::from(px[2]));
                            let (r, g, b) = match tint.class {
                                TintClass::Hair => {
                                    let lum = 0.3 * r + 0.59 * g + 0.11 * b;
                                    (lum, lum, lum)
                                }
                                _ => (r, g, b),
                            };
                            let factor = match tint.class {
                                TintClass::Skin => tint.colours[TNT_DIFFUSE_A],
                                _ => tint.colours[TNT_DIFFUSE_R],
                            };
                            // The hair's packed texture holds its opacity in the blue channel (`hair0_pass1.psh`
                            // writes `alpha = packed.z`): the dark red between the strands is blue 0
                            let alpha = if tint.class == TintClass::Hair {
                                px[2]
                            } else {
                                px[3]
                            };
                            [
                                scale_channel(r, factor[0]),
                                scale_channel(g, factor[1]),
                                scale_channel(b, factor[2]),
                                alpha,
                            ]
                        })
                        .collect(),
                };
                // A tinted copy of a block texture is made of blocks too, so the GPU keeps it
                // compressed (the mip chain is made on upload, as for the source)
                let name = format!("{}*{:?}", source.name, tint.class);
                let new = match source.compressed.as_ref() {
                    Some(source_blocks) => Texture {
                        name,
                        width: source.width,
                        height: source.height,
                        rgba: Vec::new(),
                        compressed: Some(viewer::scene::Compressed {
                            format: source_blocks.format,
                            mips: vec![render::dds_encode::encode_blocks(
                                source_blocks.format,
                                source.width,
                                source.height,
                                &rgba,
                            )],
                        }),
                    },
                    None => Texture {
                        name,
                        width: source.width,
                        height: source.height,
                        rgba,
                        compressed: None,
                    },
                };
                scene.textures.push(new);
                let new = scene.textures.len() - 1;
                tinted.insert(key, new);
                new
            }
        };
        scene.draws[index].diffuse = new;
        if std::env::var_os("ORIGINS_DRAW_LOG").is_some() {
            eprintln!(
                "[tint] {index} {} {:?} diffuse {}",
                scene.draws[index].material, tint.class, scene.textures[new].name
            );
        }
    }
}

/// The tint of a worn armour or clothing piece: the ten colours of its `.tnt`, which the character
/// shader `ch1armtnt` (and its alpha, emissive and punch-through variants) reads as
/// `mml_vTintMaskColours` (see [`apply_armour_tint`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ArmourTint {
    /// The `.tnt` it came from (`t3_arm_drb`), the cache key of the tinted textures.
    pub file: String,
    /// `colours[i]` is the colour at label `TNT_COLOUR_LABEL + i`, rgba (the opacities carry their
    /// fourth component, which scales the tint mask's alpha).
    pub colours: [[f32; 4]; TNT_COLOURS],
}

/// The tints of the creatures of a scene, to apply once it is built: the head tints with the handles
/// of the creature's models, and the armour tints with the handle of the model they colour.
#[derive(Default)]
pub struct Tinted {
    pub heads: Vec<(Vec<usize>, Vec<HeadTint>, Option<HeadShape>)>,
    pub armour: Vec<(usize, ArmourTint)>,
}

/// The tints already baked in a scene (source texture, tint mask material, tint file, specular),
/// so a crowd in the same armour shares its textures.
pub type ArmourCache = HashMap<(usize, String, String, bool), usize>;

/// The tint file of the item blueprint `resref`, see [`tint_file_of`].
fn item_tint_file(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    resref: &str,
    material: Option<u32>,
) -> Option<String> {
    let uti = filetype::from_extension("uti")?;
    let data = rm.get(resref, uti).ok()?;
    let gff = Gff3::parse_expecting(&data, UTI_TYPE).ok()?;
    let top = gff.top();
    let body_tint = top.get_uint("BodyTint").ok()?.unwrap_or(0);
    let material = material.map(u64::from).unwrap_or(top.get_uint("Material").ok()?.unwrap_or(0));
    let tint_override = top.get_uint("TintOverride").ok()?.unwrap_or(0);
    tint_file_of(sheets, tint_override, body_tint, material)
}

/// The tint file of an item with these `TintOverride`, `BodyTint` and `Material` fields: the `TintFile`
/// of its `tint_override.gda` row when the field names one (GUESSED: the override wins over the body
/// tint; 2 of 895 blueprints carry it, and the table has the shape of `body_tints`), else of its
/// `body_tints` row when the field names one, else that of the `materialtypes` row its `Material`
/// names (the exe reads this column, hash 0xaba37ea1, from table 89 in `FUN_00749ae0`). Row 0 of both
/// is the invalid one. `None` for an item with neither.
pub fn tint_file_of(
    sheets: &mut Sheets<'_>,
    tint_override: u64,
    body_tint: u64,
    material: u64,
) -> Option<String> {
    let file = |sheet: Rc<Table>, id: u64| {
        let row = sheet.find_row("ID", &id.to_string())?;
        (!row.is_empty("TintFile")).then(|| row.string("TintFile").to_owned())
    };
    if tint_override > 0 {
        if let Some(file) = sheets
            .named("tint_override")
            .and_then(|sheet| file(sheet, tint_override))
        {
            return Some(file);
        }
    }
    if body_tint > 0 {
        if let Some(file) = sheets
            .by_id(WORKSHEET_BODY_TINTS)
            .and_then(|sheet| file(sheet, body_tint))
        {
            return Some(file);
        }
    }
    if material > 0 {
        return sheets
            .by_id(WORKSHEET_MATERIAL_TYPES)
            .and_then(|sheet| file(sheet, material));
    }
    None
}

/// The colours of the `.tnt` file `file` as an armour tint.
fn armour_tint(rm: &ResMan, file: &str) -> Option<ArmourTint> {
    let tnt = filetype::from_extension("tnt")?;
    let name = file.strip_suffix(".tnt").unwrap_or(file);
    let bytes = rm.get(name, tnt).ok()?;
    let gff = Gff4::parse(bytes).ok()?;
    let mut colours = [[1.0; 4]; TNT_COLOURS];
    for (i, colour) in colours.iter_mut().enumerate() {
        *colour = gff
            .top_level()
            .get_vector4(TNT_COLOUR_LABEL + i as u32)
            .ok()??;
    }
    Some(ArmourTint {
        file: name.to_ascii_lowercase(),
        colours,
    })
}

/// The tints of the worn pieces, by the index of their model in `names`. A naked part has no item,
/// so no tint; the model of a slot is the one its item gives.
fn armour_tints(
    rm: &ResMan,
    sheets: &mut Sheets<'_>,
    creature: &Creature,
    prefix: &str,
    names: &[String],
    humanoid_body: bool,
) -> Vec<(usize, ArmourTint)> {
    let mut out = Vec::new();
    if !humanoid_body {
        return out;
    }
    for slot in [SLOT_CHEST, SLOT_GLOVES, SLOT_BOOTS, SLOT_HEAD] {
        for item in creature.equipped.iter().filter(|item| item.slot == slot) {
            let Some(model) = item_part(rm, sheets, &item.template_resref, prefix)
                .and_then(|part| part.name)
            else {
                continue;
            };
            let Some(index) = names
                .iter()
                .position(|name| name.eq_ignore_ascii_case(&model))
            else {
                continue;
            };
            if let Some(tint) = item_tint_file(rm, sheets, &item.template_resref, item.material)
                .and_then(|file| armour_tint(rm, &file))
            {
                out.push((index, tint));
            }
            break;
        }
    }
    out
}

/// The colour of an armour texel after `ch1armtnt.psh` (read from the install's bytecode: `texld`
/// of `smpTintMask`, `mul` by `mml_vTintMaskColours`). With the mask `m` (rgba, 0 to 1) and the
/// diffuse opacity `o` (rgba), `a = m * o`, `s = a.r + a.g + a.b`, the tint is
/// `a.r * DiffuseR + a.g * DiffuseG + a.b * DiffuseB` and the texel is
/// `mix(diffuse * (1 + a.a * (DiffuseA - 1)), tint, s)`, not clamped.
pub fn armour_diffuse(
    diffuse: [f32; 3],
    mask: [f32; 4],
    colours: &[[f32; 4]; TNT_COLOURS],
) -> [f32; 3] {
    let opacity = colours[TNT_DIFFUSE_OPACITY];
    let a: [f32; 4] = std::array::from_fn(|i| mask[i] * opacity[i]);
    let s = a[0] + a[1] + a[2];
    std::array::from_fn(|c| {
        let base = diffuse[c] * (1.0 + a[3] * (colours[TNT_DIFFUSE_A][c] - 1.0));
        let tint = a[0] * colours[TNT_DIFFUSE_R][c]
            + a[1] * colours[TNT_DIFFUSE_G][c]
            + a[2] * colours[TNT_DIFFUSE_B][c];
        base + s * (tint - base)
    })
}

/// The specular colour of an armour texel after `ch1armtnt.psh`: the mask's rgb times the specular
/// opacity gives `b`, and the specular mask's rgb is mixed towards
/// `b.r * SpecularR + b.g * SpecularG + b.b * SpecularB` by `b.r + b.g + b.b`.
pub fn armour_specular(
    spec: [f32; 3],
    mask: [f32; 4],
    colours: &[[f32; 4]; TNT_COLOURS],
) -> [f32; 3] {
    let opacity = colours[TNT_DIFFUSE_OPACITY + 1];
    let b: [f32; 3] = std::array::from_fn(|i| mask[i] * opacity[i]);
    let s = b[0] + b[1] + b[2];
    std::array::from_fn(|c| {
        let tint = b[0] * colours[TNT_DIFFUSE_R + 3][c]
            + b[1] * colours[TNT_DIFFUSE_G + 3][c]
            + b[2] * colours[TNT_DIFFUSE_B + 3][c];
        spec[c] + s * (tint - spec[c])
    })
}

/// The gain the specular texture of an armour with these colours is stored under: the largest
/// component of its three specular colours, at least 1 (steel's `SpecularR` is 3 to 5, which a byte
/// cannot hold). The baked texture holds `colour / gain` and the shader multiplies by the gain
/// (`Draw::reflection`), so the specular colours above 1 survive.
pub fn specular_gain(colours: &[[f32; 4]; TNT_COLOURS]) -> f32 {
    (0..3)
        .flat_map(|i| colours[TNT_DIFFUSE_R + 3 + i].into_iter().take(3))
        .fold(1.0, f32::max)
}

/// The tint mask of an armour material: its `mml_tTintMask`, if its semantic is one of the
/// `ArmourSkinTint` family (`ch1armtnt.psh` and its alpha, emissive and punch-through variants). A
/// `LerpedTint` material runs `ch1.psh` (character.mat.xml), which reads no mask.
/// Whether a material's tint mask takes its item's colours: the armour skin tint (`ch1armtnt.psh`),
/// and the weapon (`Weapon.mat`, whose `weapon1.psh` reads the same mask and constants, pass 328).
pub fn takes_item_tint(data: &MaterialData) -> bool {
    data.default_semantic
        .to_ascii_lowercase()
        .contains("armourskintint")
        || data.material.eq_ignore_ascii_case("weapon.mat")
}

fn armour_mask(rm: &ResMan, material: &str) -> Option<Texture> {
    let mao = filetype::from_extension("mao")?;
    let name = material.strip_suffix(".mao").unwrap_or(material);
    let data = MaterialData::parse(&rm.get(name, mao).ok()?).ok()?;
    if !takes_item_tint(&data) {
        return None;
    }
    let mask = data
        .textures
        .get(TINT_MASK_SLOT)
        .filter(|n| !n.is_empty())?;
    let mask = mask.strip_suffix(".dds").unwrap_or(mask);
    viewer::assets::decode_texture(rm, mask).ok()
}

/// A new texture of `source`'s size and block format with the pixels `rgba` (a tinted copy of a
/// block texture is made of blocks too, so the GPU keeps it compressed).
fn retextured(source: &Texture, name: String, rgba: Vec<u8>) -> Texture {
    match source.compressed.as_ref() {
        Some(blocks) => Texture {
            name,
            width: source.width,
            height: source.height,
            rgba: Vec::new(),
            compressed: Some(viewer::scene::Compressed {
                format: blocks.format,
                mips: vec![render::dds_encode::encode_blocks(
                    blocks.format,
                    source.width,
                    source.height,
                    &rgba,
                )],
            }),
        },
        None => Texture {
            name,
            width: source.width,
            height: source.height,
            rgba,
            compressed: None,
        },
    }
}

/// Tint the draws of one worn model by its item's colours, as `ch1armtnt.psh` does: the diffuse and
/// the specular mask of every draw whose material is an `ArmourSkinTint` one are baked through
/// [`armour_diffuse`] and [`armour_specular`] into new textures (values above 1 are clamped by the
/// bytes). A draw of another semantic is left as it is.
pub fn apply_armour_tint(
    scene: &mut Scene,
    draws: Range<usize>,
    tint: &ArmourTint,
    cache: &mut ArmourCache,
    rm: &ResMan,
) {
    let log = std::env::var_os("ORIGINS_DRAW_LOG").is_some();
    for index in draws {
        let material = scene.draws[index].material.clone();
        let diffuse = scene.draws[index].diffuse;
        if diffuse <= WATER_TEXTURE {
            continue;
        }
        let Some(mask) = armour_mask(rm, &material) else {
            continue;
        };
        let lower = material.to_ascii_lowercase();
        let key = (diffuse, lower.clone(), tint.file.clone(), false);
        let new = match cache.get(&key) {
            Some(&new) => new,
            None => {
                let source = &scene.textures[diffuse];
                let rgba = bake_armour(
                    &source.pixels(),
                    (source.width, source.height),
                    &mask,
                    |px, m| armour_diffuse(px, m, &tint.colours),
                );
                let texture = retextured(source, format!("{}*{}", source.name, tint.file), rgba);
                scene.textures.push(texture);
                cache.insert(key, scene.textures.len() - 1);
                scene.textures.len() - 1
            }
        };
        scene.draws[index].diffuse = new;
        if log {
            eprintln!(
                "[tint] {index} {material} Armour {} diffuse {}",
                tint.file, scene.textures[new].name
            );
        }
        let Some(spec) = scene.draws[index].specular.filter(|&t| t > WATER_TEXTURE) else {
            continue;
        };
        let key = (spec, lower, tint.file.clone(), true);
        let gain = specular_gain(&tint.colours);
        scene.draws[index].reflection[0] = gain;
        let new = match cache.get(&key) {
            Some(&new) => new,
            None => {
                let source = &scene.textures[spec];
                let rgba = bake_armour(
                    &source.pixels(),
                    (source.width, source.height),
                    &mask,
                    |px, m| armour_specular(px, m, &tint.colours).map(|c| c / gain),
                );
                let texture = retextured(source, format!("{}*{}", source.name, tint.file), rgba);
                scene.textures.push(texture);
                cache.insert(key, scene.textures.len() - 1);
                scene.textures.len() - 1
            }
        };
        scene.draws[index].specular = Some(new);
    }
}

/// `pixels` (RGBA8 of `size`) with the rgb of each texel replaced by `f(texel, mask texel)`, the mask
/// read by nearest texel at the size of the picture. The alpha is kept.
fn bake_armour(
    pixels: &[u8],
    size: (u32, u32),
    mask: &Texture,
    f: impl Fn([f32; 3], [f32; 4]) -> [f32; 3] + Sync,
) -> Vec<u8> {
    let mask_pixels = mask.pixels();
    let (w, h) = (size.0 as usize, size.1 as usize);
    let (mw, mh) = (mask.width as usize, mask.height as usize);
    let mut out = pixels.to_vec();
    if w == 0
        || h == 0
        || mw == 0
        || mh == 0
        || mask_pixels.len() < mw * mh * 4
        || out.len() < w * h * 4
    {
        return out;
    }
    par_rows(&mut out, w, h, |first, band| {
        for (dy, line) in band.chunks_mut(w * 4).enumerate() {
            let y = first + dy;
            for x in 0..w {
                let at = (y * w + x) * 4;
                let m = ((y * mh / h) * mw + x * mw / w) * 4;
                let px: [f32; 3] = std::array::from_fn(|c| f32::from(pixels[at + c]) / 255.0);
                let mk: [f32; 4] = std::array::from_fn(|c| f32::from(mask_pixels[m + c]) / 255.0);
                let c = f(px, mk);
                for channel in 0..3 {
                    line[x * 4 + channel] = (c[channel] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    });
    out
}

/// Run `bake(first_row, rows)` over the rows of the `w` x `h` RGBA image `out`, in bands on the cores
/// when it is big. Rows are independent, so the pixels are those of one pass: a loading area bakes a
/// texture per armour and face on one thread, which was most of its load (pass 802).
fn par_rows(out: &mut [u8], w: usize, h: usize, bake: impl Fn(usize, &mut [u8]) + Sync) {
    let bands = if w * h < 256 * 256 {
        1
    } else {
        std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
    };
    let rows = h.div_ceil(bands).max(1);
    let image = &mut out[..w * h * 4];
    if bands == 1 {
        return bake(0, image);
    }
    std::thread::scope(|scope| {
        for (i, band) in image.chunks_mut(rows * w * 4).enumerate() {
            let bake = &bake;
            scope.spawn(move || bake(i * rows, band));
        }
    });
}

/// The texture `name` in the scene, decoded once into `loaded`: the index of a morph's own texture
/// for a head part. None if it does not read (the part keeps the model's).
fn morph_texture(
    scene: &mut Scene,
    loaded: &mut HashMap<String, Option<usize>>,
    rm: &ResMan,
    name: &str,
) -> Option<usize> {
    *loaded.entry(name.to_owned()).or_insert_with(|| {
        let texture = viewer::assets::decode_texture(rm, name).ok()?;
        scene.textures.push(texture);
        Some(scene.textures.len() - 1)
    })
}

/// The colour of an eye texel after the eye shader (`eye0.psh` of the install, its `lrp` of
/// `smpTintMask` and `mml_vTintMaskColours`). With the mask `m` (its R, G and B, 0 to 1) and the
/// tint's opacity `o` per channel, `a = m * o`, `s = a.r + a.g + a.b`, the tint is
/// `a.r * DiffuseR + a.g * DiffuseG + a.b * DiffuseB`, and the texel is `s * tint + (1 - s) * diffuse`.
/// The result is clamped to 0 to 1. Where the mask is 0 the texel keeps its diffuse colour.
pub fn eye_texel(diffuse: [f32; 3], mask: [f32; 3], colours: &[[f32; 3]; TNT_COLOURS]) -> [f32; 3] {
    let opacity = colours[TNT_DIFFUSE_OPACITY];
    let a = [
        mask[0] * opacity[0],
        mask[1] * opacity[1],
        mask[2] * opacity[2],
    ];
    let s = a[0] + a[1] + a[2];
    std::array::from_fn(|c| {
        let tint = a[0] * colours[TNT_DIFFUSE_R][c]
            + a[1] * colours[TNT_DIFFUSE_G][c]
            + a[2] * colours[TNT_DIFFUSE_B][c];
        (s * tint + (1.0 - s) * diffuse[c]).clamp(0.0, 1.0)
    })
}

/// The RGBA8 pixels of an eye's diffuse after [`eye_texel`], with the mask read by nearest texel
/// at the diffuse's size (the two share their UVs). Without a mask the diffuse is kept.
fn eye_pixels(
    diffuse: &[u8],
    size: (u32, u32),
    mask: Option<(u32, u32, &[u8])>,
    tint: &HeadTint,
) -> Vec<u8> {
    let mut out = diffuse.to_vec();
    let Some((mask_w, mask_h, mask)) = mask else {
        return out;
    };
    let (w, h) = (size.0 as usize, size.1 as usize);
    if w == 0 || h == 0 || mask_w == 0 || mask_h == 0 || mask.len() < (mask_w * mask_h * 4) as usize
    {
        return out;
    }
    for y in 0..h {
        for x in 0..w {
            let at = (y * w + x) * 4;
            let mx = x * mask_w as usize / w;
            let my = y * mask_h as usize / h;
            let m = (my * mask_w as usize + mx) * 4;
            let d = [
                f32::from(diffuse[at]) / 255.0,
                f32::from(diffuse[at + 1]) / 255.0,
                f32::from(diffuse[at + 2]) / 255.0,
            ];
            let mk = [
                f32::from(mask[m]) / 255.0,
                f32::from(mask[m + 1]) / 255.0,
                f32::from(mask[m + 2]) / 255.0,
            ];
            let c = eye_texel(d, mk, &tint.colours);
            for channel in 0..3 {
                out[at + channel] = (c[channel] * 255.0).round() as u8;
            }
        }
    }
    out
}

/// One texture of the face shader, read by nearest texel at the size of the diffuse.
pub struct Layer {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Layer {
    fn of(texture: &Texture) -> Option<Layer> {
        let pixels = texture.pixels().into_owned();
        let (width, height) = (texture.width as usize, texture.height as usize);
        (width > 0 && height > 0 && pixels.len() >= width * height * 4).then_some(Layer {
            width,
            height,
            pixels,
        })
    }

    /// The texel under the pixel `(x, y)` of a `w` x `h` image, as 0 to 1 channels.
    fn texel(&self, x: usize, y: usize, w: usize, h: usize) -> [f32; 4] {
        let at = ((y * self.height / h) * self.width + x * self.width / w) * 4;
        std::array::from_fn(|c| f32::from(self.pixels[at + c]) / 255.0)
    }
}

/// The textures `face0.psh` reads besides the diffuse (pass 293). The tint mask and the emotion masks
/// and the stubble come from the face's material; the age map and the tattoo mask from the morph.
#[derive(Default)]
pub struct FaceMaps {
    pub mask: Option<Arc<Layer>>,
    pub age: Option<Arc<Layer>>,
    pub tattoo: Option<Arc<Layer>>,
    pub stubble: Option<Arc<Layer>>,
    pub emotions: [Option<Arc<Layer>>; 2],
    /// The normal maps `face0.psh` blends into the face's: the age, emotions and brow stubble ones.
    pub age_normal: Option<Arc<Layer>>,
    pub emotions_normal: Option<Arc<Layer>>,
    pub stubble_normal: Option<Arc<Layer>>,
}

/// The albedo of one texel of a face after `face0.psh` (decoded with `sm3.py`; the register names are
/// the shader's):
/// 1. the diffuse blends towards the age map by `min(emo0 . age[0] + emo1 . age[1] + age[2].w, 1)`
///    (`mml_fAgeBlendWeight`, with the two emotion masks `smpEmotionsMask0/1`);
/// 2. the skin colour multiplies it by `1 + mask.a (DiffuseA - 1)`;
/// 3. the tattoo: `m = tattoo texel * mml_vTattooParameters[0]`, the colour `sum m_i colour_i` (rows 1 to 4)
///    scales the albedo by `1 + sat(sum m_i) (colour - 1)`;
/// 4. the facial hair: the stubble texel's weights `h0 = stubble . g_vFacialHairWeights[0]` and
///    `h1 = stubble . g_vFacialHairWeights[1]` are chosen by `sat(sum emo1.rgb)` and the albedo blends
///    towards `g_vFacialHairColour` by it;
/// 5. the makeup: `a_i = mask.rgb_i * opacity_i`; the albedo blends towards `sum a_i Diffuse_i` by `sat(sum a_i)`.
///
/// The scatter term of the lights (`g_vScatterData`) is not here: it belongs to the lighting.
fn face_texel(
    diffuse: [f32; 3],
    texels: &FaceTexels,
    colours: &[[f32; 3]; TNT_COLOURS],
    face: Option<&FaceParams>,
) -> [f32; 3] {
    let dot4 = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let mut albedo = diffuse;
    if let (Some(face), Some(age)) = (face, texels.age) {
        let t = (dot4(texels.emotions[0], face.age[0])
            + dot4(texels.emotions[1], face.age[1])
            + face.age[2][3])
            .clamp(0.0, 1.0);
        albedo = std::array::from_fn(|c| age[c] * t + albedo[c] * (1.0 - t));
    }
    let skin = colours[TNT_DIFFUSE_A];
    albedo = std::array::from_fn(|c| albedo[c] * (1.0 + texels.mask[3] * (skin[c] - 1.0)));
    if let Some(face) = face {
        let m: [f32; 4] = std::array::from_fn(|i| texels.tattoo[i] * face.tattoo[0][i]);
        let amount = m.iter().sum::<f32>().clamp(0.0, 1.0);
        let mix: [f32; 3] =
            std::array::from_fn(|c| (0..4).map(|i| m[i] * face.tattoo[1 + i][c]).sum());
        albedo = std::array::from_fn(|c| albedo[c] + amount * (mix[c] * albedo[c] - albedo[c]));
        let hair = facial_hair(texels.stubble, texels.emotions[1], face);
        albedo = std::array::from_fn(|c| face.hair_colour[c] * hair + albedo[c] * (1.0 - hair));
    }
    let opacity = colours[TNT_DIFFUSE_OPACITY];
    let a: [f32; 3] = std::array::from_fn(|i| texels.mask[i] * opacity[i]);
    let amount = (a[0] + a[1] + a[2]).clamp(0.0, 1.0);
    std::array::from_fn(|c| {
        let makeup = a[0] * colours[TNT_DIFFUSE_R][c]
            + a[1] * colours[TNT_DIFFUSE_G][c]
            + a[2] * colours[TNT_DIFFUSE_B][c];
        (makeup * amount + albedo[c] * (1.0 - amount)).clamp(0.0, 1.0)
    })
}

/// How much facial hair a texel has: the stubble weights of the upper and the lower face, chosen by
/// `sat(sum emo1.rgb)` (`face0.psh`).
fn facial_hair(stubble: [f32; 4], emotions1: [f32; 4], face: &FaceParams) -> f32 {
    let dot4 = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let upper = (emotions1[0] + emotions1[1] + emotions1[2]).clamp(0.0, 1.0);
    (upper * dot4(stubble, face.hair_weights[0])
        + (1.0 - upper) * dot4(stubble, face.hair_weights[1]))
    .clamp(0.0, 1.0)
}

/// The normal's x (alpha) and y (green) of one texel of a face after `face0.psh` (decoded with
/// `sm3.py`): the normal map blends towards the age normal map by `min(emo0 . age[3] + emo1 . age[4] +
/// age[5].w, 1)`, the emotions normal map (about 0.5) adds `emo0 . w[0] + emo1 . w[1]`
/// (`mml_fEmotionsMapWeight`) times its offset, and the brow stubble normal map adds the facial hair
/// amount times its offset. The result is clamped to a byte's range, as a texture holds it.
fn face_normal_xy(normal: [f32; 4], texels: &FaceNormalTexels, face: &FaceParams) -> [f32; 2] {
    let dot4 = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
    let mut xy = [normal[3], normal[1]];
    if let Some(age) = texels.age {
        let t = (dot4(texels.emotions[0], face.age[3])
            + dot4(texels.emotions[1], face.age[4])
            + face.age[5][3])
            .min(1.0);
        xy = [
            age[3] * t + xy[0] * (1.0 - t),
            age[1] * t + xy[1] * (1.0 - t),
        ];
    }
    let weight = dot4(texels.emotions[0], face.emotion_weights[0])
        + dot4(texels.emotions[1], face.emotion_weights[1]);
    let hair = facial_hair(texels.stubble, texels.emotions[1], face);
    xy[0] += (texels.emotion_normal[3] - 0.5) * weight + (texels.stubble_normal[3] - 0.5) * hair;
    xy[1] += (texels.emotion_normal[1] - 0.5) * weight + (texels.stubble_normal[1] - 0.5) * hair;
    xy.map(|v| v.clamp(0.0, 1.0))
}

/// The texels under one pixel of a face's normal map; a layer the face lacks is flat (0.5) or 0.
struct FaceNormalTexels {
    age: Option<[f32; 4]>,
    emotion_normal: [f32; 4],
    stubble_normal: [f32; 4],
    emotions: [[f32; 4]; 2],
    stubble: [f32; 4],
}

/// The RGBA8 pixels of a face's normal map after [`face_normal_xy`].
fn face_normal_pixels(
    normal: &[u8],
    size: (u32, u32),
    maps: &FaceMaps,
    face: &FaceParams,
) -> Vec<u8> {
    let mut out = normal.to_vec();
    let (w, h) = (size.0 as usize, size.1 as usize);
    if w == 0 || h == 0 || normal.len() < w * h * 4 {
        return out;
    }
    let flat = [0.5; 4];
    let read = |layer: &Option<Arc<Layer>>, x: usize, y: usize, none: [f32; 4]| {
        layer.as_ref().map_or(none, |l| l.texel(x, y, w, h))
    };
    par_rows(&mut out, w, h, |first, band| {
        for (dy, line) in band.chunks_mut(w * 4).enumerate() {
            let y = first + dy;
            for x in 0..w {
                let at = (y * w + x) * 4;
                let texels = FaceNormalTexels {
                    age: maps.age_normal.as_ref().map(|l| l.texel(x, y, w, h)),
                    emotion_normal: read(&maps.emotions_normal, x, y, flat),
                    stubble_normal: read(&maps.stubble_normal, x, y, flat),
                    emotions: [
                        read(&maps.emotions[0], x, y, [0.0; 4]),
                        read(&maps.emotions[1], x, y, [0.0; 4]),
                    ],
                    stubble: read(&maps.stubble, x, y, [0.0; 4]),
                };
                let texel = std::array::from_fn(|c| f32::from(normal[at + c]) / 255.0);
                let [nx, ny] = face_normal_xy(texel, &texels, face);
                line[x * 4 + 3] = (nx * 255.0).round() as u8;
                line[x * 4 + 1] = (ny * 255.0).round() as u8;
            }
        }
    });
    out
}

/// The texels of the layers under one pixel of the diffuse; a layer the face lacks reads 0.
struct FaceTexels {
    mask: [f32; 4],
    age: Option<[f32; 3]>,
    tattoo: [f32; 4],
    stubble: [f32; 4],
    emotions: [[f32; 4]; 2],
}

/// The RGBA8 pixels of a face's diffuse after [`face_texel`].
fn skin_pixels(diffuse: &[u8], size: (u32, u32), maps: &FaceMaps, tint: &HeadTint) -> Vec<u8> {
    let mut out = diffuse.to_vec();
    let (w, h) = (size.0 as usize, size.1 as usize);
    if w == 0 || h == 0 || diffuse.len() < w * h * 4 {
        return out;
    }
    let old_skin = std::env::var_os("ORIGINS_NO_FACE_SKIN").is_some();
    let read = |layer: &Option<Arc<Layer>>, x: usize, y: usize| {
        layer.as_ref().map_or([0.0; 4], |l| l.texel(x, y, w, h))
    };
    par_rows(&mut out, w, h, |first, band| {
        for (dy, line) in band.chunks_mut(w * 4).enumerate() {
            let y = first + dy;
            for x in 0..w {
                let at = (y * w + x) * 4;
                let d =
                    [diffuse[at], diffuse[at + 1], diffuse[at + 2]].map(|v| f32::from(v) / 255.0);
                let texels = FaceTexels {
                    mask: read(&maps.mask, x, y),
                    age: maps.age.as_ref().map(|l| {
                        let t = l.texel(x, y, w, h);
                        [t[0], t[1], t[2]]
                    }),
                    tattoo: read(&maps.tattoo, x, y),
                    stubble: read(&maps.stubble, x, y),
                    emotions: [read(&maps.emotions[0], x, y), read(&maps.emotions[1], x, y)],
                };
                let c = if old_skin {
                    // Harness: `ORIGINS_NO_FACE_SKIN=1` is the skin of pass 286 (the tint by the mask's alpha only)
                    let skin = tint.colours[TNT_DIFFUSE_A];
                    std::array::from_fn(|c| d[c] * (1.0 + texels.mask[3] * (skin[c] - 1.0)))
                } else {
                    face_texel(d, &texels, &tint.colours, tint.face.as_deref())
                };
                for channel in 0..3 {
                    line[x * 4 + channel] = (c[channel] * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    });
    out
}

/// The layers of a face draw: the material's tint mask (and, for the head's own `hed` material, its
/// emotion masks and brow stubble), the morph's age map and tattoo mask. A layer that does not read is
/// left off.
fn face_maps(rm: &ResMan, material: &str, tint: &HeadTint) -> FaceMaps {
    let data = filetype::from_extension("mao").and_then(|mao| {
        let name = material.strip_suffix(".mao").unwrap_or(material);
        MaterialData::parse(&rm.get(name, mao).ok()?).ok()
    });
    let slot = |slot: &str| {
        let name = data
            .as_ref()?
            .textures
            .get(slot)
            .filter(|n| !n.is_empty())?;
        layer(rm, name)
    };
    let named = |name: Option<&String>| layer(rm, name?);
    let head = material.to_ascii_lowercase().contains("hed");
    let face = tint.face.as_deref().filter(|_| head);
    FaceMaps {
        mask: slot(TINT_MASK_SLOT),
        age: face.and_then(|f| named(f.age_diffuse.as_ref())),
        tattoo: face.and_then(|f| named(f.tattoo_mask.as_ref())),
        stubble: head.then(|| slot("mml_tBrowStubble")).flatten(),
        emotions: [
            head.then(|| slot("mml_tEmotionsMask0")).flatten(),
            head.then(|| slot("mml_tEmotionsMask1")).flatten(),
        ],
        age_normal: face.and_then(|f| named(f.age_normal.as_ref())),
        emotions_normal: head.then(|| slot("mml_tEmotionsNormal")).flatten(),
        stubble_normal: head.then(|| slot("mml_tBrowStubbleNormal")).flatten(),
    }
}

/// The layer of the texture `name` (a resref, with or without its `.dds`), if the install has it.
/// Every face of an area reads the same few maps (the masks of its material, the morph's age map),
/// so each is decoded once for the run: a 30-creature area decoded them hundreds of times
/// (pass 802, `sample` of the Denerim market load).
fn layer(rm: &ResMan, name: &str) -> Option<Arc<Layer>> {
    static CACHE: Mutex<Option<HashMap<String, Option<Arc<Layer>>>>> = Mutex::new(None);
    let name = name.strip_suffix(".dds").unwrap_or(name);
    let key = name.to_ascii_lowercase();
    if let Some(hit) = CACHE
        .lock()
        .ok()
        .and_then(|c| c.as_ref()?.get(&key).cloned())
    {
        return hit;
    }
    let made = viewer::assets::decode_texture(rm, name)
        .ok()
        .and_then(|t| Layer::of(&t))
        .map(Arc::new);
    if let Ok(mut cache) = CACHE.lock() {
        cache
            .get_or_insert_with(HashMap::default)
            .insert(key, made.clone());
    }
    made
}

/// The tint mask of an eye's or face's material (`mml_tTintMask` of its MAO), decoded, if it has one.
fn tint_mask(rm: &ResMan, material: &str) -> Option<Texture> {
    let mao = filetype::from_extension("mao")?;
    let name = material.strip_suffix(".mao").unwrap_or(material);
    let bytes = rm.get(name, mao).ok()?;
    let data = MaterialData::parse(&bytes).ok()?;
    let mask = data
        .textures
        .get(TINT_MASK_SLOT)
        .filter(|n| !n.is_empty())?;
    let mask = mask.strip_suffix(".dds").unwrap_or(mask);
    viewer::assets::decode_texture(rm, mask).ok()
}

/// A colour channel multiplied by a tint factor, clamped to a byte.
fn scale_channel(value: f32, factor: f32) -> u8 {
    (value * factor).round().clamp(0.0, 255.0) as u8
}

/// `<prefix>_<ModelType>_<ModelSubType><ModelVariation>`, as `Creature::createModelPart`.
fn part_name(prefix: &str, part: &Row<'_>) -> Option<String> {
    if part.is_empty("ModelType") || part.is_empty("ModelSubType") {
        return None;
    }
    Some(format!(
        "{prefix}_{}_{}{}",
        part.string("ModelType"),
        part.string("ModelSubType"),
        part.string("ModelVariation")
    ))
}

/// The ani a creature of this row is posed with, or `None` for a bind pose.
fn idle_ani(rm: &ResMan, row: &Row<'_>, humanoid_body: bool) -> Option<String> {
    let tree = row.string("ModelTree");
    if tree.is_empty() || tree.eq_ignore_ascii_case(HUMANOID_TREE) {
        let humanoid = humanoid_body || row.int("PlayHumanoidAnimations") == 1;
        // The `pause` state of the humanoid tree (`mh_m.p`), like every other tree; the
        // cutscene idle is only the fallback
        return humanoid.then(|| {
            anb_state(rm, HUMANOID_TREE, IDLE_STATE).unwrap_or_else(|| HUMANOID_IDLE.to_owned())
        });
    }
    anb_state(rm, tree, IDLE_STATE)
}

/// The ani of state `state` in animation tree `tree` (an ANB resref, with or without its
/// extension), if the tree has that state with an ani.
pub fn anb_state(rm: &ResMan, tree: &str, state: &str) -> Option<String> {
    anb_states(rm, tree)?.remove(&state.to_ascii_lowercase())
}

/// Every state of animation tree `tree` that has an ani, by lower-case state name. `None` if the
/// tree is not in the install. The tree's blend nodes (states with no ani) are left out.
pub fn anb_states(rm: &ResMan, tree: &str) -> Option<HashMap<String, String>> {
    let (name, extension) = match tree.rsplit_once('.') {
        Some((name, extension @ ("anb" | "cub" | "dlb"))) => (name, extension),
        _ => (tree, "anb"),
    };
    let data = rm.get(name, filetype::from_extension(extension)?).ok()?;
    let gff = Gff4::parse(data).ok()?;
    let states = gff.top_level().get_struct_list(ANB_STATES).ok()??;
    Some(
        states
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let name = s.get_string(ANB_STATE_NAME).ok().flatten()?;
                let ani = s.get_string(ANB_STATE_ANI).ok().flatten()?;
                (!ani.is_empty()).then(|| (name.to_ascii_lowercase(), ani))
            })
            .collect(),
    )
}

/// Where a weapon hangs on its host's skeleton.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AttachPoint {
    /// The attach node's bind pose, from the root of the host model. The vertices of a model are
    /// in its bind pose, so this is the weapon's place in the host's space.
    pub bind: Mat4,
    /// The skin bone the node hangs from: the nearest bone above it. `None` if no bone is above
    /// it, as for the hip nodes, which hang from the root.
    pub bone: Option<usize>,
}

/// The attach point of `node` on `skeleton` (its name, case-insensitive). `None` if the skeleton
/// has no node of that name.
pub fn attach_point(skeleton: &Skeleton, node: &str) -> Option<AttachPoint> {
    let index = skeleton
        .nodes
        .iter()
        .position(|n| n.name.eq_ignore_ascii_case(node))?;
    let mut bind = Mat4::IDENTITY;
    let mut bone = None;
    let mut current = Some(index);
    while let Some(i) = current {
        let n = &skeleton.nodes[i];
        bind = Mat4::from_cols_array(&transform_matrix(&n.bind)) * bind;
        if i != index && bone.is_none() {
            bone = n.bone;
        }
        current = n.parent;
    }
    Some(AttachPoint { bind, bone })
}

/// The skeleton node a crust hook hangs from, for a creature whose models have no node of the
/// hook's name. The humanoid armour and naked models name their hooks `CrustHookN` under these
/// bones (`hm_arm_nuda_0`, `hm_arm_hvya_0`, `df_arm_lgtd_0`: the hook of body part B hangs from B's
/// bone). The lower-arm hooks (9 and 13, body parts 12 and 16) are in no model read, so their bones
/// are a guess (the elbow).
pub fn crust_hook_bone(hook: &str) -> Option<&'static str> {
    Some(match hook.to_ascii_lowercase().as_str() {
        // The cast hooks (body parts "Right Cast" and "Left Cast") are in the gloves' models under no bone: a static
        // point in the bind pose, 0.5 m to the side of the creature. They follow the wrist bones (the armour's hand bones).
        "crusthook2" => "RightWrist",
        "crusthook3" => "LeftWrist",
        "crusthook1" => "Chest1",
        "crusthook4" => "Root",
        "crusthook5" => "Chest",
        "crusthook6" => "LowerBack",
        "crusthook7" => "RightCollar",
        "crusthook8" => "RightShoulder",
        "crusthook9" => "RightElbow",
        "crusthook11" => "LeftCollar",
        "crusthook12" => "LeftShoulder",
        "crusthook13" => "LeftElbow",
        "crusthook15" => "RightHip",
        "crusthook18" => "LeftHip",
        _ => return None,
    })
}

/// A weapon placed on a creature: its handle in the builder, the handle of the model it hangs
/// from, and where.
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponPlacement {
    pub handle: usize,
    /// The handle of the model whose skeleton has the attach node. The weapon follows that model's
    /// pose, from its palette.
    pub host: usize,
    pub point: AttachPoint,
    /// The creature's placement, which the weapon shares.
    pub placement: Mat4,
    /// Whether this is the copy that hangs on the back or the hip (shown out of combat), not the
    /// one in the hand.
    pub sheathed: bool,
    /// The weapon's model and the hand slot of its item (`SLOT_MAIN_HAND` or `SLOT_OFF_HAND`).
    pub model: String,
    pub slot: u32,
    /// The tint of the item's material (see [`Weapon::tint`]), applied by [`tint_weapons`].
    pub tint: Option<ArmourTint>,
    /// The item's heraldry (see [`Weapon::heraldry`]), applied by [`tint_weapons`].
    pub heraldry: Option<String>,
}

/// The crust hooks of a placed weapon: a weapon's own model carries hook nodes (`CrustHook9` of
/// `w_axe_ax01a_0`, body part 1, 0.52 m up the head), and a crust the item makes is bound to them by body
/// part (pass 315, the exe matches the nodes by field 6235, never by name). The weapon follows its host's
/// palette like the skinned models, so a hook's world transform is
/// `placement * palette[host pose, bone] * bind * hook`.
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponHooks {
    /// The hand slot of the weapon's item (see [`WeaponPlacement::slot`]) and whether this is the sheathed copy.
    pub slot: u32,
    pub sheathed: bool,
    /// The handle of the model the weapon hangs from (resolved to its pose by the scene builder), the pose's
    /// index in `Scene::poses` once it is built, and the bone the attach node hangs from.
    pub host: usize,
    pub pose: Option<usize>,
    pub bone: Option<usize>,
    /// The attach node's bind transform on its host, and each hook of the weapon's model (its body part and
    /// its bind transform from the model's root).
    pub bind: Mat4,
    pub hooks: Vec<(u32, Mat4)>,
    /// The weapon's trail node (`wtrl`) with its bind transform from the model's root, if it has one.
    pub trail: Option<(Mat4, render::model_dragonage::WeaponTrail)>,
    pub(crate) bowstring: Option<crate::bowstring::Bowstring>,
}

/// The crust hooks of the weapon `placed` (see [`WeaponHooks`]); no hooks if its model has none.
pub fn weapon_hooks(rm: &ResMan, placed: &WeaponPlacement) -> WeaponHooks {
    fn walk(
        node: &render::model_dragonage::ModelNode,
        parent: Mat4,
        out: &mut Vec<(u32, Mat4)>,
        trail: &mut Option<(Mat4, render::model_dragonage::WeaponTrail)>,
    ) {
        let local = Mat4::from_rotation_translation(
            glam::Quat::from_array(node.rotation),
            Vec3::from(node.position),
        );
        let world = parent * local;
        if let Some(part) = node.crust_part {
            out.push((part, world));
        }
        if let Some(t) = &node.trail {
            trail.get_or_insert((world, t.clone()));
        }
        for child in &node.children {
            walk(child, world, out, trail);
        }
    }
    let mut hooks = Vec::new();
    let mut trail = None;
    if let Ok(model) = viewer::assets::load_nodes(rm, &placed.model) {
        for root in &model.roots {
            walk(root, Mat4::IDENTITY, &mut hooks, &mut trail);
        }
    }
    WeaponHooks {
        slot: placed.slot,
        sheathed: placed.sheathed,
        host: placed.host,
        pose: None,
        bone: placed.point.bone,
        bind: placed.point.bind,
        hooks,
        trail,
        bowstring: None,
    }
}

/// Place the weapons of a creature with the builder. A weapon hangs from the first of the
/// creature's models (`names`, with their `handles`) whose skeleton has its attach node. A weapon
/// that no model has is left out, with a warning.
///
/// The weapon is first placed at its bind pose, `placement * bind`, so the scene's bounds are right.
/// [`pin_weapons`] then makes it follow the host's pose, once the scene is built.
pub fn place_weapons(
    rm: &ResMan,
    builder: &mut SceneBuilder<'_>,
    names: &[String],
    handles: &[usize],
    placement: Mat4,
    weapons: &[Weapon],
    warnings: &mut Vec<String>,
) -> Vec<WeaponPlacement> {
    let mut placed = Vec::new();
    for weapon in weapons {
        let nodes = std::iter::once((weapon.node.as_str(), false))
            .chain(weapon.wear_node.as_deref().map(|n| (n, true)));
        for (node, sheathed) in nodes {
            let found = names.iter().zip(handles).find_map(|(name, &host)| {
                let skeleton = load_skeleton(rm, name).ok().flatten()?;
                Some((host, attach_point(&skeleton, node)?))
            });
            let Some((host, point)) = found else {
                // A skeleton without the hook leaves the weapon unattached and says nothing (pass 792, GUESSED: the
                // original's hook lookup is not read; the install's `cn_bdy_reva` has no Prop03 for its shield). The
                // node dump of `ORIGINS_DUMP_NODES` still reports it.
                if !sheathed && std::env::var_os("ORIGINS_DUMP_NODES").is_some() {
                    let mut text = format!(
                        "weapon {}: no node {} among the creature's models",
                        weapon.model, node
                    );
                    // ORIGINS_DUMP_NODES=1: the node names of each model, to see what the skeleton calls the hand
                    for name in names {
                        if let Some(skeleton) = load_skeleton(rm, name).ok().flatten() {
                            let nodes: Vec<&str> =
                                skeleton.nodes.iter().map(|n| n.name.as_str()).collect();
                            text.push_str(&format!("\n  {name}: {}", nodes.join(" ")));
                        }
                    }
                    warnings.push(text);
                }
                continue;
            };
            let handle = builder.model(&weapon.model, placement * point.bind, None);
            placed.push(WeaponPlacement {
                handle,
                host,
                point,
                placement,
                sheathed,
                model: weapon.model.clone(),
                slot: weapon.slot,
                tint: weapon.tint.clone(),
                heraldry: weapon.heraldry.clone(),
            });
        }
    }
    placed
}

/// Tint the placed weapons by their items' materials, as the worn armour is (see
/// [`apply_armour_tint`]). `weapon1.psh` samples the same tint mask with the same
/// `mml_vTintMaskColours` as `ch1armtnt.psh` (pass 328), so the iron of a weapon is the `.tnt` of
/// its material, not the untinted steel of the diffuse (the original's blades are blue-grey).
pub fn tint_weapons(
    scene: &mut Scene,
    placed: &[Placed],
    weapons: &[WeaponPlacement],
    cache: &mut ArmourCache,
    rm: &ResMan,
) {
    for weapon in weapons {
        let draws = placed[weapon.handle].draws.clone();
        if let Some(tint) = &weapon.tint {
            apply_armour_tint(scene, draws.clone(), tint, cache, rm);
        }
        if let Some(heraldry) = &weapon.heraldry {
            apply_heraldry(scene, draws, heraldry, cache, rm);
        }
    }
}

/// Lay the heraldry texture `name` over the diffuse of the weapon draws in `draws`, as `weapon1.psh` does: the
/// heraldry is read at `(u, 2 v)` (it covers the top half of the item's texture, a shield's face), and the colour is
/// `h.a * diffuse + (1 - h.a) * h.rgb`, after the tint. Slot_7's Alistair carries a whitewood shield with heraldry 9, the
/// Dalish tree, which the original shows and the port drew bare.
/// ponytail: the heraldry's sampler is taken as clamped (the lower half reads its bottom row, alpha 1 there); the
/// specular, which the shader scales by `h.a`, is left as it is.
pub fn apply_heraldry(
    scene: &mut Scene,
    draws: Range<usize>,
    name: &str,
    cache: &mut ArmourCache,
    rm: &ResMan,
) {
    let mut heraldry: Option<Option<Texture>> = None;
    for index in draws {
        let diffuse = scene.draws[index].diffuse;
        if diffuse <= WATER_TEXTURE || !weapon_material(rm, &scene.draws[index].material) {
            continue;
        }
        let key = (diffuse, String::new(), format!("heraldry:{name}"), false);
        let new = match cache.get(&key) {
            Some(&new) => new,
            None => {
                let Some(h) = heraldry
                    .get_or_insert_with(|| viewer::assets::decode_texture(rm, name).ok())
                    .as_ref()
                else {
                    return;
                };
                let source = &scene.textures[diffuse];
                let rgba = lay_heraldry(&source.pixels(), (source.width, source.height), h);
                let texture = retextured(source, format!("{}+{name}", source.name), rgba);
                scene.textures.push(texture);
                cache.insert(key, scene.textures.len() - 1);
                scene.textures.len() - 1
            }
        };
        scene.draws[index].diffuse = new;
    }
}

/// Whether the draw's material runs `Weapon.mat` (the one that reads `smpHeraldry`).
fn weapon_material(rm: &ResMan, material: &str) -> bool {
    let Some(mao) = filetype::from_extension("mao") else {
        return false;
    };
    let name = material.strip_suffix(".mao").unwrap_or(material);
    rm.get(name, mao)
        .ok()
        .and_then(|data| MaterialData::parse(&data).ok())
        .is_some_and(|data| data.material.eq_ignore_ascii_case("weapon.mat"))
}

/// The pixels of a diffuse of `size` with the heraldry `h` laid over them (see [`apply_heraldry`]).
fn lay_heraldry(pixels: &[u8], size: (u32, u32), h: &Texture) -> Vec<u8> {
    let hp = h.pixels();
    let (w, ht) = (size.0 as usize, size.1 as usize);
    let (hw, hh) = (h.width as usize, h.height as usize);
    let mut out = pixels.to_vec();
    if hw == 0 || hh == 0 || hp.len() < hw * hh * 4 || out.len() < w * ht * 4 {
        return out;
    }
    for y in 0..ht {
        let hy = (2 * y * hh / ht).min(hh - 1);
        for x in 0..w {
            let at = (y * w + x) * 4;
            let m = (hy * hw + x * hw / w) * 4;
            let a = f32::from(hp[m + 3]) / 255.0;
            for c in 0..3 {
                let v = a * f32::from(pixels[at + c]) + (1.0 - a) * f32::from(hp[m + c]);
                out[at + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Make the placed weapons follow their hosts' poses. A weapon whose host is posed, and whose
/// attach node is above a bone, is skinned to that bone's entry of the host's palette: its
/// vertices are moved to the bind pose of the host, and its draws take the placement, as the
/// skinned models do. Other weapons keep the bind pose they were placed with.
pub fn pin_weapons(scene: &mut Scene, placed: &[Placed], weapons: &[WeaponPlacement]) {
    for weapon in weapons {
        let Some(bone) = weapon.point.bone else {
            continue;
        };
        let Some(pose) = placed[weapon.host].pose else {
            continue;
        };
        let joint = scene.poses[pose].base + bone;
        let draws = placed[weapon.handle].draws.clone();
        pin_draws(scene, draws, weapon.placement, joint);
    }
}

/// Skin the draws in `draws` to palette entry `joint`. Each draw's transform is `placement * local`,
/// where `local` is the weapon's bind pose in the host's space; the vertices take `local`, and the
/// transform takes the placement, so the skin applies between the two.
fn pin_draws(scene: &mut Scene, draws: Range<usize>, placement: Mat4, joint: usize) {
    if placement.determinant().abs() < 1e-12 {
        return;
    }
    let inverse = placement.inverse();
    for draw in &mut scene.draws[draws] {
        let local = inverse * draw.transform;
        for v in &mut draw.vertices {
            v.position = local.transform_point3(Vec3::from(v.position)).to_array();
            v.normal = local.transform_vector3(Vec3::from(v.normal)).to_array();
        }
        draw.influences = Some(vec![
            Influence {
                joints: [joint as u32, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            };
            draw.vertices.len()
        ]);
        draw.transform = placement;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn ammunition_uses_its_authored_quiver_and_back_attachment() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").unwrap());
        let (rm, _) = aurora::dao::index_dao_with_names(&game).unwrap();
        let mut sheets = Sheets::new(&rm);
        for (resref, model) in [("gen_im_arrow", "w_qui_qu01a"), ("gen_im_bolt", "w_qui_bt01a")] {
            let quiver = weapon_of_item(&rm, &mut sheets, resref, "WearL", 2, None).expect("authored quiver");
            assert_eq!(quiver.model, model);
            assert_eq!(quiver.node, "Prop06");
            assert!(weapon_of_item(&rm, &mut sheets, resref, "WieldR", 2, None).is_none());
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn live_equipment_covers_humanoid_model_slots_and_nonvisual_accessories() {
        use dragonage::rules::items::slot;
        use dragonage::screens_backend::inventory::{apply, Command, View};
        use dragonage::world::World;

        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let (rm, names) = aurora::dao::index_dao_with_names(&game).unwrap();
        let rm = Arc::new(rm);
        let campaigns = dragonage::campaigns::Campaigns::discover(&game);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let mut world = World::new(rm.clone());
        world.set_resource_names(&names);
        world.load_module(campaign).unwrap();
        let hero = world.create_fake_pc();
        world.enter_module(hero);
        let mut base = crate::area_scene::hero_blueprint(&rm).unwrap();
        base.appearance_data.as_mut().unwrap().gender = Some(2);
        let mut sheets = Sheets::new(&rm);
        let mut models = |world: &World| {
            let mut creature = base.clone();
            creature.equipped = world.equipment_of(hero);
            creature_models(&rm, &mut sheets, &creature, false).unwrap()
        };
        let mut removable = Vec::new();
        for (slot, item) in [
            (slot::CHEST, "gen_im_arm_cht_hvy_cer"),
            (slot::GLOVES, "gen_im_arm_glv_hvy_cer"),
            (slot::BOOTS, "gen_im_arm_bot_hvy_cer"),
            (slot::HEAD, "gen_im_arm_hel_mas_tmp"),
        ] {
            let before = models(&world);
            let id = world.wear_item_of(hero, item, Some(slot)).expect(item);
            let current = models(&world);
            assert_ne!(before.names, current.names, "{item} changes a drawn part");
            removable.push((slot, id));
        }
        for (slot, item) in [
            (slot::MAIN_HAND, "gen_im_wep_mel_lsw_lsw"),
            (slot::OFF_HAND, "gen_im_arm_shd_kit_eam"),
            (slot::RANGED_AMMO, "gen_im_arrow"),
        ] {
            let id = world.wear_item_of(hero, item, Some(slot)).expect(item);
            let current = models(&world);
            assert!(current.weapons.iter().any(|weapon| weapon.slot == slot), "{item}");
            removable.push((slot, id));
        }
        let with_models = models(&world);
        for (slot, item) in [
            (slot::RING1, "gen_im_acc_rng_age"),
            (slot::RING2, "gen_im_acc_rng_age"),
            (slot::NECK, "gen_im_acc_amu_am10"),
            (slot::BELT, "gen_im_acc_blt_and"),
        ] {
            let id = world.wear_item_of(hero, item, Some(slot)).expect(item);
            let current = models(&world);
            assert_eq!(current.names, with_models.names, "{item} has no model variation");
            assert_eq!(current.weapons.len(), with_models.weapons.len(), "{item}");
            removable.push((slot, id));
        }

        let view = View { owner: hero, container: None };
        apply(&mut world, view, Command::SwitchWeaponSet);
        assert!(models(&world).weapons.is_empty(), "the empty set has no attachments");
        apply(&mut world, view, Command::SwitchWeaponSet);
        assert_eq!(models(&world).weapons.len(), 3);
        for (slot, item) in removable {
            let result = apply(&mut world, view, Command::Unequip { item });
            assert!(!world.equipment_of(hero).iter().any(|piece| piece.slot == slot), "{result}");
        }
        assert!(models(&world).weapons.is_empty());
        eprintln!("verified 7 drawn slots, 4 nonvisual slots, both weapon sets, and unequip");
    }

    /// `weapon1.psh` lays the heraldry over the diffuse: read at `(u, 2 v)`, so its rows cover the top half of the
    /// item's texture, and the colour is `h.a * diffuse + (1 - h.a) * h.rgb`. A transparent heraldry pixel (alpha 1)
    /// keeps the wood; an opaque one (alpha 0) is the heraldry's colour; the lower half takes the heraldry's last row.
    #[test]
    #[ignore = "needs the registered Stone Prisoner game data"]
    fn registered_shale_uses_the_same_appearance_sheet_in_play_and_combat() {
        let dir = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("set DAO_PATH"));
        let campaigns = dragonage::campaigns::Campaigns::discover(&dir);
        let campaign = campaigns.campaign("Single Player").unwrap();
        let (resources, _) = campaigns.mount(&dir, campaign).unwrap();
        let shale = crate::area_scene::blueprint_creature(&resources, "shale_new").unwrap();
        let mut sheets = Sheets::new(&resources);
        let models = creature_models(&resources, &mut sheets, &shale, false).unwrap();
        assert!(models
            .names
            .iter()
            .any(|name| name.eq_ignore_ascii_case("CN_BDY_SHLa")));
        assert!(model_exists(&resources, "CN_BDY_SHLa"));
        let rules = dragonage::rules::Tables::load(&resources);
        assert_eq!(rules.combat_trees[&10100].to_lowercase(), "c_shale_cbt");
    }

    #[test]
    fn the_heraldry_covers_the_top_half_where_its_alpha_is_low() {
        let wood = [100u8, 60, 20, 255];
        let pixels: Vec<u8> = wood.repeat(4);
        // A 1x2 heraldry: the top row a white crest (alpha 0), the bottom row clear (alpha 255).
        let h = Texture {
            name: "h".into(),
            width: 1,
            height: 2,
            rgba: vec![255, 255, 255, 0, 0, 0, 0, 255],
            compressed: None,
        };
        let out = lay_heraldry(&pixels, (2, 2), &h);
        // Row 0 of the 2x2 diffuse reads heraldry row 0 (the crest), row 1 reads row 2 * 1 = 2, clamped to 1.
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);
        assert_eq!(&out[8..12], &wood);
    }

    #[test]
    fn crust_hooks_map_to_their_armour_bones_by_name() {
        assert_eq!(crust_hook_bone("CrustHook7"), Some("RightCollar"));
        assert_eq!(crust_hook_bone("crusthook18"), Some("LeftHip"));
        assert_eq!(crust_hook_bone("CrustHook4"), Some("Root"));
        // The cast hooks follow the wrists (pass 291: their nodes in the gloves hang from no bone)
        assert_eq!(crust_hook_bone("CrustHook2"), Some("RightWrist"));
        assert_eq!(crust_hook_bone("CrustHook3"), Some("LeftWrist"));
        // A hook the table does not know (a number the crust models do not use) maps to nothing
        assert_eq!(crust_hook_bone("CrustHook19"), None);
        assert_eq!(crust_hook_bone("Fire_RUpArm"), None);
    }

    #[test]
    fn attach_point_is_the_node_and_its_nearest_bone() {
        use render::anim_dragonage::{SkeletonNode, Transform, MAT4_IDENTITY};
        let node = |name: &str, parent, bone, translation: Vec3| SkeletonNode {
            name: name.to_owned(),
            parent,
            bone,
            crust_part: None,
            bind: Transform {
                translation: translation.to_array(),
                ..Transform::default()
            },
        };
        // Root (no bone) -> Wrist (bone 3, moved by x 1) -> Prop01 (moved by y 2),
        // and Root -> Prop05, which hangs from no bone.
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes: vec![
                node("Root", None, None, Vec3::ZERO),
                node("Wrist", Some(0), Some(3), Vec3::X),
                node("Prop01", Some(1), None, Vec3::Y * 2.0),
                node("Prop05", Some(0), None, Vec3::Z),
            ],
            bone_nodes: vec![1],
            inverse_bind: vec![MAT4_IDENTITY],
        };

        let hand = attach_point(&skeleton, "prop01").expect("the hand node exists");
        assert_eq!(hand.bone, Some(3));
        assert!(hand
            .bind
            .abs_diff_eq(Mat4::from_translation(Vec3::new(1.0, 2.0, 0.0)), 1e-6));

        let hip = attach_point(&skeleton, "Prop05").expect("the hip node exists");
        assert_eq!(hip.bone, None);
        assert!(hip.bind.abs_diff_eq(Mat4::from_translation(Vec3::Z), 1e-6));

        assert_eq!(attach_point(&skeleton, "Prop99"), None);
    }

    #[test]
    fn weapon_parts_give_the_attach_node() {
        let parts = Table::parse(
            b"2DA V2.0\n\n   ID Label                  AttachNode WeaponOffset\n\
              0  0      Invalid                ****       0\n\
              1  1      CUT                    ****       0\n\
              14 14     \"right hand\"           Prop01     0\n\
              16 16     \"left lower arm\"      Prop03     0\n",
        )
        .expect("a 2DA table");
        assert_eq!(attach_node_of(&parts, 14).as_deref(), Some("Prop01"));
        assert_eq!(attach_node_of(&parts, 16).as_deref(), Some("Prop03"));
        assert_eq!(attach_node_of(&parts, 1), None);
        assert_eq!(attach_node_of(&parts, 2), None);
    }

    #[test]
    fn tint_files_have_a_class_by_name() {
        assert_eq!(TintClass::of_file("t1_skn_004"), Some(TintClass::Skin));
        assert_eq!(TintClass::of_file("t3_eye_hzl"), Some(TintClass::Eyes));
        assert_eq!(TintClass::of_file("t3_har_dbl"), Some(TintClass::Hair));
        assert_eq!(TintClass::of_file("t1_stb_lbr"), None);
    }

    #[test]
    fn tint_classes_match_their_draws() {
        assert!(TintClass::Hair.matches("PN_HAR_ALL"));
        assert!(TintClass::Hair.matches("PM_BRD_ALL"));
        assert!(!TintClass::Hair.matches("pm_arm_medd"));
        assert!(TintClass::Eyes.matches("pn_eye_nrma"));
        assert!(TintClass::Skin.matches("uh_hed_masa"));
        assert!(TintClass::Skin.matches("PN_HAR_BLD"));
        assert!(!TintClass::Hair.matches("PN_HAR_BLD"));
        assert!(!TintClass::Skin.matches("pm_arm_medd"));
        assert!(!TintClass::Hair.matches("pn_glv_medd"));
        // A beard is hair-tinted, and the beard's model name has no skin word in it
        assert!(TintClass::Hair.matches("DM_BRD_B6A_0"));
        assert!(!TintClass::Skin.matches("DM_BRD_B6A_0"));
        assert!(!TintClass::Eyes.matches("DM_BRD_B6A_0"));
    }

    #[test]
    fn tint_channels_are_clamped() {
        assert_eq!(scale_channel(200.0, 0.5), 100);
        assert_eq!(scale_channel(200.0, 2.0), 255);
        assert_eq!(scale_channel(10.0, 0.0), 0);
    }

    /// The install's companion morphs name their own face and eye textures (Pass 288: the port drew
    /// the model's default eye, `pn_eye_nrma`, on Morrigan and Sten, and the young face on Wynne).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_companions_morphs_set_their_own_eyes_and_faces_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let tints = |name: &str| {
            let morph = morph(&rm, name).unwrap_or_else(|| panic!("{name} parses"));
            node_tints(&morph.styled_nodes())
        };
        let of = |tints: &[HeadTint], class| tints.iter().find(|t| t.class == class).cloned();
        let morrigan = tints("hf_genfl_morrigan");
        let eyes = of(&morrigan, TintClass::Eyes).expect("Morrigan's eyes");
        assert_eq!(eyes.diffuse.as_deref(), Some("pn_eye_mora_0d"));
        assert_eq!(eyes.colours[TNT_DIFFUSE_OPACITY], [0.0; 3]);
        let face = of(&morrigan, TintClass::Skin).expect("Morrigan's face");
        assert_eq!(face.diffuse.as_deref(), Some("uh_hed_fema_0d"));
        assert_eq!(face.colours[TNT_DIFFUSE_A], [0.91, 0.79, 0.75]);
        let sten = tints("qm_genfl_sten");
        assert_eq!(
            of(&sten, TintClass::Eyes).unwrap().diffuse.as_deref(),
            Some("pn_eye_stna_0d")
        );
        let wynne = tints("hf_genfl_wynne");
        assert_eq!(
            of(&wynne, TintClass::Skin).unwrap().diffuse.as_deref(),
            Some("uh_hed_olda_0d")
        );
        let loghain = tints("hm_genfl_loghain");
        assert_eq!(
            of(&loghain, TintClass::Skin).unwrap().diffuse.as_deref(),
            Some("uh_hed_quna_0d")
        );
    }

    /// The colours of `t3_arm_drb.tnt` (the hero's dragonbone armour), rgba in label order.
    fn dragonbone() -> [[f32; 4]; TNT_COLOURS] {
        [
            [0.1568, 0.1088, 0.1632, 1.0],
            [0.1372, 0.0952, 0.1428, 1.0],
            [0.0912, 0.0528, 0.0912, 1.0],
            [0.5184, 0.1728, 0.0648, 1.0],
            [0.6208, 0.2813, 0.3007, 1.0],
            [0.2816, 0.1856, 0.2304, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [1.099, 1.429, 1.099, 0.0],
            [1.143, 1.077, 0.681, 0.0],
        ]
    }

    /// Pass 295: `ch1armtnt.psh` mixes the diffuse towards `a.r DiffuseR + a.g DiffuseG + a.b DiffuseB`
    /// by `a.r + a.g + a.b`, `a` the tint mask times the diffuse opacity. A white armour texel under
    /// a red mask texel becomes the tint's red colour (times the opacity), a texel under a black mask
    /// is untouched, and the opacity's alpha lets `DiffuseA` scale the diffuse by the mask's alpha.
    #[test]
    fn an_armour_texel_is_mixed_towards_its_tint_by_the_mask() {
        let colours = dragonbone();
        let white = [1.0; 3];
        let red = armour_diffuse(white, [1.0, 0.0, 0.0, 0.0], &colours);
        // a = 1.099 mask: s = 1.099, the tint is 1.099 DiffuseR: white + s (a tint - white)
        for c in 0..3 {
            let tint = colours[TNT_DIFFUSE_R][c];
            assert!(
                (red[c] - (1.0 + 1.099 * (1.099 * tint - 1.0))).abs() < 1e-5,
                "{red:?}"
            );
        }
        assert!(red[0] < 0.2 && red[1] < 0.2, "dragonbone is dark: {red:?}");
        assert_eq!(
            armour_diffuse([0.4, 0.5, 0.6], [0.0; 4], &colours),
            [0.4, 0.5, 0.6]
        );
        // The green channel takes DiffuseG, with its larger opacity
        let green = armour_diffuse(white, [0.0, 1.0, 0.0, 0.0], &colours);
        assert!(
            (green[0] - (1.0 + 1.429 * (1.429 * 0.1372 - 1.0))).abs() < 1e-4,
            "{green:?}"
        );
        // The mask's alpha scales the diffuse by DiffuseA only where the opacity's alpha is set
        let mut skin = dragonbone();
        skin[TNT_DIFFUSE_A] = [0.5, 0.5, 0.5, 1.0];
        skin[TNT_DIFFUSE_OPACITY] = [1.0, 1.0, 1.0, 1.0];
        let half = armour_diffuse([0.8; 3], [0.0, 0.0, 0.0, 1.0], &skin);
        assert!((half[0] - 0.4).abs() < 1e-6);
        assert_eq!(
            armour_diffuse([0.8; 3], [0.0, 0.0, 0.0, 1.0], &colours),
            [0.8; 3]
        );
    }

    /// Pass 295: the specular colour of an armour texel is its mask's rgb mixed towards
    /// `b.r SpecularR + b.g SpecularG + b.b SpecularB` by `b.r + b.g + b.b`, `b` the tint mask times the
    /// specular opacity: the red-masked parts of the dragonbone shine orange, as the original's.
    /// Steel's `SpecularR` is (3.1, 3.8, 5.2): the baked texture holds `colour / gain` in its bytes
    /// and the draw's gain brings it back, so the colour is not clamped at 1 (pass 295 open item 2).
    #[test]
    fn an_armours_specular_gain_is_its_largest_specular_colour() {
        let mut colours = [[0.0; 4]; TNT_COLOURS];
        colours[TNT_DIFFUSE_R + 3] = [3.1, 3.8, 5.2, 1.0];
        colours[TNT_DIFFUSE_G + 3] = [0.5, 0.5, 0.5, 1.0];
        assert_eq!(specular_gain(&colours), 5.2);
        // a tint whose specular colours are all below 1 needs no gain
        let mut dark = [[0.0; 4]; TNT_COLOURS];
        dark[TNT_DIFFUSE_R + 3] = [0.52, 0.17, 0.06, 1.0];
        assert_eq!(specular_gain(&dark), 1.0);
        // the tinted texel over the gain is a byte, and the gain restores it
        let mut opacity = [1.0; 4];
        opacity[3] = 0.0;
        colours[TNT_DIFFUSE_OPACITY + 1] = opacity;
        let tinted = armour_specular([0.3; 3], [1.0, 0.0, 0.0, 0.0], &colours);
        assert!(tinted[2] > 5.0, "the colour above 1 is made: {tinted:?}");
        let byte = (tinted[2] / 5.2 * 255.0).round() as u8;
        assert!((f32::from(byte) / 255.0 * 5.2 - tinted[2]).abs() < 0.02);
    }

    #[test]
    fn an_armour_specular_texel_takes_the_specular_tint_of_its_mask_channel() {
        let colours = dragonbone();
        let spec = armour_specular([0.3; 3], [1.0, 0.0, 0.0, 0.0], &colours);
        let s = 1.143;
        for c in 0..3 {
            let tint = colours[TNT_DIFFUSE_R + 3][c];
            assert!(
                (spec[c] - (0.3 + s * (s * tint - 0.3))).abs() < 1e-5,
                "{spec:?}"
            );
        }
        assert!(spec[0] > 2.0 * spec[2], "an orange shine: {spec:?}");
        assert_eq!(armour_specular([0.3; 3], [0.0; 4], &colours), [0.3; 3]);
    }

    /// Pass 295: the baked texture reads the mask by nearest texel at the picture's size, keeps the
    /// alpha and clamps to a byte.
    #[test]
    fn a_baked_armour_texture_follows_its_mask_and_keeps_the_alpha() {
        let colours = dragonbone();
        // 2 x 1 picture, white with alpha 200 and 100; the mask is red on the left, black on the right
        let pixels = [255, 255, 255, 200, 255, 255, 255, 100];
        let mask = Texture {
            name: "mask".into(),
            width: 2,
            height: 1,
            rgba: vec![255, 0, 0, 0, 0, 0, 0, 0],
            compressed: None,
        };
        let out = bake_armour(&pixels, (2, 1), &mask, |px, m| {
            armour_diffuse(px, m, &colours)
        });
        assert_eq!(out[3], 200);
        assert_eq!(out[7], 100);
        assert!(out[0] < 50, "tinted: {out:?}");
        assert_eq!(out[4..7], [255, 255, 255], "black mask, untouched");
    }

    /// Pass 295: a worn item's colour is the `TintFile` of its material's `materialtypes` row. The
    /// hero's dragonbone chest (`Material` 6) is `t3_arm_drb`, Loghain's (`Material` 3) `t3_arm_hst`,
    /// a blueprint with `Material` 0 has none.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn an_items_tint_is_its_materials_tint_file_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut sheets = Sheets::new(&rm);
        let tint = |resref: &str, sheets: &mut Sheets<'_>| {
            item_tint_file(&rm, sheets, resref, None).map(|f| f.to_ascii_lowercase())
        };
        assert_eq!(
            tint("gen_im_arm_cht_hvy_drb", &mut sheets).as_deref(),
            Some("t3_arm_drb.tnt")
        );
        assert_eq!(
            tint("gen_im_arm_cht_mas_log", &mut sheets).as_deref(),
            Some("t3_arm_hst.tnt")
        );
        assert_eq!(tint("gen_im_cth_com_g00", &mut sheets), None);
        let restored = item_tint_file(&rm, &mut sheets, "gen_im_arm_cht_hvy_drb", Some(3))
            .map(|file| file.to_ascii_lowercase());
        assert_eq!(restored.as_deref(), Some("t3_arm_hst.tnt"), "the saved material wins");

        let drb = armour_tint(&rm, "t3_arm_drb").expect("the dragonbone tint reads");
        assert_eq!(
            drb.colours[TNT_DIFFUSE_R][..3],
            [0.1568, 0.1088, 0.16319999]
        );
        assert_eq!(drb.colours[TNT_DIFFUSE_OPACITY], [1.099, 1.429, 1.099, 0.0]);
    }

    /// Pass 328: a weapon's tint mask takes its item's colours as the armour's does (`weapon1.psh`
    /// reads `smpTintMask` and `mml_vTintMaskColours`), and an untinted material does not.
    #[test]
    fn a_weapon_takes_its_items_tint_as_armour_does() {
        let weapon = MaterialData {
            material: "Weapon.mat".into(),
            ..MaterialData::default()
        };
        assert!(takes_item_tint(&weapon));
        let armour = MaterialData {
            default_semantic: "ArmourSkinTint".into(),
            ..MaterialData::default()
        };
        assert!(takes_item_tint(&armour));
        let character = MaterialData {
            material: "Character.mat".into(),
            ..MaterialData::default()
        };
        assert!(!takes_item_tint(&character));
    }

    /// Pass 328: the iron axe (Material 40, "Weapon, Iron") takes `T3_WPN_IRN.tnt`, a weapon's
    /// own tint file (`materialtypes`), where the armour rows take `T3_ARM_*`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_weapon_item_takes_its_material_tint_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut sheets = Sheets::new(&rm);
        let file = item_tint_file(&rm, &mut sheets, "gen_im_wep_mel_axe_axe", None)
            .map(|f| f.to_ascii_lowercase());
        assert_eq!(file.as_deref(), Some("t3_wpn_irn.tnt"));
        let tint = armour_tint(&rm, "t3_wpn_irn").expect("the iron weapon tint reads");
        assert_eq!(
            tint.colours[TNT_DIFFUSE_OPACITY][..3],
            [1.041, 1.425, 0.958]
        );
    }

    /// `tint_override.gda` is a table of `TintFile`s as `body_tints.gda` is, and wins over the body tint.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_tint_override_names_its_tint_file() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut sheets = Sheets::new(&rm);
        assert_eq!(
            tint_file_of(&mut sheets, 1, 0, 0).as_deref(),
            Some("Red.tnt")
        );
        assert_ne!(
            tint_file_of(&mut sheets, 0, 1, 0),
            None,
            "no override: the body tint"
        );
    }

    /// DUMP (pass 288): how far a morph's `FaceM1` vertices are from the model's head mesh.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_face_morph_distance() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        for (mor, model) in [
            ("hf_genfl_morrigan", "hf_uhm_basa_0"),
            ("hm_genfl_alistair", "hm_uhm_basa_0"),
            ("qm_genfl_sten", "qm_uhm_basa_0"),
            ("hf_genfl_wynne", "hf_uhm_basa_0"),
        ] {
            let morph = morph(&rm, mor).expect("morph");
            let scene = viewer::assets::load_model_scene(&rm, model).expect("model");
            let draw = &scene.draws[0];
            let face = morph
                .nodes
                .iter()
                .find(|n| n.name == "FaceM1")
                .expect("FaceM1");
            let eyes_node = morph
                .nodes
                .iter()
                .find(|n| n.name == "EyesM1")
                .expect("EyesM1");
            let eye_model = model.replace("uhm", "uem");
            let eye_scene = viewer::assets::load_model_scene(&rm, &eye_model).expect("eye model");
            let ed = &eye_scene.draws[0];
            if eyes_node.vertices.len() == ed.vertices.len() {
                let max = eyes_node
                    .vertices
                    .iter()
                    .zip(&ed.vertices)
                    .map(|(m, v)| {
                        ((m[0] - v.position[0]).powi(2)
                            + (m[1] - v.position[1]).powi(2)
                            + (m[2] - v.position[2]).powi(2))
                        .sqrt()
                    })
                    .fold(0.0f32, f32::max);
                println!(
                    "   eyes: max distance {max:.5} m ({} vertices)",
                    ed.vertices.len()
                );
            } else {
                println!(
                    "   eyes: morph {} mesh {}",
                    eyes_node.vertices.len(),
                    ed.vertices.len()
                );
            }
            println!(
                "{mor}: morph {} vertices, mesh {}",
                face.vertices.len(),
                draw.vertices.len()
            );
            if face.vertices.len() == draw.vertices.len() {
                let (mut sum, mut max) = (0.0f32, 0.0f32);
                for (m, v) in face.vertices.iter().zip(&draw.vertices) {
                    let d = ((m[0] - v.position[0]).powi(2)
                        + (m[1] - v.position[1]).powi(2)
                        + (m[2] - v.position[2]).powi(2))
                    .sqrt();
                    sum += d;
                    max = max.max(d);
                }
                println!(
                    "   mean distance {:.5} m, max {:.5} m",
                    sum / face.vertices.len() as f32,
                    max
                );
                println!(
                    "   first vertex morph {:?} mesh {:?}",
                    face.vertices[0], draw.vertices[0].position
                );
            }
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn hair_tint_preserves_packed_coverage_from_the_installed_model() {
        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").unwrap());
        let rm = aurora::dao::index_dao(&game).unwrap();
        let mut scene = viewer::assets::load_model_scene(&rm, "hf_har_ha1a_0").unwrap();
        let index = scene
            .draws
            .iter()
            .position(|d| d.surface == viewer::scene::Surface::Hair)
            .expect("hair draw");
        let before = scene.textures[scene.draws[index].diffuse]
            .pixels()
            .into_owned();
        // Duplicate the draw to verify both take the same original packed texture and tints.
        let second = scene.draws.len();
        scene.draws.push(scene.draws[index].clone());
        let files = ["", "", "", "t3_har_lbr"].map(String::from);
        let tints = head_tints(&rm, &files);
        assert!(tints.iter().any(|t| t.class == TintClass::Hair));
        let count = scene.draws.len();
        apply_head_tints(&mut scene, 0..count, &tints, &rm);
        let tint = tints.iter().find(|t| t.class == TintClass::Hair).unwrap();
        for (row, slot) in [(1, 3), (2, 4), (3, 5), (4, 0), (5, 1), (6, 2)] {
            assert_eq!(&scene.draws[index].water[row][..3], &tint.colours[slot]);
        }
        assert_eq!(scene.draws[index].diffuse, scene.draws[second].diffuse);
        assert_eq!(scene.draws[index].water, scene.draws[second].water);
        assert!(scene.draws[index].specular.is_some());
        assert!(scene.draws[index].normal.is_some());
        let after = scene.textures[scene.draws[index].diffuse].pixels();
        assert_eq!(
            &before, &*after,
            "tint constants do not replace the authored texture"
        );
    }

    /// Pass 732: the creator's tattoo and make-up (the extra tints after a preset's twelve) change the face's diffuse: the
    /// tattoo mask is laid in the face's params, the make-up's channel colour and opacity replace the skin's, and the
    /// face texture the head draw takes differs from the plain head's. `FACE_PPM=<dir>` writes both as `.ppm` to look at.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_creators_tattoo_and_makeup_change_the_face() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let plain: Vec<String> = ["t1_skn_003", "", "t3_eye_hzl", "t3_har_lbr"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut dressed = plain.clone();
        dressed.resize(dragonage::chargen::TINT_EXTRA, String::new());
        dressed.extend(
            ["uh_tat_av1_0t", "T1_TAT_RED#2", "t1_mul_re3", "t1_mue_bl3"].map(String::from),
        );
        let face = |files: &[String]| {
            let tints = head_tints(&rm, files);
            let mut scene = viewer::assets::load_model_scene(&rm, "hm_uhm_basa_0").expect("model");
            let n = scene.draws.len();
            apply_head_tints(&mut scene, 0..n, &tints, &rm);
            let draw = scene
                .draws
                .iter()
                .find(|d| d.material.to_ascii_lowercase().contains("hed"))
                .expect("a head draw");
            let t = &scene.textures[draw.diffuse];
            (tints, t.width, t.height, t.pixels().into_owned())
        };
        let (plain_tints, w, h, plain_px) = face(&plain);
        let (tints, _, _, px) = face(&dressed);
        let skin = |t: &[HeadTint]| {
            t.iter()
                .find(|t| t.class == TintClass::Skin)
                .cloned()
                .unwrap()
        };
        let (a, b) = (skin(&plain_tints), skin(&tints));
        assert!(a.face.is_none());
        let maps = face_maps(&rm, "uh_hed_masa", &b);
        println!(
            "maps: mask {} tattoo {}",
            maps.mask.is_some(),
            maps.tattoo.is_some()
        );
        assert_eq!(
            b.face.as_ref().and_then(|f| f.tattoo_mask.as_deref()),
            Some("uh_tat_av1_0t")
        );
        // the lips (R) and the eye shadow (G) took their colours and opacities
        assert!(b.colours[TNT_DIFFUSE_OPACITY][0] > 0.0 && b.colours[TNT_DIFFUSE_OPACITY][1] > 0.0);
        assert_eq!(a.colours[TNT_DIFFUSE_OPACITY], [0.0; 3]);
        if let Some(dir) = std::env::var_os("FACE_PPM") {
            for (name, px) in [("plain", &plain_px), ("dressed", &px)] {
                let mut out = format!("P6 {w} {h} 255\n").into_bytes();
                out.extend(px.chunks(4).flat_map(|p| [p[0], p[1], p[2]]));
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), out)
                    .expect("write");
            }
        }
        assert!(plain_px != px, "the face texture changed");
    }

    /// DUMP (pass 293): the morph's bone nodes against the skeleton's bind translations.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_morph_bones() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mor = std::env::var("DUMP_MOR").unwrap_or("hf_genfl_morrigan".into());
        let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uhm_basa_0".into());
        let morph = morph(&rm, &mor).expect("morph");
        let skel = load_skeleton(&rm, &model).unwrap().expect("skeleton");
        for n in morph.nodes.iter().filter(|n| n.vertices.is_empty()) {
            let t = n.translation;
            if t == [0.0; 3] {
                continue;
            }
            let node = skel
                .nodes
                .iter()
                .find(|s| s.name.eq_ignore_ascii_case(&n.name));
            println!(
                "{:<22} mor {:+.5} {:+.5} {:+.5}  bind {:?}",
                n.name,
                t[0],
                t[1],
                t[2],
                node.map(|s| s.bind.translation)
            );
        }
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_human_female_preset_deforms_eyes_with_unshared_texture_coordinates() {
        let game = std::env::var_os("DAO_PATH").expect("DAO_PATH");
        let (rm, _) = aurora::dao::index_dao_with_names(std::path::Path::new(&game)).unwrap();
        let mop = filetype::from_extension("mop").unwrap();
        let preset = dragonage::chargen::HeadPreset::parse(&rm.get("hf_cps_p01", mop).unwrap())
            .unwrap();
        let nodes = preset_shape_nodes(&rm, &preset.parts, &preset.targets);
        let eyes = nodes.iter().find(|node| node.name == "EyesM1").unwrap();
        let rest = viewer::assets::load_model_scene(&rm, &preset.parts[HEAD_EYES_PART]).unwrap();
        assert_eq!(eyes.vertices.len(), rest.draws[0].vertices.len());
        assert!(eyes.vertices.iter().zip(&rest.draws[0].vertices).any(|(p, v)| {
            Vec3::from(*p).distance(Vec3::from(v.position)) > 0.0005
        }));
    }

    /// DUMP (pass 293): the mean offset of the morph's eye vertices on each side, against the bone moves.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn dump_eye_offsets() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mor = std::env::var("DUMP_MOR").unwrap_or("hf_genfl_morrigan".into());
        let model = std::env::var("DUMP_MODEL").unwrap_or("hf_uem_basa_0".into());
        let morph = morph(&rm, &mor).expect("morph");
        let scene = viewer::assets::load_model_scene(&rm, &model).expect("model");
        let draw = &scene.draws[0];
        let eyes = morph.nodes.iter().find(|n| n.name == "EyesM1").unwrap();
        for side in [-1.0f32, 1.0] {
            let (mut sum, mut n) = ([0.0f32; 3], 0.0);
            for (m, v) in eyes.vertices.iter().zip(&draw.vertices) {
                if v.position[0] * side > 0.0 {
                    for a in 0..3 {
                        sum[a] += m[a] - v.position[a];
                    }
                    n += 1.0;
                }
            }
            println!("side {side}: n {n} mean {:?}", sum.map(|s| s / n));
        }
        let head = load_skeleton(&rm, &model.replace("uem", "uhm"))
            .unwrap()
            .unwrap();
        let _ = head;
        let head_scene =
            viewer::assets::load_model_scene(&rm, &model.replace("uem", "uhm")).unwrap();
        let face = morph.nodes.iter().find(|n| n.name == "FaceM1").unwrap();
        let hd = head_scene
            .draws
            .iter()
            .find(|d| d.material.to_lowercase().contains("hed"))
            .unwrap();
        let centre = [-0.0295f32, 0.0793, 1.678];
        for radius in [0.012f32, 0.02, 0.03, 0.05] {
            let (mut sum, mut n) = ([0.0f32; 3], 0.0);
            let mut maxd = 0.0f32;
            for (m, v) in face.vertices.iter().zip(&hd.vertices) {
                let d = ((v.position[0] - centre[0]).powi(2) + (v.position[2] - centre[2]).powi(2))
                    .sqrt();
                if d < radius && v.position[1] > 0.085 {
                    n += 1.0;
                    for a in 0..3 {
                        sum[a] += m[a] - v.position[a];
                    }
                    maxd = maxd.max(
                        ((m[0] - v.position[0]).powi(2)
                            + (m[1] - v.position[1]).powi(2)
                            + (m[2] - v.position[2]).powi(2))
                        .sqrt(),
                    );
                }
            }
            println!(
                "face within {radius}: n {n} mean {:?} max {maxd}",
                sum.map(|s| s / n)
            );
        }
    }

    fn shape_draw(material: &str, positions: &[[f32; 3]]) -> viewer::scene::Draw {
        viewer::scene::Draw {
            transform: Mat4::IDENTITY,
            vertices: positions
                .iter()
                .map(|&position| viewer::scene::Vertex {
                    position,
                    ..Default::default()
                })
                .collect(),
            indices: vec![0, 0, 0],
            diffuse: 0,
            lightmap: None,
            lit: true,
            material: material.into(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: viewer::scene::Surface::Opaque,
            water: Default::default(),
            eye: [0.0; 4],
            falloff: viewer::scene::DEFAULT_FALLOFF,
            reflection: viewer::scene::DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        }
    }

    fn shape_node(name: &str, translation: [f32; 3], vertices: Vec<[f32; 3]>) -> MorphTarget {
        MorphTarget {
            name: name.into(),
            translation,
            declared_vertex_count: vertices.len() as u32,
            vertices,
            textures: Vec::new(),
            parameters: Vec::new(),
        }
    }

    /// A head model of a face mesh and a lid bone under a root.
    fn shape_scene(positions: &[[f32; 3]]) -> (Scene, Placed) {
        use render::anim_dragonage::{mat4_inverse, AnimData, SkeletonNode, TrackIndex, Transform};
        let nodes = vec![
            SkeletonNode {
                name: "headBase".into(),
                parent: None,
                bone: Some(0),
                crust_part: None,
                bind: Transform::default(),
            },
            SkeletonNode {
                name: "eyeBlink_Left".into(),
                parent: Some(0),
                bone: Some(1),
                crust_part: None,
                bind: Transform {
                    translation: [0.0, 0.0, 1.0],
                    ..Transform::default()
                },
            },
        ];
        let inverse_bind = nodes
            .iter()
            .map(|n| mat4_inverse(&transform_matrix(&n.bind)).unwrap())
            .collect();
        let skeleton = Skeleton {
            animation_scale: [1.0; 3],
            nodes,
            bone_nodes: vec![0, 1],
            inverse_bind,
        };
        let clip = AnimData {
            additive: false,
            ignore_scale: false,
            name: "idle".into(),
            duration: 1.0,
            tracks: Vec::new(),
            skipped: Vec::new(),
            index: TrackIndex::default(),
        };
        let mut scene = Scene::new(
            Vec::new(),
            vec![
                shape_draw("uh_hed_fema", positions),
                shape_draw("pn_eye_nrma", &[[9.0; 3]]),
            ],
        );
        scene.poses.push(viewer::scene::Pose {
            base: 0,
            animation: std::sync::Arc::new(viewer::scene::Animation::new(skeleton, clip)),
            radius: 1.0,
        });
        (
            scene,
            Placed {
                draws: 0..2,
                pose: Some(0),
            },
        )
    }

    /// Pass 293: a head morph's `FaceM1` vertices and bone moves reach the placed head. Before, the
    /// port read neither: the face was the model's own and the lid bone stayed at its bind.
    #[test]
    fn a_morphs_vertices_and_bone_moves_shape_the_placed_head() {
        let (mut scene, placed) = shape_scene(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]]);
        let shape = HeadShape::of_nodes(&[
            shape_node("FaceM1", [0.0; 3], vec![[0.0, 0.1, 0.0], [1.0, 0.2, 0.0]]),
            shape_node("eyeBlink_Left", [0.0, 0.0, 0.002], Vec::new()),
            shape_node("jawBone", [0.0; 3], Vec::new()),
        ])
        .expect("a shape");
        assert_eq!(
            shape.offsets,
            vec![("eyeBlink_Left".to_string(), [0.0, 0.0, 0.002])]
        );
        apply_head_shape(&mut scene, &placed, &shape);
        // The face takes the morph's vertices; the eye mesh (no `EyesM1` in the morph) keeps its own
        assert_eq!(scene.draws[0].vertices[1].position, [1.0, 0.2, 0.0]);
        assert_eq!(scene.draws[1].vertices[0].position, [9.0; 3]);
        // The lid bone sits 2 mm higher, with its inverse bind rebuilt from the moved bind
        let skeleton = &scene.poses[0].animation.skeleton;
        assert_eq!(skeleton.nodes[1].bind.translation, [0.0, 0.0, 1.002]);
        assert_eq!(skeleton.inverse_bind[1][14], -1.002);
        assert_eq!(skeleton.inverse_bind[0][14], 0.0);
    }

    #[test]
    fn a_morph_that_does_not_fit_the_mesh_leaves_it_as_it_is() {
        let (mut scene, placed) = shape_scene(&[[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]]);
        let shape = HeadShape::of_nodes(&[shape_node("FaceM1", [0.0; 3], vec![[5.0; 3]; 2])])
            .expect("a shape");
        apply_head_shape(&mut scene, &placed, &shape);
        assert_eq!(scene.draws[0].vertices[1].position, [1.0, 0.0, 0.0]);
        // No bone moves: the pose's animation is the one the scene had
        assert_eq!(
            scene.poses[0].animation.skeleton.nodes[1].bind.translation,
            [0.0, 0.0, 1.0]
        );
        assert!(HeadShape::of_nodes(&[shape_node("jawBone", [0.0; 3], Vec::new())]).is_none());
    }

    fn morph_node(name: &str, textures: &[(&str, &str)], colours: &[[f32; 4]]) -> MorphTarget {
        MorphTarget {
            name: name.into(),
            translation: [0.0; 3],
            declared_vertex_count: 0,
            vertices: Vec::new(),
            textures: textures
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            parameters: vec![("mml_vTintMaskColours".into(), colours.to_vec())],
        }
    }

    #[test]
    fn a_morphs_eye_node_gives_the_eye_its_own_texture_and_colours() {
        // Morrigan's `EyesM1`: her own eye texture, and a tint with no opacity (the colour is in
        // the texture). The skin of the node is the 9th colour.
        let mut colours = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        colours.extend([[0.0; 4]; 6]);
        colours.push([0.91, 0.79, 0.75, 1.0]);
        let eyes = morph_node("EyesM1", &[("mml_tDiffuse", "pn_eye_mora_0d")], &colours);
        let tints = node_tints(&[eyes]);
        assert_eq!(tints.len(), 1);
        assert_eq!(tints[0].class, TintClass::Eyes);
        assert_eq!(tints[0].diffuse.as_deref(), Some("pn_eye_mora_0d"));
        assert_eq!(tints[0].colours[TNT_DIFFUSE_OPACITY], [0.0; 3]);
        assert_eq!(tints[0].colours[TNT_DIFFUSE_A], [0.91, 0.79, 0.75]);
    }

    #[test]
    fn a_morph_node_colours_follow_the_shaders_register_order() {
        // Alistair's eyes: DiffuseR at the third colour, SpecularR at the fourth, DiffuseG at the
        // fifth ... as the `.tnt` labels 14000, 14003, 14001 carry them.
        let colours = [
            [1.0, 1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0, 1.0],
            [0.3168, 0.2574, 0.1485, 1.0],
            [0.7004, 0.412, 0.0721, 1.0],
            [0.3424, 0.2782, 0.1605, 1.0],
            [0.68, 0.4, 0.07, 1.0],
            [0.32, 0.26, 0.15, 1.0],
            [0.68, 0.4, 0.07, 1.0],
        ];
        let tints = node_tints(&[morph_node("EyesM1", &[], &colours)]);
        let c = &tints[0].colours;
        assert_eq!(c[TNT_DIFFUSE_R], [0.3168, 0.2574, 0.1485]);
        assert_eq!(c[TNT_DIFFUSE_G], [0.3424, 0.2782, 0.1605]);
        assert_eq!(c[TNT_DIFFUSE_B], [0.32, 0.26, 0.15]);
        assert_eq!(c[3], [0.7004, 0.412, 0.0721]);
        // A node with fewer colours leaves the rest at 1
        assert_eq!(c[TNT_DIFFUSE_A], [1.0; 3]);
    }

    #[test]
    fn only_the_face_and_the_eye_take_the_morphs_textures() {
        assert!(TintClass::Skin.takes_texture("uh_hed_masa"));
        assert!(!TintClass::Skin.takes_texture("hm_arm_masc"));
        assert!(!TintClass::Skin.takes_texture("uh_ulm_basa"));
        assert!(TintClass::Eyes.takes_texture("pn_eye_nrma"));
        assert!(!TintClass::Hair.takes_texture("hm_har_ha3a"));
    }

    /// The colours of a blue eye (`t3_eye_dbl`): DiffuseR, DiffuseG, DiffuseB, the opacity at 8.
    fn blue_eye() -> [[f32; 3]; TNT_COLOURS] {
        let mut colours = [[0.31, 0.48, 0.69]; TNT_COLOURS];
        colours[TNT_DIFFUSE_R] = [0.2052, 0.2679, 0.3648];
        colours[TNT_DIFFUSE_G] = [0.1584, 0.2068, 0.2816];
        colours[TNT_DIFFUSE_B] = [0.1728, 0.2256, 0.3072];
        colours[TNT_DIFFUSE_OPACITY] = [1.0, 1.0, 1.0];
        colours
    }

    /// A face tint with the skin colour `skin`, the makeup colours red, green and blue and full makeup opacity.
    fn face_tint(skin: [f32; 3], face: Option<FaceParams>) -> HeadTint {
        let mut colours = [[1.0; 3]; TNT_COLOURS];
        colours[TNT_DIFFUSE_A] = skin;
        colours[TNT_DIFFUSE_R] = [1.0, 0.0, 0.0];
        colours[TNT_DIFFUSE_G] = [0.0, 1.0, 0.0];
        colours[TNT_DIFFUSE_B] = [0.0, 0.0, 1.0];
        colours[TNT_DIFFUSE_OPACITY] = [1.0; 3];
        HeadTint {
            class: TintClass::Skin,
            colours,
            diffuse: None,
            normal: None,
            face: face.map(Box::new),
        }
    }

    fn no_face_params() -> FaceParams {
        blank_face()
    }

    fn texels(mask: [f32; 4]) -> FaceTexels {
        FaceTexels {
            mask,
            age: None,
            tattoo: [0.0; 4],
            stubble: [0.0; 4],
            emotions: [[0.0; 4]; 2],
        }
    }

    fn layer(rgba: &[u8], width: usize, height: usize) -> Option<Arc<Layer>> {
        Some(Arc::new(Layer {
            width,
            height,
            pixels: rgba.to_vec(),
        }))
    }

    #[test]
    fn banded_rows_bake_the_pixels_of_one_pass() {
        // 300 x 301 is big enough to be baked in bands, and its rows do not divide evenly
        let (w, h) = (300usize, 301usize);
        let mut banded = vec![0u8; w * h * 4];
        par_rows(&mut banded, w, h, |first, band| {
            for (dy, line) in band.chunks_mut(w * 4).enumerate() {
                for x in 0..w {
                    line[x * 4] = ((first + dy) * 7 + x) as u8;
                }
            }
        });
        let mut one = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                one[(y * w + x) * 4] = (y * 7 + x) as u8;
            }
        }
        assert_eq!(banded, one);
    }

    #[test]
    fn skin_takes_its_tint_only_where_the_mask_alpha_is_set() {
        let tint = face_tint([0.74, 0.56, 0.45], None);
        let d = [0.6, 0.5, 0.4];
        let at = |a: f32| face_texel(d, &texels([0.0, 0.0, 0.0, a]), &tint.colours, None);
        assert_eq!(at(0.0), d);
        let full = at(1.0);
        assert!((full[0] - 0.444).abs() < 1e-4 && (full[2] - 0.18).abs() < 1e-4);
        let half = at(0.5);
        assert!((half[1] - 0.5 * (0.5 + 0.28)).abs() < 1e-4);
    }

    #[test]
    fn skin_pixels_leave_a_texel_whose_mask_alpha_is_zero() {
        let tint = face_tint([0.5; 3], None);
        let diffuse = [200, 200, 200, 255, 200, 200, 200, 255];
        let maps = FaceMaps {
            mask: layer(&[0, 0, 0, 255, 0, 0, 0, 0], 2, 1),
            ..Default::default()
        };
        let out = skin_pixels(&diffuse, (2, 1), &maps, &tint);
        assert_eq!(out, vec![100, 100, 100, 255, 200, 200, 200, 255]);
    }

    /// Pass 293: the mask's colour channels are the makeup (`face0.psh`'s last `lrp`): the albedo blends
    /// towards `sum mask_i * opacity_i * Diffuse_i` by `sat(sum mask_i * opacity_i)`. The port had left it off
    /// (Morrigan's purple eyes and pink lips, Wynne's reds).
    #[test]
    fn the_masks_colour_channels_paint_the_makeup() {
        let mut tint = face_tint([1.0; 3], None);
        tint.colours[TNT_DIFFUSE_OPACITY] = [0.5, 1.0, 1.0];
        let d = [0.8, 0.7, 0.6];
        // Half a red channel at opacity 0.5: `a` is 0.25, the colour 0.25 of red (the shader's `r7` takes
        // the opacity-weighted channel, not the channel alone), taken in by 0.25
        let out = face_texel(d, &texels([0.5, 0.0, 0.0, 0.0]), &tint.colours, None);
        assert!(
            (out[0] - (0.25 * 0.25 + 0.8 * 0.75)).abs() < 1e-5,
            "{out:?}"
        );
        assert!((out[1] - 0.7 * 0.75).abs() < 1e-5 && (out[2] - 0.6 * 0.75).abs() < 1e-5);
        // A full green channel replaces the albedo by the green colour
        let out = face_texel(d, &texels([0.0, 1.0, 0.0, 0.0]), &tint.colours, None);
        assert_eq!(out, [0.0, 1.0, 0.0]);
    }

    #[test]
    fn the_face_normal_blends_the_age_emotion_and_stubble_maps() {
        let mut face = blank_face();
        face.age[5][3] = 0.5;
        face.emotion_weights[0] = [1.0, 0.0, 0.0, 0.0];
        face.hair_weights[1] = [1.0, 0.0, 0.0, 0.0];
        let texels = FaceNormalTexels {
            age: Some([0.0, 1.0, 0.0, 1.0]),
            emotion_normal: [0.0, 0.7, 0.0, 0.5],
            stubble_normal: [0.0, 0.5, 0.0, 0.9],
            emotions: [[1.0, 0.0, 0.0, 0.0], [0.0; 4]],
            stubble: [0.5, 0.0, 0.0, 0.0],
        };
        // The age map goes half the way from the base (0.5, 0.5) to (1, 1); the emotion normal adds
        // 0.2 to y at weight 1, the stubble 0.2 to x (0.4 at hair 0.5).
        let [x, y] = face_normal_xy([0.0, 0.5, 0.0, 0.5], &texels, &face);
        assert!((x - 0.95).abs() < 1e-5, "{x}");
        assert!((y - 0.95).abs() < 1e-5, "{y}");
        let flat = FaceNormalTexels {
            age: None,
            emotion_normal: [0.5; 4],
            stubble_normal: [0.5; 4],
            emotions: [[0.0; 4]; 2],
            stubble: [0.0; 4],
        };
        assert_eq!(
            face_normal_xy([0.0, 0.3, 0.0, 0.8], &flat, &face),
            [0.8, 0.3],
            "no layers: the normal map as it is"
        );
    }

    #[test]
    fn the_age_map_takes_over_by_the_blend_weight() {
        let tint = face_tint([1.0; 3], None);
        let mut face = no_face_params();
        // The constant of the weights (row 2, w) is the blend; the emotion masks add to it
        face.age[2][3] = 0.25;
        face.age[1][2] = 0.5;
        let mut t = texels([0.0; 4]);
        t.age = Some([0.2, 0.2, 0.2]);
        let out = face_texel([0.8; 3], &t, &tint.colours, Some(&face));
        assert!((out[0] - (0.2 * 0.25 + 0.8 * 0.75)).abs() < 1e-5);
        t.emotions[1] = [0.0, 0.0, 1.0, 0.0];
        let out = face_texel([0.8; 3], &t, &tint.colours, Some(&face));
        assert!((out[0] - (0.2 * 0.75 + 0.8 * 0.25)).abs() < 1e-5);
        // Without an age map the face is as it was
        t.age = None;
        assert_eq!(
            face_texel([0.8; 3], &t, &tint.colours, Some(&face)),
            [0.8; 3]
        );
    }

    #[test]
    fn the_tattoo_scales_the_albedo_by_its_colour() {
        let tint = face_tint([1.0; 3], None);
        let mut face = no_face_params();
        face.tattoo[0] = [0.5, 0.0, 0.0, 0.0];
        face.tattoo[1] = [0.2, 0.4, 0.6, 1.0];
        let mut t = texels([0.0; 4]);
        t.tattoo = [1.0, 0.0, 0.0, 0.0];
        // amount 0.5, colour 0.5 * (0.2, 0.4, 0.6): the albedo is 1 + 0.5 (colour - 1)
        let out = face_texel([1.0; 3], &t, &tint.colours, Some(&face));
        for (c, colour) in [0.1f32, 0.2, 0.3].into_iter().enumerate() {
            assert!(
                (out[c] - (1.0 + 0.5 * (colour - 1.0))).abs() < 1e-5,
                "{out:?}"
            );
        }
        // Where the tattoo mask is empty nothing changes
        t.tattoo = [0.0; 4];
        assert_eq!(
            face_texel([0.7; 3], &t, &tint.colours, Some(&face)),
            [0.7; 3]
        );
    }

    #[test]
    fn facial_hair_blends_towards_its_colour_by_the_stubble_and_the_face_half() {
        let tint = face_tint([1.0; 3], None);
        let mut face = no_face_params();
        face.hair_colour = [0.1, 0.0, 0.0];
        face.hair_weights = [[0.0, 0.5, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
        let mut t = texels([0.0; 4]);
        t.stubble = [0.0, 1.0, 0.0, 1.0];
        // Upper face (emotion mask 1 summed to 1): row 0, 0.5 of the stubble's green
        t.emotions[1] = [1.0, 0.0, 0.0, 0.0];
        let out = face_texel([0.9; 3], &t, &tint.colours, Some(&face));
        assert!((out[0] - (0.1 * 0.5 + 0.9 * 0.5)).abs() < 1e-5, "{out:?}");
        // Lower face: row 1, all of the stubble's alpha
        t.emotions[1] = [0.0; 4];
        let out = face_texel([0.9; 3], &t, &tint.colours, Some(&face));
        assert!(
            (out[0] - 0.1).abs() < 1e-5 && out[1].abs() < 1e-5,
            "{out:?}"
        );
    }

    #[test]
    fn an_eye_keeps_its_diffuse_where_its_mask_is_black() {
        // The sclera and the pupil have no mask: they are not tinted, so they are not made dark.
        let grey = [0.48, 0.43, 0.42];
        assert_eq!(eye_texel(grey, [0.0; 3], &blue_eye()), grey);
    }

    #[test]
    fn an_eye_takes_its_tint_where_its_mask_is_white() {
        // A mask channel of 1 gives that channel's colour: the red channel takes DiffuseR.
        let colours = blue_eye();
        let out = eye_texel([0.48, 0.43, 0.42], [1.0, 0.0, 0.0], &colours);
        for c in 0..3 {
            assert!((out[c] - colours[TNT_DIFFUSE_R][c]).abs() < 1e-6);
        }
    }

    #[test]
    fn an_eye_is_not_multiplied_to_black_by_a_mask_channel_near_zero() {
        // The iris is a mix: a faint mask keeps most of the diffuse, not the dark tint alone.
        let out = eye_texel([0.48, 0.43, 0.42], [0.1, 0.1, 0.1], &blue_eye());
        assert!(out.iter().all(|&v| v > 0.3), "{out:?}");
    }

    #[test]
    fn an_eye_with_no_opacity_ignores_its_mask() {
        let mut colours = blue_eye();
        colours[TNT_DIFFUSE_OPACITY] = [0.0; 3];
        let grey = [0.48, 0.43, 0.42];
        assert_eq!(eye_texel(grey, [1.0; 3], &colours), grey);
    }

    #[test]
    fn eye_pixels_keep_the_diffuse_without_a_mask() {
        let tint = HeadTint {
            class: TintClass::Eyes,
            colours: blue_eye(),
            diffuse: None,
            normal: None,
            face: None,
        };
        let diffuse = vec![120, 110, 105, 255, 0, 0, 0, 255];
        assert_eq!(eye_pixels(&diffuse, (2, 1), None, &tint), diffuse);
    }

    #[test]
    fn eye_pixels_read_the_mask_at_the_diffuse_size() {
        let tint = HeadTint {
            class: TintClass::Eyes,
            colours: blue_eye(),
            diffuse: None,
            normal: None,
            face: None,
        };
        // A 1 x 2 mask: the top texel is black, the bottom one red. The 2 x 2 diffuse is grey.
        let mask = [0, 0, 0, 255, 255, 0, 0, 255];
        let diffuse = [120u8, 120, 120, 255].repeat(4);
        let out = eye_pixels(&diffuse, (2, 2), Some((1, 2, &mask)), &tint);
        // Top row: unchanged. Bottom row: red mask, so the red moves to DiffuseR.
        assert_eq!(&out[0..4], &[120, 120, 120, 255]);
        assert_eq!(&out[8..12], &[52, 68, 93, 255]);
    }

    /// A creature is drawn with its orientation applied to its model, whose front is +Y. Walking
    /// +X (the walk sets the orientation from the direction of travel) is drawn facing +X, and a
    /// creature facing +X reads -90 (the same as 270) with the default GetFacing flag.
    #[test]
    fn a_creature_is_drawn_facing_its_direction_of_travel() {
        use dragonage::facing::{orientation_of_direction, script_angle_of};
        let walking_east = orientation_of_direction([1.0, 0.0, 0.0]);
        let front = viewer::scene::node_local([0.0; 3], walking_east).transform_vector3(Vec3::Y);
        assert!((front - Vec3::X).length() < 1e-5, "{front:?}");
        assert!((script_angle_of(walking_east, true) + 90.0).abs() < 1e-3);
        let facing_west = orientation_of_direction([-1.0, 0.0, 0.0]);
        let front = viewer::scene::node_local([0.0; 3], facing_west).transform_vector3(Vec3::Y);
        assert!((front + Vec3::X).length() < 1e-5, "{front:?}");
    }
    /// Pass 784: a decapitated creature is built without its head parts (a humanoid's `hed` model and hair).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_decapitated_humanoid_is_built_without_its_head() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut sheets = Sheets::new(&rm);
        let utc = filetype::from_extension("utc").expect("utc");
        let data = rm
            .get("gen00fl_alistair", utc)
            .expect("Alistair's blueprint");
        let gff = Gff3::parse(&data).expect("parse");
        let creature = Creature::from_gff3(&gff.top()).expect("creature");
        let whole = creature_models(&rm, &mut sheets, &creature, false).expect("models");
        let headless = creature_models(&rm, &mut sheets, &creature, true).expect("models");
        assert!(
            headless.names.len() < whole.names.len(),
            "{:?} / {:?}",
            whole.names,
            headless.names
        );
        assert!(headless.shape.is_none() && headless.tints.is_empty());
    }
}
