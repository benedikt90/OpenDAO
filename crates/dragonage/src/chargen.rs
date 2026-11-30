//! New game: the choices of character creation, and what they select.
//!
//! The character creation screen (`chargen.gfx`) sends the player's choices as
//! `GUICharGen.CharGenSelect*` messages (see `NOTES.md`, "New game"). [`Choices`] holds them. The
//! tables of the install turn them into the origin ([`Origin`]: the start area, its waypoint and
//! the hero's blueprint, from `background_defaults.gda`) and into the head of the hero
//! ([`Lists`], [`Look`] and [`head_of`]: the head presets, hairs and colours of
//! `chargenmorphcfg.xml`, whose head presets are `.mop` files).
//!
//! Verified against the install's tables: the `background_defaults` row id is
//! `race * 1000 + class * 100 + background` (2101 is "Elf, Dalish Warrior": race 2, class 1,
//! background 1). Not verified against the engine: how the engine builds the hero from the
//! blueprint and the choices (the blueprints are `default_*.utc`, whose appearance is overridden
//! here by the race, the gender and the look).

use aurora::filetype;
use aurora::gda::{Row, Table};
use aurora::gff4::Gff4;
use aurora::resman::ResMan;
use nwscript::ObjectId;

use crate::events::{Event, EventType};
use crate::morph::MorphConfig;
use crate::rules::tables::{CONSTITUTION, DEXTERITY, LEVEL, MAGIC, STRENGTH, WILLPOWER};
use crate::world::World;

pub const GENDER_MALE: u32 = 1;
pub const GENDER_FEMALE: u32 = 2;

pub const RACE_DWARF: u32 = 1;
pub const RACE_ELF: u32 = 2;
pub const RACE_HUMAN: u32 = 3;

pub const CLASS_WARRIOR: u32 = 1;
pub const CLASS_WIZARD: u32 = 2;
pub const CLASS_ROGUE: u32 = 3;

/// The `CHARGEN_EXIT_*` values of the shipped Origins creation movie.
pub const CHARGEN_EXIT_DEFAULT: i32 = 0;
pub const CHARGEN_EXIT_BASIC: i32 = 1;
pub const CHARGEN_EXIT_ADVANCED: i32 = 2;

/// The difficulty rows of `difficulty.gda` (`_2DA.TABLE_DIFFICULTY`): 0 Casual, 1 Normal, 2
/// Hardcore, 3 Nightmare. The Quick Play dialog's default, and the value `GameOptions.DifficultyLevel`
/// starts with (`gui_options`), is Normal.
pub const DIFFICULTY_NORMAL: i32 = 1;

/// The module name of the Origins campaign, as `DAConstants.DAO_MODULE_NAME` of the movies.
pub const MODULE_ORIGINS: &str = "single player";
/// The module name of Awakening (`DAConstants.EP1_MODULE_NAME`).
pub const MODULE_AWAKENING: &str = "DAO_PRC_EP_1";

/// What the player chose. A choice of 0 is not made yet.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Choices {
    pub gender: u32,
    pub race: u32,
    pub class: u32,
    pub background: u32,
    /// The class specialisation's row id (the advanced path only).
    pub specialization: u32,
    pub name: String,
    /// The voice set: the sound set name the screen sends (a `playersoundsets` `SoundSet`).
    pub voice: String,
    pub look: Look,
}

impl Choices {
    /// The character as a hero file (the review page's Save, `GUICharGen.CharGenSaveInfo`): one `key=value` line per choice,
    /// the look as a list of its numbers. The original's hero file is a game-state record the exe writes (unread); this is
    /// the port's own text form of what the creation chose (GUESSED), which [`Choices::from_hero_file`] reads back.
    pub fn to_hero_file(&self) -> String {
        let l = &self.look;
        let look: Vec<usize> = [
            l.head,
            l.hair,
            l.hair_color,
            l.skin,
            l.eyes,
            l.beard,
            l.brow,
            l.brow_style,
        ]
        .into_iter()
        .chain(l.makeup)
        .chain(l.tattoo)
        .collect();
        let look: Vec<String> = look.iter().map(usize::to_string).collect();
        format!(
            "gender={}\nrace={}\nclass={}\nbackground={}\nspecialization={}\nname={}\nvoice={}\nlook={}\n",
            self.gender,
            self.race,
            self.class,
            self.background,
            self.specialization,
            self.name,
            self.voice,
            look.join(",")
        )
    }

    /// The choices a hero file holds (see [`Choices::to_hero_file`]); None when it names no class or no look.
    pub fn from_hero_file(text: &str) -> Option<Choices> {
        let mut choices = Choices::default();
        let mut numbers: Option<Vec<usize>> = None;
        for line in text.lines() {
            let (key, value) = line.split_once('=')?;
            let number = || value.trim().parse::<u32>().ok();
            match key {
                "gender" => choices.gender = number()?,
                "race" => choices.race = number()?,
                "class" => choices.class = number()?,
                "background" => choices.background = number()?,
                "specialization" => choices.specialization = number()?,
                "name" => choices.name = value.to_string(),
                "voice" => choices.voice = value.to_string(),
                "look" => {
                    numbers = Some(
                        value
                            .split(',')
                            .map(|n| n.trim().parse::<usize>().ok())
                            .collect::<Option<Vec<_>>>()?,
                    )
                }
                _ => {}
            }
        }
        let n = numbers?;
        if choices.class == 0 || n.len() != 17 {
            return None;
        }
        choices.look = Look {
            head: n[0],
            hair: n[1],
            hair_color: n[2],
            skin: n[3],
            eyes: n[4],
            beard: n[5],
            brow: n[6],
            brow_style: n[7],
            makeup: [n[8], n[9], n[10], n[11], n[12], n[13]],
            tattoo: [n[14], n[15], n[16]],
        };
        Some(choices)
    }
}

/// The appearance choices: an index into each of the [`Lists`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Look {
    pub head: usize,
    pub hair: usize,
    /// Index 0 is the preset's own hair tint (pass 756), the others `Lists::hair_colors[n]`.
    pub hair_color: usize,
    pub skin: usize,
    pub eyes: usize,
    /// The beard and the eyebrow and stubble colour (pass 641). Index 0 is the preset's own (the sliders start there; the
    /// exe's initial value is not traced), so the first entry of each list, no beard and white, is not reachable.
    pub beard: usize,
    pub brow: usize,
    /// The make-up (pass 732): eye shadow, blush and lip colour then intensity each (an index of [`Lists::makeup`] and 0 to 2).
    pub makeup: [usize; 6],
    /// The tattoo (pass 732): the mask (0 none, else `Lists::tattoos[n - 1]`), its colour and its intensity (0 to 2).
    pub tattoo: [usize; 3],
    /// The eyebrow style (pass 732): 0 is the preset's own, else the `n`-th brow shape of the install ([`brow_shape`]).
    pub brow_style: usize,
}

/// The name of a race for the keys of `chargenmorphcfg.xml`.
pub fn race_key(race: u32) -> &'static str {
    match race {
        RACE_DWARF => "dwarf",
        RACE_ELF => "elf",
        _ => "human",
    }
}

/// The resources the player picks the look from, for a race and a gender.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lists {
    /// Head presets (`.mop` resrefs without extension).
    pub heads: Vec<String>,
    /// Hair models.
    pub hairs: Vec<String>,
    /// Tint files (`.tnt` resrefs without extension).
    pub hair_colors: Vec<String>,
    pub skin_colors: Vec<String>,
    pub eye_colors: Vec<String>,
    /// Beard models, the first entry empty (no beard). Only the male races have the section.
    pub beards: Vec<String>,
    /// Tint files of the eyebrows and the stubble (`brow_stubble_colors`).
    pub brow_colors: Vec<String>,
    /// The make-up tint files (`eyes_makeup_colors`, `blush_makeup_colors`, `lip_makeup_colors`): an empty first entry (none)
    /// then three intensities (`t1_mue_bl1` to `bl3`) of each colour.
    pub makeup: [Vec<String>; 3],
    /// The tattoo masks (`tattoos`) and their colour tints (`tattoo_colors`; pass 732).
    pub tattoos: Vec<String>,
    pub tattoo_colors: Vec<String>,
}

impl Lists {
    /// The lists of `config` for `race` and `gender` (1 male, 2 female). A hair or head the install
    /// has no resource for is left out by [`Lists::existing`].
    pub fn new(config: &MorphConfig, race: u32, gender: u32) -> Lists {
        let key = format!(
            "{}_{}",
            race_key(race),
            if gender == GENDER_FEMALE {
                "female"
            } else {
                "male"
            }
        );
        let section = |name: &str, key: &str| -> Vec<String> {
            config
                .sections
                .get(name)
                .and_then(|races| races.get(key))
                .map(|list| list.iter().map(|r| stem(r)).collect())
                .unwrap_or_default()
        };
        Lists {
            heads: section("heads", &key),
            hairs: section("hairs", &key),
            hair_colors: section("hair_colors", ""),
            skin_colors: section("skin_colors", ""),
            eye_colors: section("eyes_colors", ""),
            beards: section("beards", &key),
            brow_colors: section("brow_stubble_colors", ""),
            makeup: [
                "eyes_makeup_colors",
                "blush_makeup_colors",
                "lip_makeup_colors",
            ]
            .map(|name| section(name, "")),
            tattoos: section("tattoos", ""),
            tattoo_colors: section("tattoo_colors", ""),
        }
    }

    /// The lists without the heads, hairs and tints that the install lacks.
    pub fn existing(mut self, rm: &ResMan) -> Lists {
        let has =
            |name: &str, ext: &str| filetype::from_extension(ext).is_some_and(|t| rm.has(name, t));
        self.heads.retain(|n| has(n, "mop"));
        self.hairs.retain(|n| has(n, "mmh"));
        self.hair_colors.retain(|n| has(n, "tnt"));
        self.skin_colors.retain(|n| has(n, "tnt"));
        self.eye_colors.retain(|n| has(n, "tnt"));
        // The empty beard is the choice of none
        self.beards.retain(|n| n.is_empty() || has(n, "mmh"));
        self.brow_colors.retain(|n| has(n, "tnt"));
        for list in &mut self.makeup {
            list.retain(|n| n.is_empty() || has(n, "tnt"));
        }
        self.tattoos.retain(|n| has(n, "dds"));
        self.tattoo_colors.retain(|n| has(n, "tnt"));
        self
    }
}

/// A resource name without its extension.
fn stem(name: &str) -> String {
    name.rsplit_once('.')
        .map_or(name, |(stem, _)| stem)
        .to_string()
}

/// A head preset (`.mop`): the model parts of a head and its tint files, as the head morph
/// (`.mor`) lists them (the same GFF4 labels 23000 and 23001).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeadPreset {
    pub parts: Vec<String>,
    pub tints: Vec<String>,
    /// The shape targets with their weights: the named head meshes (`UH_JAW_03a_0`, `UH_NOS_11a_0` ...) the preset
    /// blends into the face (label 23018, each entry a name 23016 and a weight 23017; pass 650).
    pub targets: Vec<(String, f32)>,
}

/// The part of a head preset's list that is the hair, as `HEAD_HAIR_PART` of the creature models.
pub const PART_HAIR: usize = 2;
/// The beard part (`Beard_Worksheet`, the fourth of the creature's head worksheets, `creature.cpp`); empty in most presets.
pub const PART_BEARD: usize = 3;
/// The tint of a preset's list: skin, eyes, hair (the other entries are the lips, brows and so on).
pub const TINT_SKIN: usize = 0;
pub const TINT_EYES: usize = 2;
pub const TINT_HAIR: usize = 3;
/// The tints of a preset's list that hold the eyebrow and stubble colour: the shipped presets name the same
/// `t1_stb_*` file in both (`HM_CPS_P01.mop` has `t1_stb_dbr` at 10 and 11), the files of `brow_stubble_colors`.
pub const TINT_BROW: [usize; 2] = [10, 11];

const MOP_TYPE: u32 = u32::from_be_bytes(*b"MOP ");
const LABEL_PARTS: u32 = 23000;
const LABEL_TINTS: u32 = 23001;
const LABEL_TARGETS: u32 = 23018;
const LABEL_TARGET_NAME: u32 = 23016;
const LABEL_TARGET_WEIGHT: u32 = 23017;

impl HeadPreset {
    pub fn parse(data: &[u8]) -> aurora::Result<HeadPreset> {
        let gff = Gff4::parse_with_type(data.to_vec(), MOP_TYPE)?;
        let top = gff.top_level();
        let mut targets = Vec::new();
        for entry in top.get_struct_list(LABEL_TARGETS)?.unwrap_or_default() {
            let Some(entry) = entry else { continue };
            let name = entry.get_string(LABEL_TARGET_NAME)?.unwrap_or_default();
            let weight = entry.get_f32(LABEL_TARGET_WEIGHT)?.unwrap_or(0.0);
            if !name.is_empty() {
                targets.push((name, weight));
            }
        }
        Ok(HeadPreset {
            parts: top.get_string_list(LABEL_PARTS)?.unwrap_or_default(),
            tints: top.get_string_list(LABEL_TINTS)?.unwrap_or_default(),
            targets,
        })
    }
}

/// The preset (`.mop`) of a look's head: the chosen one of the lists, else the first.
pub fn preset_of(rm: &ResMan, lists: &Lists, look: &Look) -> Option<HeadPreset> {
    let preset = lists.heads.get(look.head).or(lists.heads.first())?;
    let mop = filetype::from_extension("mop")?;
    rm.get(preset, mop)
        .ok()
        .and_then(|d| HeadPreset::parse(&d).ok())
}

/// Apply the preset's material records when building a new face. The scalar list addresses
/// individual components of the same float4 registers that the vector list addresses by row.
pub fn apply_preset_materials(
    rm: &ResMan,
    lists: &Lists,
    look: &Look,
    nodes: &mut Vec<crate::morph::MorphTarget>,
) -> aurora::Result<()> {
    use crate::morph::MorphTarget;
    let Some(preset) = lists.heads.get(look.head).or(lists.heads.first()) else {
        return Ok(());
    };
    let Some(ty) = filetype::from_extension("mop") else {
        return Ok(());
    };
    let data = rm.get(preset, ty)?;
    let file = Gff4::parse_with_type(data, MOP_TYPE)?;
    let root = file.top_level();
    fn material<'a>(nodes: &'a mut Vec<MorphTarget>, name: String) -> &'a mut MorphTarget {
        let index = nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case(&name))
            .unwrap_or_else(|| {
                nodes.push(MorphTarget {
                    name,
                    translation: [0.0; 3],
                    declared_vertex_count: 0,
                    vertices: Vec::new(),
                    textures: Vec::new(),
                    parameters: Vec::new(),
                });
                nodes.len() - 1
            });
        &mut nodes[index]
    }
    for field in [23015, 23014] {
        for row in root
            .get_struct_list(field)?
            .unwrap_or_default()
            .into_iter()
            .flatten()
        {
            let Some(name) = row.get_string(23009)? else {
                continue;
            };
            let Some(parameter) = row.get_string(23010)? else {
                continue;
            };
            let Some(index) = row.get_uint(23011)? else {
                continue;
            };
            let register = if field == 23014 { index / 4 } else { index };
            // These are shader float4 constant registers (Direct3D 9 has at most 256).
            if register >= 256 {
                continue;
            }
            let params = &mut material(nodes, name).parameters;
            let slot = params
                .iter()
                .position(|(n, _)| n == &parameter)
                .unwrap_or_else(|| {
                    params.push((parameter, Vec::new()));
                    params.len() - 1
                });
            let values = &mut params[slot].1;
            let register = register as usize;
            if values.len() <= register {
                values.resize(register + 1, [0.0; 4]);
            }
            if field == 23014 {
                if let Some(value) = row.get_f32(23012)? {
                    values[register][index as usize % 4] = value;
                }
            } else if let Some(value) = row.get_vector4(23013)? {
                values[register] = value;
            }
        }
    }
    for row in root
        .get_struct_list(23022)?
        .unwrap_or_default()
        .into_iter()
        .flatten()
    {
        if let (Some(node), Some(parameter), Some(texture)) = (
            row.get_string(23019)?,
            row.get_string(23020)?,
            row.get_string(23021)?,
        ) {
            material(nodes, node)
                .textures
                .push((parameter, stem(&texture)));
        }
    }
    if look.tattoo[0] == 0 {
        if let Some(face) = nodes
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case("FaceM1"))
        {
            if face.parameter("mml_vTattooParameters").is_none() {
                let mut rows = vec![[1.0; 4]; 5];
                rows[0] = [0.0; 4];
                face.parameters.push(("mml_vTattooParameters".into(), rows));
            }
        }
    }
    Ok(())
}

/// Positions of the hair, skin and eye sliders for a shipped head preset.
pub fn preset_look(rm: &ResMan, lists: &Lists, head: usize) -> Look {
    let mut look = Look {
        head,
        ..Look::default()
    };
    if let Some(preset) = preset_of(rm, lists, &look) {
        fn index(options: &[String], name: Option<&String>) -> usize {
            name.and_then(|name| options.iter().position(|s| s.eq_ignore_ascii_case(name)))
                .unwrap_or(0)
        }
        look.hair = index(&lists.hairs, preset.parts.get(PART_HAIR));
        look.skin = index(&lists.skin_colors, preset.tints.get(TINT_SKIN));
        look.eyes = index(&lists.eye_colors, preset.tints.get(TINT_EYES));
    }
    look
}

/// The head parts and the tint files of a look: the parts and tints of the chosen preset, with the
/// hair and the three colours replaced by the chosen ones. Empty when the lists have no preset.
pub fn head_of(rm: &ResMan, lists: &Lists, look: &Look) -> (Vec<String>, Vec<String>) {
    let Some(mut head) = preset_of(rm, lists, look) else {
        return (Vec::new(), Vec::new());
    };
    if let Some(hair) = lists.hairs.get(look.hair) {
        if head.parts.len() <= PART_HAIR {
            head.parts.resize(PART_HAIR + 1, String::new());
        }
        head.parts[PART_HAIR] = hair.clone();
    }
    // A beard is the part after the hair
    if let Some(beard) = lists.beards.get(look.beard).filter(|_| look.beard > 0) {
        if head.parts.len() <= PART_BEARD {
            head.parts.resize(PART_BEARD + 1, String::new());
        }
        head.parts[PART_BEARD] = beard.clone();
    }
    let mut tint = |slot: usize, list: &[String], index: usize| {
        if let Some(name) = list.get(index) {
            if head.tints.len() <= slot {
                head.tints.resize(slot + 1, String::new());
            }
            head.tints[slot] = name.clone();
        }
    };
    tint(TINT_SKIN, &lists.skin_colors, look.skin);
    tint(TINT_EYES, &lists.eye_colors, look.eyes);
    // Pass 756: index 0 is the preset's own hair tint (as for the brow and the beard): `hair_colors[0]` is `t3_har_wht`, a
    // white that made every new hero's hair a pale lilac cap
    if look.hair_color > 0 {
        tint(TINT_HAIR, &lists.hair_colors, look.hair_color);
    }
    if look.brow > 0 {
        for slot in TINT_BROW {
            tint(slot, &lists.brow_colors, look.brow);
        }
    }
    // A face without a tattoo still saves the four colour channels of the character creator.
    // All 21 retail controls and the freshly created Human Noble use its default tattoo colour.
    if look.tattoo[0] == 0 {
        if let Some(colour) = lists.tattoo_colors.first() {
            head.tints.resize(head.tints.len().max(10), String::new());
            for name in &mut head.tints[6..10] {
                if name.is_empty() {
                    name.clone_from(colour);
                }
            }
        }
    }
    // Pass 732: the tattoo and the make-up ride after the preset's own twelve tints (the brows' slots 10 and 11 are the last
    // the port reads there); `creature_model::head_tints` folds them into the skin's tint
    let extras = look_extras(lists, look);
    if !extras.is_empty() {
        head.tints
            .resize(head.tints.len().max(TINT_EXTRA), String::new());
        head.tints.extend(extras);
    }
    (head.parts, head.tints)
}

/// Where a preset's own tints end and the tattoo and make-up files begin in the tint list.
pub const TINT_EXTRA: usize = 12;

/// The tattoo mask and its colour tint, then the make-up tint files, that a look asks for (none when it asks for none):
/// the tattoo is two entries (mask resref, colour tint with its intensity folded into the name by [`intensity_tint`]),
/// each make-up pair one (its colour at its intensity).
fn look_extras(lists: &Lists, look: &Look) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(mask) = look.tattoo[0]
        .checked_sub(1)
        .and_then(|n| lists.tattoos.get(n))
    {
        if let Some(colour) = lists.tattoo_colors.get(look.tattoo[1]) {
            out.push(mask.clone());
            out.push(format!("{colour}#{}", look.tattoo[2].min(2)));
        }
    }
    for (list, (colour, level)) in lists
        .makeup
        .iter()
        .zip([(0, 1), (2, 3), (4, 5)].map(|(c, l)| (look.makeup[c], look.makeup[l])))
    {
        // index 0 of a list is none, then three intensities of each colour
        if colour > 0 {
            if let Some(file) = list.get(3 * (colour - 1) + 1 + level.min(2)) {
                out.push(file.clone());
            }
        }
    }
    out
}

/// The eyebrow shapes the install has for a head target prefix (`UH`, `UE`, `UD`): the numbers `n` of
/// `<prefix>_BRW_<n>a_0` models, in order (pass 732). `UH_BRW_BASa_0` is the base, not a shape.
pub fn brow_shapes(rm: &ResMan, prefix: &str) -> Vec<u32> {
    let Some(mmh) = filetype::from_extension("mmh") else {
        return Vec::new();
    };
    (1..40)
        .filter(|n| rm.has(&format!("{prefix}_brw_{n:02}a_0").to_lowercase(), mmh))
        .collect()
}

/// The numbers `n` of the `<prefix>_<group>_<n>a_0` morph-target models the install has (`group` `EYE`, `NOS`, `MTH`...),
/// in order (pass 738). Like [`brow_shapes`] for any group.
pub fn group_shapes(rm: &ResMan, prefix: &str, group: &str) -> Vec<u32> {
    let Some(mmh) = filetype::from_extension("mmh") else {
        return Vec::new();
    };
    (1..100)
        .filter(|n| rm.has(&format!("{prefix}_{group}_{n:02}a_0").to_lowercase(), mmh))
        .collect()
}

/// The morph targets an extra slider drives (pass 738, GUESSED: no table in the install maps a slider to its targets, and
/// the exe's creator was not read for it). The sliders of one mesh group take targets of that group spread over its
/// numbers (`slot` of `of` sliders takes the `slot * len / of`-th), each at weight `(value - 2) / 2` (the slider's own start
/// is 2 of 0 to 4, so the untouched slider adds nothing and the ends add or subtract the whole target).
pub fn extra_target(numbers: &[u32], slot: usize, of: usize, value: usize) -> Option<(u32, f32)> {
    if numbers.is_empty() || of == 0 || value == 2 {
        return None;
    }
    let n = numbers[(slot * numbers.len() / of).min(numbers.len() - 1)];
    Some((n, (value as f32 - 2.0) / 2.0))
}

/// The origin that the choices lead to: a row of `background_defaults`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub id: i32,
    pub label: String,
    pub start_area: String,
    pub start_waypoint: String,
    /// The hero's blueprint (`default_*.utc`).
    pub template: String,
    pub name_male: u32,
    pub name_female: u32,
    pub last_name: u32,
    /// The ability the origin gives at the start (`Ability`, an ability id; 0 for none).
    pub ability: i32,
}

/// The id of the origin row for the choices (race, class and background all chosen).
pub fn origin_id(race: u32, class: u32, background: u32) -> i32 {
    (race * 1000 + class * 100 + background) as i32
}

/// The origin of `choices` in the `background_defaults` table. None if the combination has no row.
pub fn origin(defaults: &Table, choices: &Choices) -> Option<Origin> {
    let id = origin_id(choices.race, choices.class, choices.background);
    let row = defaults.find_row("ID", &id.to_string())?;
    let blueprint = row.string("Template");
    if blueprint.is_empty() || blueprint == "****" {
        return None;
    }
    Some(Origin {
        id,
        label: row.string("Label").to_string(),
        start_area: row.string("StartArea").to_string(),
        start_waypoint: row.string("StartWP").to_string(),
        template: blueprint
            .strip_suffix(".utc")
            .unwrap_or(blueprint)
            .to_string(),
        name_male: row.int("DefaultNameMale") as u32,
        name_female: row.int("DefaultNameFemale") as u32,
        last_name: row.int("LastName") as u32,
        ability: row.int("Ability"),
    })
}

/// The `AbilityType` of a talent, a spell and a skill (`abilitytype`).
pub const ABILITY_TALENT: i32 = 1;
pub const ABILITY_SPELL: i32 = 2;
pub const ABILITY_SKILL: i32 = 3;
/// The `GUIType` of the skills (`guitypes` row 13).
pub const GUI_SKILL: i32 = 13;

/// The GUI type of a class's talents: the `guitypes` row whose `Ability` is the class's ability
/// (`cla_data` column `Star`, 4022 for the warrior).
pub fn class_gui_type(guitypes: &Table, class_ability: i32) -> Option<i32> {
    (0..guitypes.row_count())
        .filter_map(|i| guitypes.row(i))
        .find(|row| row.int("Ability") == class_ability)
        .map(|row| row.int("ID"))
}

/// The abilities the Skills, Talents or Spells screen lists for a kind (`AbilityType`) and GUI
/// type (`GUIType`): the rows of `abi_base` that the creation shows (`ShowInCharGen` bit 1), in
/// table order. The engine's `FindAbilityChains` builds the same lists (the chains by prerequisite
/// are not read yet; the screen checks the prerequisites when an ability is spent).
pub fn chain_members(abilities: &Table, kind: i32, gui_type: i32) -> Vec<i32> {
    (0..abilities.row_count())
        .filter_map(|i| abilities.row(i))
        .filter(|row| {
            row.int("AbilityType") == kind
                && row.int("GUIType") == gui_type
                && row.int("ShowInCharGen") & 1 != 0
        })
        .map(|row| row.int("ID"))
        .collect()
}

/// The talents the Talents page lists for a creature that owns `owned`, by the exe's chain builder (`FUN_0062dcd0`, called
/// from `FindAbilityChains`'s handler 0x719450 through 0x719a90 and 0x62e9c0). For each `abi_base` talent it reads the
/// `guitypes` row of its `GUIType`: a row whose `Flags` has bit 1 (Archery, Dual Weapon, Weapon and Shield, Two Handed:
/// `CombatTraining` 1) lists only for a humanoid creature (0x6a25a0 -> 0x69f030, the appearance's `CombatModelTree` names
/// `combat_humanoid`: `IsHumanoid`), and a row with an `Ability` (the class and specialization trees, 4022 for the warrior)
/// lists only for a creature that holds it (0x71bec0). There is no class column: the warrior-only trees (Weapon and
/// Shield, Two Handed) are held back by their first talents' `PrereqAbility` 4022 (shown locked to others), and Dual Weapon
/// and Archery are open to every humanoid. The exe also hides the Hidden type (12) and the `Orphanage` rows (5, 6, 16 to
/// 18) unless owned (the second is a read of the column's hash 0x6ccfcddc, not confirmed); the port does not list those.
/// The trees that hold an `Ability` come first (the class's, then a specialization's), the weapon styles after, each in
/// table order.
pub fn talent_chain_members(
    abilities: &Table,
    guitypes: &Table,
    owned: &[i32],
    humanoid: bool,
) -> Vec<i32> {
    let visible = |gui: i32| -> Option<bool> {
        let row = guitypes.row(guitypes.row_for_numeric_id(gui)?)?;
        if gui == GUI_HIDDEN || row.int("Orphanage") != 0 {
            return None;
        }
        if row.int("Flags") & 1 != 0 && !humanoid {
            return None;
        }
        let ability = row.int("Ability");
        (ability == 0 || owned.contains(&ability)).then_some(ability != 0)
    };
    let mut class_trees = Vec::new();
    let mut styles = Vec::new();
    for i in 0..abilities.row_count() {
        let Some(row) = abilities.row(i) else {
            continue;
        };
        if row.int("AbilityType") != ABILITY_TALENT || row.int("ShowInCharGen") & 1 == 0 {
            continue;
        }
        match visible(row.int("GUIType")) {
            Some(true) => class_trees.push(row.int("ID")),
            Some(false) => styles.push(row.int("ID")),
            None => {}
        }
    }
    class_trees.extend(styles);
    class_trees
}

/// The `guitypes` row of the Hidden talents (they are listed only to a creature that owns them; the port lists none).
pub const GUI_HIDDEN: i32 = 12;

/// The GUI types of the four spell schools (`guitypes` rows Creation 1, Primal 2, Entropy 3, Spirit
/// 4). A spellcasting class's Spells screen lists them with its own spells (guess: the schools are
/// the spells a mage can take at once; the Wizard's own GUI type 102 holds only Arcane Bolt and
/// Arcane Shield, which cannot use the second point at level 1).
pub const GUI_SCHOOLS: [i32; 4] = [1, 2, 3, 4];

/// The spells the Spells screen lists for a class whose GUI type is `class_gui`: the class's own
/// spell chain and the four schools, in that order. Empty for a class that casts no spells (the
/// warrior and the rogue), so their Spells screen stays empty.
pub fn spell_chain_members(abilities: &Table, class_gui: i32) -> Vec<i32> {
    let own = chain_members(abilities, ABILITY_SPELL, class_gui);
    if own.is_empty() {
        return own;
    }
    let mut ids = own;
    for school in GUI_SCHOOLS {
        ids.extend(chain_members(abilities, ABILITY_SPELL, school));
    }
    ids
}

/// The attribute point pool (`Attribute_points`, property 34), and the skill (35), talent and spell
/// (36) and specialisation (38) pools. The creation script `sys_chargen` spends them.
pub const POOL_ATTRIBUTES: i32 = 34;
pub const POOL_SKILLS: i32 = 35;
pub const POOL_TALENTS: i32 = 36;
pub const POOL_SPECIALIZATION: i32 = 38;

/// The attribute points a new hero of `class` spends on the Attributes screen: the player's choice, which the
/// harness makes the way a player of that class would (a warrior on STR and CON, a mage on MAG and WIL, a
/// rogue on DEX and CON). The pool holds five points at creation (property 34); the table spends them all.
pub fn starting_attribute_spend(class: u32) -> &'static [(i32, i32)] {
    match class {
        CLASS_WARRIOR => &[(STRENGTH, 3), (CONSTITUTION, 2)],
        CLASS_WIZARD => &[(MAGIC, 3), (WILLPOWER, 2)],
        _ => &[(DEXTERITY, 3), (CONSTITUTION, 2)],
    }
}

impl World {
    /// Spend the creation's talent and skill points of `hero` as the Talents and Skills screens do: one point per
    /// ability, taken from the candidates in table order (the talents the Talents page lists, [`talent_chain_members`]: the class's
    /// tree, then the weapon styles; and the skill chain), through the creation script's assign-ability event (branch 0). The
    /// selection skips abilities whose prerequisites are unmet. Returns (talents, skills) spent. The table order
    /// is a guess at the player's choice (see gaps/playthrough-blockers.md, pass 57).
    pub fn spend_starting_talents(&mut self, hero: ObjectId, class: u32) -> (i32, i32) {
        let (Some(abilities), Some(guitypes)) = (self.twoda("abi_base"), self.twoda("guitypes"))
        else {
            return (0, 0);
        };
        let mut owned = self.creature_ability_list(hero);
        owned.extend(self.class_starting_abilities(class));
        let humanoid = self.creature_is_humanoid(hero);
        let talents = talent_chain_members(&abilities, &guitypes, &owned, humanoid);
        let skills = chain_members(&abilities, ABILITY_SKILL, GUI_SKILL);
        let talents = self.spend_ability_pool(hero, POOL_TALENTS, &talents);
        let skills = self.spend_ability_pool(hero, POOL_SKILLS, &skills);
        (talents, skills)
    }

    /// `StartingAbility1` and `StartingAbility2` of a `cla_data` class row (0 where it names none).
    pub fn class_starting_abilities(&mut self, class: u32) -> Vec<i32> {
        let Some(classes) = self.twoda("cla_data") else {
            return Vec::new();
        };
        let Some(row) = classes.find_row("ID", &class.to_string()) else {
            return Vec::new();
        };
        ["StartingAbility1", "StartingAbility2"]
            .into_iter()
            .map(|column| row.int(column))
            .filter(|&ability| ability > 0)
            .collect()
    }

    /// Whether creature `id` is humanoid in the engine's sense (`IsHumanoid`, 0x69f030; see [`talent_chain_members`]).
    pub fn creature_is_humanoid(&mut self, id: ObjectId) -> bool {
        self.ensure_creature(id) && {
            let appearance = crate::script::funcs_state::appearance_of(self, id);
            self.rules.tables().is_humanoid_appearance(appearance)
        }
    }

    /// Give a new hero the abilities its class starts with: `StartingAbility1` and `StartingAbility2` of its `cla_data` row
    /// (warrior 4022, mage 4023, rogue 4020 and 603 Dirty Fighting). The prerequisites of the class's talents name the first
    /// (`PrereqAbility` 4022, 4020, 4023), and every real rogue hero of the 21 saves holds both. No call in `sys_chargen`
    /// gives them (the class scripts do, with a default build the port leaves out), so the creation grants them here.
    pub fn grant_class_abilities(&mut self, hero: ObjectId, class: u32) {
        let Some(classes) = self.twoda("cla_data") else {
            return;
        };
        let Some(row) = classes.find_row("ID", &class.to_string()) else {
            return;
        };
        for column in ["StartingAbility1", "StartingAbility2"] {
            self.grant_ability(hero, row.int(column));
        }
    }

    /// Take one ability from `candidates` for each point of `pool` (see [`World::spend_starting_talents`]).
    fn spend_ability_pool(&mut self, hero: ObjectId, pool: i32, candidates: &[i32]) -> i32 {
        let mut spent = 0;
        for &ability in candidates {
            if self.creature_property(hero, pool, 0) < 1.0 {
                break;
            }
            let before = self.creature_property(hero, pool, 0);
            if self.assign_chargen_ability(hero, ability, false)
                && self.creature_property(hero, pool, 0) < before
            {
                spent += 1;
            }
        }
        spent
    }

    /// Spend the creation's attribute pool of `hero` as a player of `class` would (see
    /// [`starting_attribute_spend`]), one point at a time through the creation script's assign event (the one
    /// the Attributes screen sends). Returns the points spent; the pool is empty after a full spend.
    pub fn spend_starting_attributes(&mut self, hero: ObjectId, class: u32) -> i32 {
        let mut spent = 0;
        for &(attribute, points) in starting_attribute_spend(class) {
            for _ in 0..points {
                if self.creature_property(hero, POOL_ATTRIBUTES, 0) < 1.0 {
                    return spent;
                }
                if self.chargen_event(hero, EventType::CHARGEN_ASSIGN_ATTRIBUTES, &[attribute, 1]) {
                    spent += 1;
                }
            }
        }
        spent
    }
}

impl World {
    /// Run the creation script `sys_chargen` for `event` on `hero`, with `ints` as the event's
    /// integers (what the script reads with GetEventInteger). The script does the rules work of
    /// character creation (the race and class bases, the attribute pool and the points), so the
    /// port does not repeat it. Returns the script's result.
    pub fn chargen_event(&mut self, hero: ObjectId, event: EventType, ints: &[i32]) -> bool {
        let mut ev = Event::new(event, hero, hero);
        for (i, value) in ints.iter().enumerate() {
            ev.set_int(i as i32, *value);
        }
        // The autolevel (event 56) spends the points of the companion it runs for. Its own SetCanLevelUp must
        // not level the companion again (the hook autolevels on a set flag), so the guard is up while it runs.
        let autolevel = event == EventType::AUTOLEVEL;
        if autolevel {
            self.game.set_int(hero, "AUTOLEVEL_BUSY", 1);
        }
        // During fresh creation, IsHero identifies the player before entering a module.
        // sys_chargen uses it when granting the HIDDEN_PLAYER ability.
        let is_creating_hero = self.hero.is_none() && self.is_player_character(hero);
        if is_creating_hero {
            self.hero = Some(hero);
        }
        let ran = self.run_script("sys_chargen", &ev.into_value());
        if is_creating_hero {
            self.hero = None;
        }
        if autolevel {
            self.game.set_int(hero, "AUTOLEVEL_BUSY", 0);
        }
        ran
    }

    /// Awakening sends selections to its module with the chosen id in integer 0 and mode 1.
    pub fn awakening_creation_select(&mut self, hero: ObjectId, event: EventType, choice: u32) {
        let Some(module) = self.module() else {
            return;
        };
        let mut event = Event::new(event, hero, module);
        event.set_object(0, hero);
        event.set_int(0, choice as i32);
        event.set_int(1, 1);
        let temporary_hero = self.hero.is_none();
        if temporary_hero {
            self.hero = Some(hero);
        }
        self.dispatch(event);
        if temporary_hero {
            self.hero = None;
        }
    }

    /// Finish a fresh Awakening Warden through the shipped background and end events.
    pub fn finish_awakening_creation(
        &mut self,
        hero: ObjectId,
        background: u32,
        quick_start: bool,
    ) -> Option<(String, String)> {
        // The original talent check reads the replicated attributes while the
        // creation script is spending points, before publishing their new bases.
        use crate::rules::{tables::STRENGTH, PROPERTY_BASE};
        let attributes = std::array::from_fn(|i| {
            self.creature_property(hero, STRENGTH + i as i32, PROPERTY_BASE)
        });
        self.game.awakening_creation_attributes = Some((hero, attributes));
        self.awakening_creation_select(hero, EventType::CHARGEN_SELECT_BACKGROUND, background);
        let opening = self.awakening_opening(hero, i32::from(quick_start));
        self.game.awakening_creation_attributes = None;
        self.prune_creation_shortcuts(hero);
        opening
    }

    /// Select Awakening's opening in import mode, then give the saved Warden to the import event.
    pub fn finish_awakening_import(
        &mut self,
        hero: ObjectId,
        source: &crate::save_session::Restore,
    ) -> Option<(String, String)> {
        let module = self.module()?;
        let opening = self.awakening_opening(ObjectId::INVALID, 4)?;
        for warning in self.import_origins_hero(hero, source) {
            eprintln!("warning: import: {warning}");
        }
        let source_equipment: Vec<_> = self
            .equipped_of(hero)
            .into_iter()
            .chain(self.other_set_of(hero))
            .map(|(_, item)| item)
            .collect();
        let mut event = Event::new(EventType::CHARGEN_IMPORT_HERO, hero, module);
        event.set_object(0, hero);
        self.dispatch(event);
        // The opening's upgrade kit returns the Warden's displaced armor and weapons to the party.
        let carried = self.carried_of(hero);
        for item in source_equipment {
            if carried.contains(&item) {
                self.put_in_backpack(item);
            }
        }
        Some(opening)
    }

    fn awakening_opening(&mut self, hero: ObjectId, choice: i32) -> Option<(String, String)> {
        let module = self.module()?;
        let first_request = self.game.requests.len();
        let mut event = Event::new(EventType::CHARGEN_END, hero, module);
        event.set_object(0, hero);
        event.set_int(0, 0);
        event.set_int(1, choice);
        self.dispatch(event);
        self.take_creation_destination(first_request)
    }

    /// The exit code tells the shipped script to generate a default hero, finish Quick Play,
    /// or keep the selections completed in advanced creation.
    pub fn finish_origins_creation(
        &mut self,
        hero: ObjectId,
        exit: i32,
    ) -> Option<(String, String)> {
        let first_request = self.game.requests.len();
        self.chargen_event(hero, EventType::CHARGEN_END, &[0, exit]);
        // sys_chargen 0x720b signals module event 1027 asynchronously. Its
        // transition selects the first area before that area's enter scripts run.
        self.dispatch_signalled();
        self.prune_creation_shortcuts(hero);
        self.take_creation_destination(first_request)
    }

    fn take_creation_destination(&mut self, first_request: usize) -> Option<(String, String)> {
        let requests = &mut self.game.requests;
        let index = requests[first_request..]
            .iter()
            .rposition(|request| request.routine == "DoAreaTransition")?;
        let request = requests.remove(first_request + index);
        let [nwscript::Variable::String(area), nwscript::Variable::String(waypoint)] =
            request.args.as_slice()
        else {
            return None;
        };
        Some((area.clone(), waypoint.clone()))
    }

    /// Replace the draft's blueprint. Dispose of its old item objects before dropping the
    /// creature record. The shared inventory of a draft PC also belongs to that selection.
    pub fn set_creature_blueprint(&mut self, id: ObjectId, resref: &str) {
        if !self.contains(id) {
            return;
        }
        let mut items = self.inventory_of(id)
            .map(|inventory| inventory.all().collect::<Vec<_>>())
            .unwrap_or_default();
        if self.hero().is_none() && self.is_player_character(id) {
            items.extend(self.backpack().all());
        }
        for item in items {
            self.destroy_object(item);
        }
        self.object_mut(id).unwrap().resref = resref.to_owned();
        self.rules.creatures.remove(&id);
    }

    /// Forget the base of property `prop` of creature `id`, so the derived value applies again.
    pub fn clear_base(&mut self, id: ObjectId, prop: i32) {
        if let Some(creature) = self.rules.creatures.get_mut(&id) {
            creature.bases.remove(&prop);
        }
    }

    /// Let the class row's values stand for a new hero's health, mana, attack and defense. The creation
    /// scripts set these bases (SELECT_RACE writes attack and defense 0, the wizard's script writes health 1
    /// and mana 0), and the saves hold the row's values instead: Attack is the row's BaseAttack (60 for a
    /// warrior, 55 rogue, 50 mage) and Defense its BaseDefense (45, 50, 40), at every level (pass 42, and the
    /// coordinator's column check of cla_data). So the four bases are cleared, and the derived values apply.
    pub fn clear_class_derived_bases(&mut self, id: ObjectId) {
        use crate::rules::tables::{ATTACK, DEFENSE, HEALTH, MANA_STAMINA};
        for prop in [HEALTH, MANA_STAMINA, ATTACK, DEFENSE] {
            self.clear_base(id, prop);
        }
    }

    /// The race of creature `id` (its `race_base` row), as the port holds it. None for a creature with no record.
    pub fn creature_race_of(&self, id: ObjectId) -> Option<i32> {
        self.rules.creatures.get(&id).map(|c| c.race)
    }

    /// Set the race of creature `id` (the `race_base` row its attribute adjustments come from).
    pub fn set_creature_race(&mut self, id: ObjectId, race: i32) {
        if self.ensure_creature(id) {
            if let Some(creature) = self.rules.creatures.get_mut(&id) {
                creature.race = race;
            }
        }
    }

    /// The abilities creature `id` has, in the order added.
    pub fn creature_ability_list(&mut self, id: ObjectId) -> Vec<i32> {
        if !self.ensure_creature(id) {
            return Vec::new();
        }
        self.rules
            .creatures
            .get(&id)
            .map(|c| c.abilities.clone())
            .unwrap_or_default()
    }

    /// Apply a selection from character creation or level-up. The movie sends a negative ID when
    /// undoing a purchase. Keep that sign for the script that spends or refunds the point.
    pub fn assign_chargen_ability(
        &mut self,
        id: ObjectId,
        selection: i32,
        specialization: bool,
    ) -> bool {
        let Some(ability) = selection.checked_abs().filter(|&id| id > 0) else {
            return false;
        };
        let owned = self.creature_ability_list(id);
        let has_ability = owned.contains(&ability);
        if (selection < 0) != has_ability {
            return false;
        }
        if selection > 0 && !self.can_learn_ability(id, ability) {
            return false;
        }
        self.chargen_event(
            id,
            EventType::CHARGEN_ASSIGN_ABILITIES,
            &[selection, i32::from(specialization)],
        )
    }

    /// The level whose points are being spent. Level-up grants the next level's points before it
    /// commits the level to the creature, and character creation uses the creature's current level.
    pub fn ability_learning_level(&mut self, id: ObjectId) -> f32 {
        let level = self.creature_property(id, LEVEL, 1);
        let cap = self.rules.tables().level_cap() as f32;
        if self.game.int(id, "CanLevelUp") != 0 && level < cap {
            level + 1.0
        } else {
            level
        }
    }

    pub(crate) fn can_learn_ability(&mut self, id: ObjectId, ability: i32) -> bool {
        let level = self.ability_learning_level(id);
        self.ability_prerequisites_met_at_level(id, ability, level)
    }

    /// Whether creature `id` meets the prerequisites of ability `ability` (an `abi_base` row): `PrereqLevel` at most its level,
    /// `PrereqAbility` held (when set), and its `PrereqAttribute` base at least `PrereqAttValue`.
    /// The native eligibility routine reads the replicated base at 0x71a230.
    /// 0x71e534 fills this field with the property base from 0x6436b0.
    pub fn ability_prerequisites_met(&mut self, id: ObjectId, ability: i32) -> bool {
        let level = self.creature_property(id, LEVEL, 1);
        self.ability_prerequisites_met_at_level(id, ability, level)
    }

    fn ability_prerequisites_met_at_level(&mut self, id: ObjectId, ability: i32, level: f32) -> bool {
        let Some(abilities) = self.twoda("abi_base") else {
            return false;
        };
        let Some(row) = abilities.find_row("ID", &ability.to_string()) else {
            return false;
        };
        let owned = self.creature_ability_list(id);
        self.ability_row_prerequisites_met(id, row, &owned, level)
    }

    /// Check an already resolved ability row using the creature's held abilities and learning level.
    pub fn ability_row_prerequisites_met(
        &mut self,
        id: ObjectId,
        row: Row<'_>,
        owned: &[i32],
        level: f32,
    ) -> bool {
        let kind = row.int("AbilityType");
        if kind == ABILITY_SPELL {
            let class = self.creature_property(id, crate::rules::tables::CURRENT_CLASS, 0) as i32;
            if self.rules.tables().class(class).is_some_and(|class| !class.uses_mana) {
                return false;
            }
        }
        if matches!(kind, ABILITY_TALENT | ABILITY_SPELL) {
            let gui = row.int("GUIType");
            let gate = self.twoda("guitypes").and_then(|types| {
                types.row(types.row_for_numeric_id(gui)?).map(|row| row.int("Ability"))
            }).unwrap_or_default();
            if gate > 0 && !owned.contains(&gate) {
                return false;
            }
        }
        let prereq = row.int("PrereqAbility");
        if row.int("PrereqLevel") as f32 > level || (prereq > 0 && !owned.contains(&prereq)) {
            return false;
        }
        let attribute = row.int("PrereqAttribute");
        attribute <= 0 || {
            let creation_base = self
                .game
                .awakening_creation_attributes
                .as_ref()
                .filter(|(hero, _)| *hero == id)
                .and_then(|(_, attributes)| {
                    let index = usize::try_from(attribute - crate::rules::tables::STRENGTH).ok()?;
                    attributes.get(index).copied()
                });
            let base = creation_base.unwrap_or_else(|| {
                self.creature_property(id, attribute, crate::rules::PROPERTY_BASE)
            });
            base >= row.int("PrereqAttValue") as f32
        }
    }

    /// Give creature `id` the ability `ability` (what AddAbility does), once.
    pub fn grant_ability(&mut self, id: ObjectId, ability: i32) {
        if ability <= 0 || !self.ensure_creature(id) {
            return;
        }
        if let Some(creature) = self.rules.creatures.get_mut(&id) {
            if !creature.abilities.contains(&ability) {
                creature.abilities.push(ability);
            }
        }
    }

    /// Take `ability` from the creature's list (the harness's `unlearn`, to see a skill-gated reply close). No passive
    /// property is taken back, unlike `RemoveAbility`.
    pub fn revoke_ability(&mut self, id: ObjectId, ability: i32) {
        if let Some(creature) = self.rules.creatures.get_mut(&id) {
            creature.abilities.retain(|&a| a != ability);
        }
    }

    /// The creation's hero of `origin` as the new game makes it: the origin's blueprint, the race and
    /// the class, the race and class selection of `sys_chargen`, then the class's script (see
    /// [`World::run_class_script`]). The module must be loaded. Returns the hero object.
    pub fn make_origin_hero(&mut self, origin: &Origin, race: u32, class: u32) -> ObjectId {
        let hero = self.create_fake_pc();
        self.set_creature_blueprint(hero, &origin.template);
        self.set_player_class(hero, class as i32, 1);
        self.set_creature_race(hero, race as i32);
        self.chargen_event(hero, EventType::CHARGEN_SELECT_RACE, &[0, race as i32]);
        self.chargen_event(hero, EventType::CHARGEN_SELECT_CLASS, &[0, class as i32]);
        self.select_origin_background(hero, origin);
        self.run_class_script(hero, class);
        // The bases of health and mana are the class row's, for every class (`NewGame::rebuild_hero`); the
        // wizard's script sets them to 1 and 0, so they are cleared after it too
        self.clear_class_derived_bases(hero);
        hero
    }

    /// The background selection of the creation (`sys_chargen` event 55, branch 0x77B): the script selects the race and
    /// the class again and loads the origin's template with `LoadItemsFromTemplate(hero, Template, 1)` (0x3087), which
    /// clears the items the race and class selections gave (the common clothes of `default_player`, event 46 and
    /// 47) and wears the template's `Equip_ItemList` instead. Event integer 0 is the background number of the origin
    /// row (`race * 1000 + class * 100 + background`, 0x4734). Without it the hero wore the class clothes and carried the
    /// origin's armour (Dwarf Noble: Armor 1.75 instead of 6, gaps/playthrough-blockers.md pass 418).
    pub fn select_origin_background(&mut self, hero: ObjectId, origin: &Origin) -> bool {
        let background = origin.id % 100;
        self.chargen_event(hero, EventType::CHARGEN_SELECT_BACKGROUND, &[background, 0])
    }

    /// Run the class's script for `hero` when the creation ends: `wizard.ncs` gives a mage its starting
    /// gear and abilities (the staff `gen_im_wep_mag_sta_mgs` and the robe `gen_im_cth_mag_cha`, which it
    /// creates unconditionally, and the Wizard's abilities). Then the health and mana bases are cleared,
    /// so the class row's derived values stand (the script sets them to 1 and 0, see
    /// `NewGame::rebuild_hero`). Only the wizard's script runs here: `warrior.ncs` and `rogue.ncs` create
    /// a 35-item, level-scaling set (`SetCreatureProperty` 48 times), and their part in the creation is
    /// not verified, so a warrior or rogue keeps its template's gear. The caller of the script is not
    /// decoded, so the port runs it here. False for another class, or when the script fails.
    pub fn run_class_script(&mut self, hero: ObjectId, class: u32) -> bool {
        if class != CLASS_WIZARD {
            return false;
        }
        let event = Event::new(EventType::CHARGEN_SELECT_CLASS, hero, hero).into_value();
        let ran = self.run_script("wizard", &event);
        self.clear_class_derived_bases(hero);
        ran
    }

    /// Keep the value of a creator slider the port draws nothing from yet (the make-up, tattoo, eyebrow style, stubble,
    /// eye, nose and mouth sliders of the Appearance page) on the hero as the object local int `APPEARANCE_SLIDER_<label>` (the slider's
    /// label string reference). The morph and tint work reads it back with [`World::look_slider`]; it stays with the hero
    /// the way the voice set does.
    pub fn set_look_slider(&mut self, id: ObjectId, label: u32, value: i32) {
        use crate::script::funcs_object::slot;
        if let Some(object) = self.object_mut(id) {
            object.vars.set_in(
                slot::INT,
                format!("APPEARANCE_SLIDER_{label}"),
                nwscript::Variable::Int(value),
            );
        }
    }

    /// The value of the creator slider `label` the hero keeps, None when it was never set.
    pub fn look_slider(&self, id: ObjectId, label: u32) -> Option<i32> {
        use crate::script::funcs_object::slot;
        match self
            .object(id)?
            .vars
            .get_in(slot::INT, &format!("APPEARANCE_SLIDER_{label}"))
        {
            Some(nwscript::Variable::Int(value)) => Some(*value),
            _ => None,
        }
    }

    /// Set the voice set of `id` (what SetSoundSet does): the `SoundSet` name the voice screen sent.
    pub fn set_voice_set(&mut self, id: ObjectId, sound_set: &str) {
        self.game.set(
            id,
            crate::script::funcs_sound::SOUND_SET_KEY,
            nwscript::Variable::String(sound_set.to_string()),
        );
    }
}

/// The appearance type (the row of the appearances worksheet) of a race, from `race_base`.
pub fn appearance_of_race(races: &Table, race: u32) -> Option<i64> {
    let row = races.find_row("ID", &race.to_string())?;
    let appearance = row.int("Appearance");
    (appearance > 0).then_some(i64::from(appearance))
}

#[cfg(test)]
mod tests {
    #[test]
    fn changing_the_draft_origin_clears_its_private_and_shared_gear() {
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        let owned = world.create_item(hero, "old_draft_item", "", 1).unwrap();
        let shared = world.create_item(hero, "old_draft_key", "", 1).unwrap();
        world.object_mut(shared).unwrap().overrides.plot = Some(true);
        assert!(world.put_in_backpack(shared));

        world.set_creature_blueprint(hero, "default_mage");
        assert!(!world.contains(owned));
        assert!(!world.contains(shared));
        assert!(world.backpack().carried.is_empty());
        assert_eq!(world.object(hero).unwrap().resref, "default_mage");
    }

    #[test]
    fn a_talent_requires_the_base_attribute_even_with_a_modifier() {
        use crate::rules::tables::STRENGTH;
        let mut world = crate::world::test_world();
        let hero = world.create_fake_pc();
        world.ensure_creature(hero);
        world.script.twodas.preset(
            "abi_base",
            crate::rules::tables::testing::table(
                "ID AbilityType PrereqAbility PrereqLevel PrereqAttribute PrereqAttValue\n3 1 3000 0 1 34\n",
            ),
        );
        world.grant_ability(hero, 3000);
        world.rules.set_base(hero, STRENGTH, 33.0);
        world.rules.set_modifier(hero, STRENGTH, 4.0);
        assert_eq!(
            world.creature_property(hero, STRENGTH, crate::rules::PROPERTY_TOTAL),
            37.0
        );
        assert!(!world.ability_prerequisites_met(hero, 3));
        world.rules.set_base(hero, STRENGTH, 34.0);
        assert!(world.ability_prerequisites_met(hero, 3));
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening"]
    fn awakening_quick_play_checks_talents_against_published_starting_attributes() {
        use crate::{
            campaigns::Campaigns, events::EventType, rules::tables::STRENGTH, world::World,
        };
        use std::{path::PathBuf, sync::Arc};

        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&game);
        let awakening = campaigns.campaign(super::MODULE_AWAKENING).unwrap();
        let (resources, names) = campaigns.mount(&game, awakening).unwrap();
        let mut world = World::new(Arc::new(resources));
        world.set_resource_names(&names);
        world.load_module(awakening).unwrap();
        let hero = world.create_fake_pc();
        world.set_creature_blueprint(hero, "default_player");
        world.set_player_class(hero, 1, 1);
        world.set_creature_race(hero, 1);
        world.awakening_creation_select(hero, EventType::CHARGEN_SELECT_RACE, 1);
        world.awakening_creation_select(hero, EventType::CHARGEN_SELECT_CLASS, 1);
        world.grant_class_abilities(hero, 1);
        world.clear_class_derived_bases(hero);
        world.enter_module(hero);
        assert_eq!(
            world.finish_awakening_creation(hero, 6, true),
            Some(("int100ar_exterior".into(), "int100wp_start".into()))
        );
        assert_eq!(world.rules.base(hero, STRENGTH), 46.0);
        assert_eq!(world.rules.base(hero, super::POOL_TALENTS), 2.0);
        let abilities = world.creature_ability_list(hero);
        assert!(abilities.contains(&3000));
        assert!(!abilities.contains(&3));
        assert!(world.ability_prerequisites_met(hero, 3));
    }

    #[test]
    #[ignore = "needs DAO_PATH with Awakening and DAO_SAVES with original Slots 2 and 21"]
    fn awakening_applies_its_creation_script_to_imported_wardens() {
        use crate::{
            campaigns::Campaigns,
            rules::tables::{EXPERIENCE, LEVEL},
        };
        use std::{path::PathBuf, sync::Arc};

        let game = PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let saves = PathBuf::from(std::env::var_os("DAO_SAVES").expect("DAO_SAVES"));
        let campaigns = Campaigns::discover(&game);
        let awakening = campaigns.campaign(super::MODULE_AWAKENING).unwrap();
        let (resources, names) = campaigns.mount(&game, awakening).unwrap();
        let resources = Arc::new(resources);

        for (slot, level, xp) in [(2, 18.0, 102_001.0), (21, 22.0, 157_877.0)] {
            let bytes = std::fs::read(saves.join(format!("Slot_{slot}/savegame.das"))).unwrap();
            let root = crate::das::parse(&bytes).unwrap();
            let saved = crate::save_session::restore_from_tree(&root).unwrap();
            let mut world = super::World::new(Arc::clone(&resources));
            world.set_resource_names(&names);
            world.load_module(awakening).unwrap();
            let hero = world.create_fake_pc();
            world.rules.set_base(hero, super::POOL_SKILLS, 1.0);
            world.enter_module(hero);
            let (area, waypoint) = world.finish_awakening_import(hero, &saved).unwrap();
            assert_eq!(area, "int100ar_exterior");
            assert_eq!(waypoint, "int100wp_start");
            assert_eq!(world.rules.base(hero, LEVEL), level, "slot {slot}");
            assert_eq!(world.rules.base(hero, EXPERIENCE), xp, "slot {slot}");
            assert!(world.known_recipe_ids().starts_with(&saved.recipes));
            if slot == 2 {
                assert_eq!(world.rules.base(hero, super::POOL_SKILLS), 0.0);
                assert_eq!(world.game.int(hero, "Money"), 70_647);
                assert_eq!(world.game.int(hero, "MaxInventory"), 90);
                let returned_gear = [
                    "gen_im_arm_bot_lgt_rlr",
                    "gen_im_arm_cht_lgt_rlr",
                    "gen_im_arm_glv_lgt_rlr",
                    "gen_im_wep_mel_dag_enc",
                    "gen_im_wep_mel_lsw_mes",
                ];
                for template in returned_gear {
                    assert!(world.backpack().carried.iter().any(|&item| {
                        world
                            .object(item)
                            .is_some_and(|entry| entry.resref == template)
                    }));
                }
            }
            assert!(!world.party_pool().iter().any(|item| {
                world
                    .rules
                    .items
                    .get(item)
                    .is_some_and(|record| record.base_item == super::World::RECIPE_BASE_ITEM)
            }));
            if slot == 21 {
                assert_eq!(world.rules.base(hero, super::POOL_SPECIALIZATION), 1.0);
            }
        }
    }

    /// A hero file reads back as it was written, and a file with no class or a short look is refused.
    #[test]
    fn a_hero_file_round_trips() {
        let choices = Choices {
            gender: 2,
            race: 3,
            class: 1,
            background: 4,
            specialization: 0,
            name: "Aveline".into(),
            voice: "female_human_a".into(),
            look: Look {
                head: 5,
                hair: 6,
                hair_color: 7,
                skin: 2,
                eyes: 1,
                beard: 0,
                brow: 3,
                makeup: [1, 2, 0, 1, 2, 0],
                tattoo: [1, 0, 2],
                brow_style: 4,
            },
        };
        assert_eq!(
            Choices::from_hero_file(&choices.to_hero_file()),
            Some(choices.clone())
        );
        assert_eq!(Choices::from_hero_file("class=0\nlook=1\n"), None);
    }

    /// Pass 738: an extra slider at its start adds no target; the sliders of a group spread over its numbers, and the ends
    /// of a slider add or subtract the whole target.
    #[test]
    fn extra_sliders_spread_over_their_group_and_weigh_from_the_middle() {
        let numbers = [1, 2, 4, 5, 7, 9];
        assert_eq!(extra_target(&numbers, 0, 3, 2), None);
        assert_eq!(extra_target(&numbers, 0, 3, 4), Some((1, 1.0)));
        assert_eq!(extra_target(&numbers, 1, 3, 0), Some((4, -1.0)));
        assert_eq!(extra_target(&numbers, 2, 3, 3), Some((7, 0.5)));
        assert_eq!(extra_target(&[], 0, 1, 4), None);
    }

    use super::*;

    /// A creator slider's value stays on the hero as an object local, and a slider never set reads None.
    #[test]
    fn a_look_slider_stays_on_the_hero() {
        use crate::world::{object_type, test_world, Object};
        let mut world = test_world();
        let hero = world.insert(Object::new(object_type::CREATURE, "hero"));
        assert_eq!(world.look_slider(hero, 374723), None);
        world.set_look_slider(hero, 374723, 3);
        assert_eq!(world.look_slider(hero, 374723), Some(3));
        assert_eq!(world.look_slider(hero, 374724), None, "another slider");
    }

    #[test]
    fn origin_rows_are_race_class_background() {
        assert_eq!(origin_id(2, 1, 1), 2101);
        assert_eq!(origin_id(3, 2, 4), 3204);
        assert_eq!(origin_id(1, 3, 5), 1305);
    }

    #[test]
    fn the_origin_comes_from_the_defaults_table() {
        let text = b"2DA V2.0\n\n   ID   Label StartArea StartWP Template DefaultNameMale DefaultNameFemale LastName Ability\n0 0 **** **** **** **** 0 0 0 0\n1 3105 Noble bhn100ar_castle_cousland bhn100wp_start default_hm_noble.utc 245272 245273 363652 617\n";
        let table = Table::parse(text).unwrap();
        let choices = Choices {
            race: 3,
            class: 1,
            background: 5,
            ..Choices::default()
        };
        assert!(origin(&table, &Choices::default()).is_none());
        let origin = origin(&table, &choices).unwrap();
        assert_eq!(origin.start_area, "bhn100ar_castle_cousland");
        assert_eq!(origin.template, "default_hm_noble");
        assert_eq!(origin.name_male, 245272);
        assert!(super::origin(
            &table,
            &Choices {
                race: 3,
                class: 2,
                background: 5,
                ..Choices::default()
            }
        )
        .is_none());
    }

    #[test]
    fn a_mage_gets_its_spells_and_the_schools_and_a_warrior_none() {
        let text = b"2DA V2.0\n\n   ID AbilityType GUIType ShowInCharGen\n\
            0 200254 2 102 7\n1 200255 2 102 7\n2 10104 2 1 7\n3 14 1 101 7\n4 11006 2 0 0\n5 12008 2 4 7\n";
        let table = Table::parse(text).unwrap();
        assert_eq!(
            spell_chain_members(&table, 102),
            vec![200254, 200255, 10104, 12008]
        );
        assert!(spell_chain_members(&table, 101).is_empty());
    }

    /// Pass 693: the Talents page lists the class's tree and the weapon styles (the exe's chain builder 0x62dcd0): a
    /// rogue sees Dual Weapon, Archery and (locked behind their first talents' `PrereqAbility` 4022) the Shield tree, the
    /// warrior's class tree needs 4022 held, a creature that is not humanoid sees no weapon style.
    #[test]
    fn the_talents_page_lists_the_class_tree_and_the_weapon_styles_of_a_humanoid() {
        let abilities = Table::parse(
            b"2DA V2.0\n\n   ID AbilityType GUIType ShowInCharGen\n\
            0 14 1 101 7\n1 6 1 9 7\n2 34 1 8 7\n3 603 1 103 7\n4 617 1 10 7\n5 4020 1 12 7\n",
        )
        .unwrap();
        let guitypes = Table::parse(
            b"2DA V2.0\n\n   ID Label Ability Flags Orphanage\n\
            0 8 Archery 0 1 0\n1 9 Dual 0 1 0\n2 10 Shield 0 1 0\n3 12 Hidden 0 0 0\n\
            4 101 Warrior 4022 0 0\n5 103 Rogue 4020 0 0\n",
        )
        .unwrap();
        // a rogue who holds its hidden class ability 4020: its tree first, then the styles in table order
        let rogue = talent_chain_members(&abilities, &guitypes, &[4020], true);
        assert_eq!(rogue, vec![603, 6, 34, 617]);
        // the warrior's class tree is not listed to a rogue (it does not hold 4022), a warrior holds it
        assert!(!rogue.contains(&14));
        assert_eq!(
            talent_chain_members(&abilities, &guitypes, &[4022], true),
            vec![14, 6, 34, 617]
        );
        // a creature that is not humanoid (a dog) lists no weapon style, only the trees it holds
        assert_eq!(
            talent_chain_members(&abilities, &guitypes, &[4020], false),
            vec![603]
        );
    }

    /// Pass 641: a male's lists have the beards and the eyebrow colours, a female's have no beards.
    #[test]
    fn the_beard_and_brow_lists_come_from_the_config() {
        let config = MorphConfig::parse(
            "<morph_config><beards><human_male><resource name=\"\"/><resource name=\"hm_brd_b1a_0\"/></human_male></beards>\
             <brow_stubble_colors><resource name=\"t1_stb_wht\"/><resource name=\"t1_stb_blk\"/></brow_stubble_colors></morph_config>",
        )
        .unwrap();
        let male = Lists::new(&config, RACE_HUMAN, GENDER_MALE);
        assert_eq!(
            male.beards,
            vec!["".to_string(), "hm_brd_b1a_0".to_string()]
        );
        assert_eq!(male.brow_colors.len(), 2);
        assert!(Lists::new(&config, RACE_HUMAN, GENDER_FEMALE)
            .beards
            .is_empty());
    }

    /// Pass 641, the install: the beard and the eyebrow colour change the head the look names. Index 0 keeps the preset's
    /// own (`HM_CPS_P01` has no beard and `t1_stb_dbr` brows). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_beard_and_a_brow_colour_change_the_head() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let config = filetype::from_extension("xml")
            .and_then(|xml| rm.get("chargenmorphcfg", xml).ok())
            .and_then(|data| MorphConfig::parse(&String::from_utf8_lossy(&data)).ok())
            .expect("chargenmorphcfg");
        let lists = Lists::new(&config, RACE_HUMAN, GENDER_MALE).existing(&rm);
        assert!(lists.beards.len() > 1 && lists.brow_colors.len() > 1);
        let (parts, tints) = head_of(&rm, &lists, &Look::default());
        assert_eq!(parts[PART_BEARD], "", "the preset's own head has no beard");
        assert_eq!(tints[TINT_BROW[0]], "t1_stb_dbr");
        let look = Look {
            beard: 2,
            brow: 8,
            ..Look::default()
        };
        let (parts, tints) = head_of(&rm, &lists, &look);
        assert_eq!(parts[PART_BEARD], lists.beards[2]);
        assert_eq!(tints[TINT_BROW[0]], lists.brow_colors[8]);
        assert_eq!(tints[TINT_BROW[1]], lists.brow_colors[8]);
        assert_ne!(
            tints[TINT_HAIR], lists.hair_colors[0],
            "the default hair keeps the preset's own tint, not the white one"
        );
        let look = Look {
            hair_color: 2,
            ..Look::default()
        };
        let (_, tints) = head_of(&rm, &lists, &look);
        assert_eq!(tints[TINT_HAIR], lists.hair_colors[2]);
    }

    /// Pass 732: a look's tattoo and make-up are the files after a preset's twelve tints: the mask and its colour at its
    /// intensity, then each make-up colour at its intensity (a list is none, then three intensities of each colour).
    #[test]
    fn a_tattoo_and_makeup_become_extra_tint_entries() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let lists = Lists {
            tattoos: names(&["uh_tat_av1_0t", "uh_tat_av2_0t"]),
            tattoo_colors: names(&["T1_TAT_BLK", "T1_TAT_GRY"]),
            makeup: [
                names(&[
                    "",
                    "t1_mue_bk1",
                    "t1_mue_bk2",
                    "t1_mue_bk3",
                    "t1_mue_bl1",
                    "t1_mue_bl2",
                    "t1_mue_bl3",
                ]),
                names(&[""]),
                names(&["", "t1_mul_bk1", "t1_mul_bk2", "t1_mul_bk3"]),
            ],
            ..Lists::default()
        };
        assert!(look_extras(&lists, &Look::default()).is_empty());
        let look = Look {
            tattoo: [2, 1, 2],
            makeup: [2, 1, 0, 0, 1, 0],
            ..Look::default()
        };
        assert_eq!(
            look_extras(&lists, &look),
            names(&["uh_tat_av2_0t", "T1_TAT_GRY#2", "t1_mue_bl2", "t1_mul_bk1"])
        );
    }

    #[test]
    fn lists_come_from_the_config_by_race_and_gender() {
        let config = MorphConfig::parse(
            "<morph_config><heads><elf_female><resource name=\"EF_CPS_P01.mop\"/></elf_female></heads>\
             <skin_colors><resource name=\"t1_skn_001\"/></skin_colors></morph_config>",
        )
        .unwrap();
        let lists = Lists::new(&config, RACE_ELF, GENDER_FEMALE);
        assert_eq!(lists.heads, vec!["EF_CPS_P01".to_string()]);
        assert_eq!(lists.skin_colors, vec!["t1_skn_001".to_string()]);
        assert!(Lists::new(&config, RACE_ELF, GENDER_MALE).heads.is_empty());
    }

    /// The starting spends of the three classes add up to the creation's five attribute points.
    #[test]
    fn the_starting_attribute_spends_use_the_five_points() {
        for class in [CLASS_WARRIOR, CLASS_WIZARD, CLASS_ROGUE] {
            let total: i32 = starting_attribute_spend(class)
                .iter()
                .map(|&(_, points)| points)
                .sum();
            assert_eq!(total, 5, "class {class}");
        }
    }

    /// Pass 732 (item 3 of the checklist's play-soon list): the creator's voice, skill and talent lists against the data.
    /// Every race and gender has voices (`playersoundsets` rows, each with a name string and a sound set the install has);
    /// the skills page lists the eight skills' four ranks each (32 entries) with names; each class's talents page lists the class tree and the
    /// weapon styles, every entry named, each one shown in the creator (`ShowInCharGen` bit 1).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_creators_voice_skill_and_talent_lists_agree_with_the_data() {
        use crate::script::funcs_m2da::TwoDaRegistry;
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut registry = TwoDaRegistry::for_names(&names);
        let talk = crate::guibackend::load_talk_table(&rm).expect("talk table");
        let voices = registry.merged(&rm, "playersoundsets").expect("voices");
        for race in 1..=3 {
            for gender in 1..=2 {
                let rows: Vec<_> = (0..voices.row_count())
                    .filter_map(|i| voices.row(i))
                    .filter(|r| {
                        r.int("ID") > 0 && r.int("Race") == race && r.int("Gender") == gender
                    })
                    .collect();
                assert!(
                    rows.len() >= 5,
                    "race {race} gender {gender}: {} voices",
                    rows.len()
                );
                for r in &rows {
                    assert!(
                        talk.text(r.int("StrIDName") as u32).is_some(),
                        "{}",
                        r.string("Label")
                    );
                    assert!(!r.string("SoundSet").is_empty());
                }
                println!("voices race {race} gender {gender}: {}", rows.len());
            }
        }
        let abilities = registry.merged(&rm, "abi_base").expect("abi_base");
        let guitypes = registry.merged(&rm, "guitypes").expect("guitypes");
        let named = |id: i32| {
            let row = abilities.find_row("ID", &id.to_string()).expect("row");
            row.int("NameStrRef") > 0 && talk.text(row.int("NameStrRef") as u32).is_some()
        };
        let skills = chain_members(&abilities, ABILITY_SKILL, GUI_SKILL);
        let real: Vec<_> = skills
            .iter()
            .filter(|id| {
                !abilities
                    .find_row("ID", &id.to_string())
                    .unwrap()
                    .string("Label")
                    .starts_with("INVALID")
            })
            .collect();
        // eight skills of four ranks each (the page shows each skill as a chain of its ranks)
        assert_eq!(real.len(), 32, "{} skills", real.len());
        assert!(real.iter().all(|id| named(**id)));
        println!("skills page: {} entries", real.len());
        for (class, start) in [
            (CLASS_WARRIOR, 4022),
            (CLASS_ROGUE, 4020),
            (CLASS_WIZARD, 4021),
        ] {
            let talents = talent_chain_members(&abilities, &guitypes, &[start], true);
            let real: Vec<_> = talents
                .iter()
                .filter(|id| {
                    !abilities
                        .find_row("ID", &id.to_string())
                        .unwrap()
                        .string("Label")
                        .starts_with("INVALID")
                })
                .collect();
            assert!(real.len() >= 20, "class {class}: {} talents", real.len());
            assert!(
                real.iter().all(|id| named(**id)),
                "class {class}: a talent has no name"
            );
            println!("talents page class {class}: {} entries", real.len());
        }
    }

    /// The Commoner's origin hero (a dwarf rogue) starts with five attribute points unspent (property 34 = 5, as the
    /// creation gives them); the start spends all five on DEX and CON, through the creation script.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_commoner_origin_hero_spends_its_attribute_pool() {
        use crate::rules::tables::CUNNING;
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let mut choices = None;
        for i in 0..defaults.row_count() {
            let Some(row) = defaults.row(i) else { continue };
            let id = row.int("ID");
            if id > 0 && row.string("Template") == "default_dw_comm_w.utc" {
                choices = Some(Choices {
                    race: (id / 1000) as u32,
                    class: ((id % 1000) / 100) as u32,
                    background: (id % 100) as u32,
                    ..Choices::default()
                });
                break;
            }
        }
        let choices = choices.expect("the Commoner's origin row");
        let origin = origin(&defaults, &choices).expect("the Commoner origin");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        let hero = world.make_origin_hero(&origin, choices.race, choices.class);
        assert_eq!(world.creature_property(hero, POOL_ATTRIBUTES, 0), 5.0);
        // The row's class decides the spend (the Commoner's row is a warrior's, so STR and CON; see the table).
        let attributes = [STRENGTH, DEXTERITY, WILLPOWER, MAGIC, CUNNING, CONSTITUTION];
        let before: Vec<f32> = attributes
            .iter()
            .map(|&attribute| world.creature_property(hero, attribute, 1))
            .collect();
        let spent = world.spend_starting_attributes(hero, choices.class);
        assert_eq!(spent, 5);
        assert_eq!(world.creature_property(hero, POOL_ATTRIBUTES, 0), 0.0);
        for (attribute, points) in starting_attribute_spend(choices.class) {
            let index = attributes
                .iter()
                .position(|a| a == attribute)
                .expect("an attribute");
            let now = world.creature_property(hero, *attribute, 1);
            assert_eq!(now, before[index] + *points as f32, "attribute {attribute}");
        }
    }

    /// The Commoner's origin hero spends its two talent points and its skill point (the install's talent and skill chains
    /// of its class, through the creation script). Needs DAO_PATH.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_commoner_origin_hero_spends_its_talent_and_skill_points() {
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let mut choices = None;
        for i in 0..defaults.row_count() {
            let Some(row) = defaults.row(i) else { continue };
            let id = row.int("ID");
            if id > 0 && row.string("Template") == "default_dw_comm_w.utc" {
                choices = Some(Choices {
                    race: (id / 1000) as u32,
                    class: ((id % 1000) / 100) as u32,
                    background: (id % 100) as u32,
                    ..Choices::default()
                });
                break;
            }
        }
        let choices = choices.expect("the Commoner's origin row");
        let origin = origin(&defaults, &choices).expect("the Commoner origin");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        let hero = world.make_origin_hero(&origin, choices.race, choices.class);
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 0), 2.0);
        assert_eq!(world.creature_property(hero, POOL_SKILLS, 0), 1.0);
        let (talents, skills) = world.spend_starting_talents(hero, choices.class);
        assert_eq!(talents, 2);
        assert_eq!(skills, 1);
        assert_eq!(world.creature_property(hero, POOL_TALENTS, 0), 0.0);
        assert_eq!(world.creature_property(hero, POOL_SKILLS, 0), 0.0);
    }

    /// The wizard script creates a Silverite staff. Its Magic 32 requirement exceeds a new
    /// mage's attribute, so EquipItem leaves it carried. The class abilities still apply.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_mage_origin_hero_gets_the_staff_and_the_wizard_abilities() {
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        let choices = Choices {
            race: 3,
            class: CLASS_WIZARD,
            background: 4,
            ..Choices::default()
        };
        let origin = origin(&defaults, &choices).expect("the human mage origin");
        assert_eq!(origin.template, "default_mage");
        let hero = world.make_origin_hero(&origin, choices.race, choices.class);
        let inventory = world.inventory_of(hero).expect("mage inventory");
        let staff = inventory
            .carried
            .iter()
            .copied()
            .find(|&item| {
                world
                    .object(item)
                    .is_some_and(|object| object.resref == "gen_im_wep_mag_sta_mgs")
            })
            .expect("wizard created the staff");
        assert_eq!(
            crate::screens_backend::inventory::requirements(&world, staff, hero),
            [("Magic".to_string(), 32, false)]
        );
        assert!(!inventory
            .equipped
            .contains_key(&crate::rules::items::slot::MAIN_HAND));
        let abilities = world.creature_ability_list(hero);
        for ability in [4023, 100061, 200254] {
            assert!(
                abilities.contains(&ability),
                "ability {ability}: {abilities:?}"
            );
        }
        // The creation's AddAbility wrappers ask for the first free quickslot (SetQuickslot slot -1), so the
        // Wizard's ability 10204 (added after the clear) is on the bar. The clear of the wizard's script sets
        // slots 0 to 19 to zero before that, so the first free slot is 0 unless the order is different.
        let bar = world.quickbar(hero);
        let placed: Vec<i32> = bar.iter().flatten().map(|q| q.ability).collect();
        assert!(
            placed.contains(&10204),
            "the ability added with slot -1 is on the bar: {placed:?}"
        );
    }

    /// Every origin of `background_defaults` (12 race, class and background rows; 24 with the
    /// gender, which the script does not read) gets the pools the creation shows: the skill point
    /// (pool 35) that makes the Skills page appear, 5 attribute points and 2 talent points, and its
    /// skill and talent lists are not empty. Before the fix the skill point was missing for every
    /// origin: `IsHumanoid` (the `sys_chargen` branch that gives it, 0x2226) read only a recorded
    /// SetAppearanceType row, and the creation's hero has none, so the Skills scene was skipped.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_origin_gets_the_skill_point_the_skills_page_needs() {
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let abilities = registry.merged(&rm, "abi_base").expect("abi_base");
        let classes = registry.merged(&rm, "cla_data").expect("cla_data");
        let guitypes = registry.merged(&rm, "guitypes").expect("guitypes");
        let mut world = World::new(Arc::clone(&rm));
        world.set_resource_names(&names);
        let mut origins = 0;
        for i in 0..defaults.row_count() {
            let Some(row) = defaults.row(i) else { continue };
            let id = row.int("ID");
            if id <= 0 {
                continue;
            }
            let choices = Choices {
                race: (id / 1000) as u32,
                class: ((id % 1000) / 100) as u32,
                background: (id % 100) as u32,
                ..Choices::default()
            };
            let origin = origin(&defaults, &choices).expect("the origin row");
            // The creation's rebuild_hero (origins_engine::newgame), in its order
            let hero = world.create_fake_pc();
            world.set_creature_blueprint(hero, &origin.template);
            world.set_player_class(hero, choices.class as i32, 1);
            world.set_creature_race(hero, choices.race as i32);
            assert!(world.chargen_event(
                hero,
                EventType::CHARGEN_SELECT_RACE,
                &[0, choices.race as i32]
            ));
            assert!(world.chargen_event(
                hero,
                EventType::CHARGEN_SELECT_CLASS,
                &[0, choices.class as i32]
            ));
            world.clear_class_derived_bases(hero);
            let label = origin.label.clone();
            let skill = world.creature_property(hero, POOL_SKILLS, 1);
            let attributes = world.creature_property(hero, POOL_ATTRIBUTES, 1);
            let talents = world.creature_property(hero, POOL_TALENTS, 1);
            assert_eq!(skill, 1.0, "origin {id} ({label}): skill points");
            assert_eq!(attributes, 5.0, "origin {id} ({label}): attribute points");
            assert_eq!(talents, 2.0, "origin {id} ({label}): talent points");
            let class_ability = classes
                .find_row("ID", &choices.class.to_string())
                .map_or(0, |r| r.int("StartingAbility1"));
            let gui = class_gui_type(&guitypes, class_ability)
                .unwrap_or_else(|| panic!("origin {id}: no talent GUI type"));
            // A warrior or rogue has a Talents page, a mage a Spells page (its own GUI type's spells)
            let page = if choices.class == CLASS_WIZARD {
                spell_chain_members(&abilities, gui)
            } else {
                chain_members(&abilities, ABILITY_TALENT, gui)
            };
            assert!(
                !page.is_empty(),
                "origin {id}: the class's talents or spells"
            );
            assert!(
                !chain_members(&abilities, ABILITY_SKILL, GUI_SKILL).is_empty(),
                "origin {id}: skills"
            );
            origins += 1;
        }
        assert_eq!(origins, 12, "the install has 12 origins");
    }

    /// `LoadItemsFromTemplate` with the class's starting template (`default_warrior.utc`, whose
    /// `Equip_ItemList` lists the common chest in slot 4) wears the template's equipment on the object,
    /// as a creature blueprint's is worn. Real data: the warrior's chest is `gen_im_cth_com_a01`.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_template_equip_list_is_worn_by_the_object_it_is_loaded_into() {
        use crate::script::host::{testing::invoke, DaHost};
        use nwscript::Variable;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        let mut host = DaHost::dao(&mut world);
        invoke(
            &mut host,
            "LoadItemsFromTemplate",
            vec![
                Variable::Object(hero),
                Variable::String("default_warrior.utc".into()),
                Variable::Int(1),
            ],
        );
        let worn: Vec<(u32, String)> = world
            .equipment_of(hero)
            .iter()
            .map(|e| (e.slot, e.template_resref.clone()))
            .collect();
        assert!(
            worn.iter()
                .any(|(slot, r)| *slot == 4 && r == "gen_im_cth_com_a01"),
            "worn: {worn:?}"
        );
    }

    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn origins_creation_routes_to_the_selected_origin() {
        use crate::{campaigns::Campaigns, script::funcs_m2da::TwoDaRegistry};

        let game = std::path::PathBuf::from(std::env::var_os("DAO_PATH").expect("DAO_PATH"));
        let campaigns = Campaigns::discover(&game);
        let campaign = campaigns.campaign(MODULE_ORIGINS).unwrap();
        let (resources, names) = campaigns.mount(&game, campaign).unwrap();
        let resources = std::sync::Arc::new(resources);
        let defaults = TwoDaRegistry::for_names(&names)
            .merged(&resources, "background_defaults")
            .unwrap();
        let default_origin = origin(
            &defaults,
            &Choices {
                race: RACE_HUMAN,
                class: CLASS_WARRIOR,
                background: 5,
                ..Choices::default()
            },
        )
        .unwrap();
        let finish = |origin: &Origin, choices: &Choices, exit| {
            let mut world = World::new(resources.clone());
            world.set_resource_names(&names);
            world.load_module(campaign).unwrap();
            let hero = world.make_origin_hero(origin, choices.race, choices.class);
            world.enter_module(hero);
            // The creation screen can change class after an earlier selection has populated
            // the quickbar. This shortcut is absent from the new class's build.
            if choices.class != CLASS_WIZARD {
                world.set_quickslot(hero, 23, 200254);
            }
            let destination = world.finish_origins_creation(hero, exit);
            let owned = world.creature_ability_list(hero);
            let spells = owned.iter().filter(|&&ability| {
                world.ability_row(ability, "AbilityType") as i32 == ABILITY_SPELL
            }).count();
            assert_eq!(spells > 0, choices.class == CLASS_WIZARD, "{}", origin.label);
            for slot in world.quickbar(hero).into_iter().flatten() {
                assert!(owned.contains(&slot.ability), "{} has stale shortcut {}", origin.label, slot.ability);
            }
            destination
        };
        let mut checked = 0;
        for row in (0..defaults.row_count()).filter_map(|i| defaults.row(i)) {
            let id = row.int("ID");
            if id <= 0 {
                continue;
            }
            let choices = Choices {
                race: (id / 1000) as u32,
                class: ((id % 1000) / 100) as u32,
                background: (id % 100) as u32,
                ..Choices::default()
            };
            let selected = origin(&defaults, &choices).expect("the origin row");
            let destination = Some((selected.start_area.clone(), selected.start_waypoint.clone()));
            assert_eq!(
                finish(&selected, &choices, CHARGEN_EXIT_ADVANCED),
                destination,
                "advanced creation for {}",
                selected.label
            );
            assert_eq!(finish(&selected, &choices, CHARGEN_EXIT_BASIC), destination);
            if choices.race == RACE_ELF && choices.class == CLASS_WARRIOR && choices.background == 1
            {
                assert_eq!(
                    finish(&selected, &choices, CHARGEN_EXIT_DEFAULT),
                    Some((
                        default_origin.start_area.clone(),
                        default_origin.start_waypoint.clone()
                    ))
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 12);
    }

    /// A new hero of each of the 12 origins wears what the original equips (pass 418). The creation script
    /// (`sys_chargen` 0x3087, run for the background selection, event 55) destroys the hero's equipped items and loads
    /// the origin's `Template` (`background_defaults`): so the hero wears the origin blueprint's `Equip_ItemList`, and
    /// the class starting clothes (`default_player`/`default_warrior` chest `gen_im_cth_com_a01`, loaded at the race
    /// and class selection) are gone, not worn over the origin's armour. The Mage's class script then creates a
    /// robe and staff. Only the robe meets the starting mage's equipment requirements. Before the fix the common clothes took the chest
    /// slot and the origin's armour stayed carried (Dwarf Noble: Armor 1.75 instead of 6).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn every_origin_hero_wears_its_origin_templates_gear() {
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let mut checked = 0;
        for i in 0..defaults.row_count() {
            let Some(row) = defaults.row(i) else { continue };
            let id = row.int("ID");
            if id <= 0 {
                continue;
            }
            let choices = Choices {
                race: (id / 1000) as u32,
                class: ((id % 1000) / 100) as u32,
                background: (id % 100) as u32,
                ..Choices::default()
            };
            let origin = origin(&defaults, &choices).expect("the origin row");
            let mut world = World::new(Arc::clone(&rm));
            world.set_resource_names(&names);
            let hero = world.make_origin_hero(&origin, choices.race, choices.class);
            // The harness's `start` spends the pools too (`origins_engine::newgame::origin_world`)
            world.spend_starting_attributes(hero, choices.class);
            world.spend_starting_talents(hero, choices.class);
            let worn: std::collections::BTreeMap<u32, String> = world
                .equipment_of(hero)
                .iter()
                .map(|e| (e.slot, e.template_resref.clone()))
                .collect();
            // The expected set: the first entry of each slot of the origin template's Equip_ItemList
            let mut expected: std::collections::BTreeMap<u32, String> = Default::default();
            for entry in crate::script::funcs_items::template_inventory(&world, &origin.template)
                .unwrap_or_default()
            {
                if let Some(slot) = entry.slot {
                    if entry.set_number == Some(1)
                        && crate::rules::items::slot::WEAPON_SET.contains(&slot)
                    {
                        assert!(world.other_set_of(hero).iter().any(|(s, item)| {
                            *s == slot
                                && world
                                    .object(*item)
                                    .is_some_and(|o| o.resref == entry.resref)
                        }));
                    } else {
                        expected.entry(slot).or_insert(entry.resref);
                    }
                }
            }
            assert!(
                !expected.is_empty(),
                "origin {id} ({}): the template {} lists gear",
                origin.label,
                origin.template
            );
            // Nothing of the race and class clothes is left, worn or carried (Gorim's dressing, `bdn120pt_gorim`, equips
            // every carried item and would put the clothes over the armour)
            let carried: Vec<String> = world
                .inventory_of(hero)
                .map(|inventory| {
                    inventory
                        .carried
                        .iter()
                        .filter_map(|item| world.rules.items.get(item).map(|r| r.resref.clone()))
                        .collect()
                })
                .unwrap_or_default();
            assert!(
                !worn
                    .values()
                    .chain(carried.iter())
                    .any(|r| r == "gen_im_cth_com_a01"),
                "origin {id} ({}): the common clothes are gone: worn {worn:?}, carried {carried:?}",
                origin.label
            );
            if choices.class == CLASS_WIZARD {
                // The class script (`wizard.ncs`) removes the class's existing items and makes the robe and the staff
                expected.clear();
                expected.insert(4, "gen_im_cth_mag_cha".to_string());
                assert!(carried.iter().any(|item| item == "gen_im_wep_mag_sta_mgs"));
                assert!(!worn.contains_key(&crate::rules::items::slot::MAIN_HAND));
            }
            for (slot, resref) in &expected {
                assert_eq!(
                    worn.get(slot),
                    Some(resref),
                    "origin {id} ({}): slot {slot} (worn {worn:?}, expected {expected:?})",
                    origin.label
                );
            }
            checked += 1;
        }
        assert_eq!(checked, 12);
    }

    /// The class of a new-game hero is the one the creation sets (`set_player_class`, the class selection), for each
    /// of the 12 origins and also when the creature record is made again from the blueprint afterwards (pass 418, the
    /// coordinator's question on `apply_package_class`): the blueprint's package must not overwrite it.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn a_new_hero_keeps_the_class_the_creation_sets() {
        use crate::rules::tables::CURRENT_CLASS;
        use crate::script::funcs_m2da::TwoDaRegistry;
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let rm = Arc::new(rm);
        let mut registry = TwoDaRegistry::for_names(&names);
        let defaults = registry
            .merged(&rm, "background_defaults")
            .expect("background_defaults");
        let mut checked = 0;
        for i in 0..defaults.row_count() {
            let Some(row) = defaults.row(i) else { continue };
            let id = row.int("ID");
            if id <= 0 {
                continue;
            }
            let choices = Choices {
                race: (id / 1000) as u32,
                class: ((id % 1000) / 100) as u32,
                background: (id % 100) as u32,
                ..Choices::default()
            };
            let origin = origin(&defaults, &choices).expect("the origin row");
            let mut world = World::new(Arc::clone(&rm));
            world.set_resource_names(&names);
            let hero = world.make_origin_hero(&origin, choices.race, choices.class);
            let package = world.rules.creatures.get(&hero).map_or(0, |c| c.package);
            let class_after_creation = world.rules.base(hero, CURRENT_CLASS) as u32;
            assert_eq!(
                class_after_creation, choices.class,
                "origin {id} ({}): the class after the creation (blueprint package {package})",
                origin.label
            );
            // The record made again from the blueprint (as `set_creature_blueprint` leaves it) keeps the blueprint's
            // class, not the package's Warrior
            world.set_creature_blueprint(hero, &origin.template);
            assert!(world.ensure_creature(hero));
            let blueprint_class =
                crate::rules::stats::load_blueprint(&world.resources, &origin.template)
                    .map_or(0.0, |c| c.bases.get(&CURRENT_CLASS).copied().unwrap_or(0.0));
            assert_eq!(
                world.rules.base(hero, CURRENT_CLASS),
                blueprint_class,
                "origin {id} ({}): the record made again keeps the blueprint's class",
                origin.label
            );
            checked += 1;
        }
        assert_eq!(checked, 12);
    }

    /// The creation script gives a hero its attribute pool when race and class are chosen, and a
    /// spent point moves the pool into the attribute (checked in the window: 5 points for a human
    /// warrior, Strength 10 to 11 after one point).
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_creation_script_spends_the_attribute_pool() {
        use std::path::PathBuf;
        use std::sync::Arc;

        let game = PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, names) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let mut world = World::new(Arc::new(rm));
        world.set_resource_names(&names);
        let hero = world.create_fake_pc();
        world.set_creature_blueprint(hero, "default_hm_noble");
        world.set_player_class(hero, 1, 1);
        world.set_creature_race(hero, 3);
        assert!(world.chargen_event(hero, EventType::CHARGEN_SELECT_RACE, &[0, 3]));
        assert!(world.chargen_event(hero, EventType::CHARGEN_SELECT_CLASS, &[0, 1]));
        assert!(world.creature_ability_list(hero).contains(&4001));
        assert_eq!(world.hero(), None);
        let pool = world.creature_property(hero, POOL_ATTRIBUTES, 1);
        assert_eq!(pool, 5.0);
        // A warrior's health comes from its class row (cla_data BaseHealth 100), not the minimum 1
        // As the creation does after the events (see NewGame::rebuild_hero)
        world.clear_class_derived_bases(hero);
        let health = world.creature_property(hero, crate::rules::tables::HEALTH, 1);
        let bases = world.rules.creatures.get(&hero).map(|c| c.bases.clone());
        assert!(health > 1.0, "health {health}, bases {bases:?}");
        let strength = world.creature_property(hero, 1, 1);
        assert!(world.chargen_event(hero, EventType::CHARGEN_ASSIGN_ATTRIBUTES, &[1, 1]));
        assert_eq!(world.creature_property(hero, 1, 1), strength + 1.0);
        assert_eq!(
            world.creature_property(hero, POOL_ATTRIBUTES, 1),
            pool - 1.0
        );
    }
}
