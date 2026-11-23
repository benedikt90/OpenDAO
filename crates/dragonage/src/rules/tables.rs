//! The rules tables of Dragon Age: Origins, read from their GDAs.
//!
//! Each table is optional. A missing or unreadable table loads as empty, and every lookup then
//! falls back to zero or to the rule's default, so a world with no game data still runs.

use crate::det::{HashMap, HashSet};
use aurora::gda::{Row, Table};
use aurora::resman::ResMan;

use super::items::{read_base_items, read_item_properties, BaseItemDef, ItemPropertyDef};

/// How a property behaves, from the `Type` column of the properties GDA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropertyKind {
    /// Ability scores and combat values: a base plus modifiers, clamped to the range.
    Attribute,
    /// A pool with a current value below its maximum (health, mana and stamina).
    Depletable,
    /// A plain number, such as level or experience.
    Simple,
    /// Unknown or invalid.
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PropertyDef {
    pub id: i32,
    pub label: String,
    pub kind: PropertyKind,
    pub min: f32,
    pub max: f32,
    /// The `EngineLink` column selects the attribute bonus for an Attribute, Depletable or Simple total
    /// (DAOrigins.exe callback table at 0xc0f604). Zero selects no bonus.
    pub engine_link: i32,
}

/// Which durations an effect type allows (the `Allow*` columns of the effects GDA).
#[derive(Clone, Debug, PartialEq)]
pub struct EffectDef {
    pub id: i32,
    pub label: String,
    pub allow_permanent: bool,
    pub allow_instant: bool,
    pub allow_temporary: bool,
    /// The `IgnoreDeath` column: RemoveAllEffects with its death flag keeps these (0x651830).
    pub ignore_death: bool,
    /// The `Flags` column: the creature's lock mask is the OR of its active effects' flags (the exe's `0xa64740`, read
    /// by the move, attack, ability and HUD gates; see [`super::effects::LOCK_MOVE`]).
    pub flags: i32,
    /// The `Priority` column: the pose of the highest-priority effect on a creature is the one shown (`0x79f7a0`).
    pub priority: i32,
    /// The `Animation` column: a row of `anim_base` (0 for none), the pose the effect holds.
    pub animation: i32,
}

/// One class row of `cla_data`: its health, mana or stamina, combat values and per-level growth.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ClassDef {
    pub id: i32,
    pub label: String,
    pub base_health: f32,
    pub uses_mana: bool,
    pub base_mana_stamina: f32,
    pub depletable_progression: f32,
    pub base_attack: f32,
    pub base_defense: f32,
    pub defense_per_level: f32,
    pub health_per_level: f32,
    pub damage_per_level: f32,
    /// A talent point every this many levels (`LevelsPerAbility`; 0 gives none).
    pub levels_per_ability: i32,
    /// A skill point every this many levels (`LevelsPerSkill`; 0 gives none).
    pub levels_per_skill: i32,
    /// Attribute adjustments, in ability order: Strength, Dexterity, Willpower, Magic, Cunning
    /// (the `IntAdjust` column), Constitution.
    pub adjust: [f32; 6],
}

/// One race row of `race_base`: the attribute adjustments it gives.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RaceDef {
    pub id: i32,
    /// Strength, Dexterity, Willpower, Magic, Cunning, Constitution. Races without a column
    /// for an attribute give 0 for it.
    pub adjust: [f32; 6],
}

/// One weapon or armor base item from `itemstats`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ItemStatDef {
    pub id: i32,
    pub label: String,
    pub attack: f32,
    pub damage: f32,
    pub damage_range: f32,
    pub armor: f32,
    pub armor_penetration: f32,
    pub defense: f32,
    pub base_aim_delay: f32,
    pub crit_chance_modifier: f32,
    /// The multiplier on the attribute bonus of a weapon's damage (`AttributeMod`, stat 12 of
    /// GetItemStat; verified use, see NOTES.md).
    pub attribute_mod: f32,
    /// Seconds added to a melee attack's base time (`DSpeed`; verified in the attack time).
    pub dspeed: f32,
    /// The attributes whose bonus adds to the damage (`Attribute0` and `Attribute1`, property
    /// ids; 0 for none).
    pub attributes: [i32; 2],
    pub ability_cost_modifier: f32,
    pub missile_deflection: f32,
    pub optimum_range: f32,
    pub spell_power: f32,
    pub ranged_penalty: f32,
}

impl ItemStatDef {
    /// The value GetItemStat gives for stat `stat` (the ids of `itemstatdefines`): the column of
    /// that name. Unknown stats give 0. The engine multiplies it by the item's material row
    /// (`materialrules`), which the port does not read, so the multiplier is 1.
    pub fn stat(&self, stat: i32) -> f32 {
        match stat {
            1 => self.armor,
            2 => self.damage,
            3 => self.defense,
            4 => self.attack,
            5 => self.crit_chance_modifier,
            6 => self.armor_penetration,
            7 => self.ability_cost_modifier,
            8 => self.missile_deflection,
            9 => self.optimum_range,
            10 => self.spell_power,
            11 => self.ranged_penalty,
            12 => self.attribute_mod,
            _ => 0.0,
        }
    }
}

/// One row of the `difficulty` table: the bonuses the engine's combat scripts give to creatures of
/// rank 100 (the player's party) at that difficulty.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DifficultyDef {
    pub attack_bonus: f32,
    pub defense_bonus: f32,
    pub damage_bonus: f32,
    /// `DmgScalingThresh`: damage above this is scaled by the attacker's rank (0 means 5).
    pub damage_scaling_threshold: f32,
    /// `HealingModifier`: the multiplier on the health an instant heal restores (1.75 Casual, 1.0
    /// Normal, 0.85 Hardcore and Nightmare, from the install's `difficulty` table).
    pub healing_modifier: f32,
    /// `FriendlyFire`: the share of an area or ranged hit that lands on a creature not hostile to its attacker. 1.0 on
    /// all four rows of the install's table, so the port changes no damage for it. The exe's reader is not found
    /// (no script reads the column; see `World::friendly_fire_share`).
    pub friendly_fire: f32,
}

/// One row of the `injuries` table: the effect a combat injury applies. Only the modify-property
/// effect (1012) is read; the `CUT` row (effect 2004) is kept with its effect number and not applied.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct InjuryDef {
    pub label: String,
    /// `Auto_Apply`: the injury is one the engine picks by itself (its selection is in the scripts).
    pub auto_apply: bool,
    /// The effect type of the injury (`Effect`).
    pub effect: i32,
    /// `Effect_Int1`: the property the effect modifies.
    pub property: i32,
    /// `Effect_Float1`: the amount added to the property (negative for a loss).
    pub amount: f32,
}

/// One band of `approval_ranges`: a companion whose approval is at most `upper` is in this band.
/// `Range` is read as the upper bound (unverified against the engine, see the progression document).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ApprovalBand {
    pub label: String,
    pub upper: i32,
    /// The TLK string of the band's name (`StringRef`).
    pub text: u32,
}

/// One row of `ui_messages`: the text the engine floats over an object for an event of its own (a miss, a level-up, a trap).
/// The columns: `StringText` (the English text; `StringID` is its talk-table entry), `Color`, `BDisabled` (the engine
/// skips the row: "Out of Ammo!" and "Deathblow!"), `Duration` (0: the floaty layer's own).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct UiMessage {
    pub text: String,
    pub colour: i32,
    pub disabled: bool,
    pub duration: f32,
}

/// The effect types a creature type is immune to (`effect_immunities.gda`): the row's `ID` is the creature's appearance type
/// (47 Ogre, 5 and 6 and 7 the golems, 82 the Archdemon ...), its columns `E1014` ... name effect types (1014 knockdown,
/// 1027 stun, 1011 disease, 1020 daze, 1033 sleep, 1034 charm, 1035 confusion, 1036 fear, 1003 root, 1051 slip) and hold
/// a level: 0 none, 2 and 3 immune. The difference between 2 and 3 (the golems' and the Archdemon's mind effects are 3)
/// is not decoded; the port treats both as immune.
pub type EffectImmunities = HashMap<i32, i32>;

/// One level of the Survival skill (`survival.gda`, rows 1 to 4: Survival, Improved, Expert and Master Survival, abilities
/// 100051 to 100054). Their descriptions (talk table 379769 to 379772) say what the rows mean: the skill detects
/// "nearby creatures" below, then at, then up to two levels above the character's own level, then all of them; level 2
/// "reveals the type of creature and its hostility", level 4 "all nearby creatures, no matter what their level".
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SurvivalLevel {
    /// `Range` as a percentage of the SurvivalMaxRng row of ranges.gda (0x63222c).
    pub range: f32,
    /// `DetectLevel`: the creature's level may be this much above the detecting character's (10000: any).
    pub detect_level: i32,
    /// `Hostility`: the detected creature is marked hostile or not.
    pub hostility: bool,
    /// `Stealth`: a stealthed creature is detected too.
    pub stealth: bool,
}

/// One row of `passive_abilities`: the property pairs a held ability adds to its holder's modifiers (exe `0x71b600`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PassiveDef {
    /// `Prop1..3` with `Modifier1..3`, up to the first pair whose property is 0 (the exe stops there).
    pub pairs: Vec<(i32, f32)>,
    /// `Conditional`: 0 for always; else a mask of the weapon modes (1 one-handed weapon alone, 2 weapon and shield,
    /// 4 two-handed, 8 dual weapons, 0x10 ranged weapon or staff) in which the pairs count.
    pub conditional: u32,
}

/// A row of `nosynccombatanims`: the clip a swing plays for an attack result and wield (exe `0x7a87c0`).
#[derive(Clone, Debug, PartialEq)]
pub struct SwingRow {
    /// `AttackerResult`: 1 hit, 3 miss, 9 backstab, 4 death blow (0 on the `Invalid` row).
    pub result: i32,
    /// `WeaponWield`, a bit mask of the hands the row serves: 1 the main hand (`attk_v1..3`, `miss_v1..2`), 2 the dual
    /// wielder's off hand (`attk_v4..6`, `miss_v3..4`), 0 any.
    pub wield: i32,
    /// The state of the row's `AttackerAnimation` (`AnimName` of `anim_combat`, lower case), empty when it has none.
    pub state: String,
}

/// What an `apr_base` row says of its creature's sounds. The exe's sound event builder (`0x5b8c60`) takes the footstep
/// column, the unarmed weapon and the default armour from the appearance (`Sound_Footstep_Type`, `Sound_Unarmed`,
/// `Sound_Default_Armor`); the last two are ids of `sound_item_materials`, kept here as its labels, which are also the
/// row labels and column headers of `sound_weapon_hits`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreatureSounds {
    /// The column of `sound_movement_footsteps` (`Humanoid_Large`, `Spider`, `Stone_golem`...).
    pub footstep: String,
    /// The `sound_weapon_hits` row of a blow with no weapon in hand (`BareHands`, `Claws`, `Rock`...).
    pub unarmed: String,
    /// The `sound_weapon_hits` column of a blow that lands on the creature when it wears no armour (`Flesh`, `Fur`,
    /// `Bone`, `Stone_Golem`, `Armor-cloth`...).
    pub armor: String,
    /// `Disabled_Weapon_Sounds`: the creature's blows always use its `unarmed` row, whatever it wields. Set for the
    /// animals, golems, dragons, spiders, ogres, werewolves, wraiths and the like (pass 700, read from the data; the
    /// meaning is inferred from the column name and from which appearances carry it).
    pub weapon_sounds_disabled: bool,
    /// `Disabled_Armor_Sounds`: the same rows carry it (and the skeletons, corpses and abominations); a creature that carries it
    /// keeps its default hit column even when it wears a chest piece (`Play::impact_sound`).
    pub armor_sounds_disabled: bool,
}

/// Every rules table the rules layer reads.
#[derive(Debug, Default)]
pub struct Tables {
    /// The `injuries` rows by id.
    pub injuries: HashMap<i32, InjuryDef>,
    /// The `approval_ranges` bands, in row order.
    pub approval_bands: Vec<ApprovalBand>,
    /// The `ui_messages` rows by id (3 Can not use ability, 4 Miss!, 10 Level Up!, 15 Trap Detected!, 23 Trap Disarmed ...).
    pub ui_messages: HashMap<i32, UiMessage>,
    /// The `effect_immunities` rows by appearance type: the level per effect type (only the non-zero ones).
    pub effect_immunities: HashMap<i32, EffectImmunities>,
    /// The `survival` levels 1 to 4 (row 0 is "not used"), see [`SurvivalLevel`].
    pub survival: Vec<SurvivalLevel>,
    /// The `plottypes` `GUILabel` by plot type (`entry_type`): the codex groups' titles (the "Codex - Creatures"
    /// rows, 296632 to 296640, and "Codex - Quest Related", 399130). Rows with no label are left out.
    pub plot_type_labels: HashMap<i64, u32>,
    /// The `plottypes` rows whose `IsCodex` is 1: the plot types the codex lists ("Plot", type 1, is not one).
    pub codex_plot_types: crate::det::HashSet<i64>,
    pub properties: HashMap<i32, PropertyDef>,
    pub effects: HashMap<i32, EffectDef>,
    pub classes: HashMap<i32, ClassDef>,
    pub races: HashMap<i32, RaceDef>,
    pub item_stats: HashMap<i32, ItemStatDef>,
    /// Base items from `bitm_base`, with the slots they can be equipped in.
    pub base_items: HashMap<i32, BaseItemDef>,
    /// Item property rows from `itemprps`, by the blueprint `PropertyID`.
    pub item_properties: HashMap<i32, ItemPropertyDef>,
    /// The `itemprps` rows whose `IPType` is 2: the on-hit properties (fire damage, poisons, coatings), which send
    /// ITEM_ON_HIT when the weapon hits (0x757fc0 reads the column, hash 0x4fe5e973).
    pub on_hit_properties: crate::det::HashSet<i32>,
    /// `itemstatdefines` `Label` by stat id: the name of the `materialrules` column that scales the stat.
    pub item_stat_labels: HashMap<i32, String>,
    /// `itemstatdefines` `CreatureProp` by stat id, for the stats that name a creature property (Armor 11, Defense 10,
    /// Spellpower 13, MissileDeflection 22, AbilityCostModifier 41). A worn item's value of such a stat is added to that
    /// property's modifier ([`Rules::modifier`]). Stats with no property (Attack, Damage, ...) are absent.
    pub item_stat_properties: HashMap<i32, i32>,
    /// `materialtypes` `Material` by row id: an item's `Material` field names a `materialtypes` row, and that row names
    /// the `materialrules` row (the grade: Iron, Steel, Dragonbone, ...).
    pub material_types: HashMap<i32, i32>,
    /// The `materialrules` rows by id: each numeric column (header in lower case) and its multiplier.
    pub material_rules: HashMap<i32, HashMap<String, f32>>,
    /// The `crafting_recipes` rows that make an item. See [`super::crafting`].
    pub recipes: Vec<super::crafting::Recipe>,
    /// Total XP needed to reach each level, indexed by level (`exptable`, column `XP`).
    pub xp_for_level: Vec<i32>,
    /// The specialization points a level gives, indexed by level (`exptable`, column `SpecPoint`).
    pub spec_points_for_level: Vec<i32>,
    /// The `difficulty` rows by id.
    pub difficulties: HashMap<i32, DifficultyDef>,
    /// `packages_base` `StartingClass` by package id, for the packages that name one (a class row of `cla_data`).
    pub package_classes: HashMap<i32, i32>,
    /// `packages_base` `Switch1_Level` and `Switch1_Class` by package id, for the companion packages whose switch value is
    /// an ability id (4014 to 4025, the specialization's starting ability: Wynne's package 80 is level 5, 4025). The class
    /// packages 68 to 76 hold a class row there (4 to 15), which is not this.
    pub package_switches: HashMap<i32, (i32, i32)>,
    /// `autoscale` `FDamageScale` by creature rank.
    pub damage_scale: HashMap<i32, f32>,
    /// Appearance ids (`apr_base`) whose `CombatModelTree` names `combat_humanoid`: what the
    /// engine's IsHumanoid tests.
    pub humanoid_appearances: HashSet<i32>,
    /// Non-humanoid appearances authorized for ordinary synchronized deathblows by `ValidDeathBlows`.
    pub(crate) beast_deathblow_appearances: HashSet<i32>,
    /// Ordinary beast finishing blows by weapon style and whether the blade can pierce.
    pub(crate) beast_deathblows: HashMap<(i32, bool), crate::animation::DeathBlowAnimation>,
    /// `CombatModelTree` of each `apr_base` row (lower case, without `.anb`): the tree whose `attk_v*` states an
    /// unscripted attack takes its length from (see `World::clip_attack_seconds`).
    pub combat_trees: HashMap<i32, String>,
    /// `BloodPool` of each `apr_base` row that has a pool (1 to 3; see `death::blood_pool_visual`).
    pub blood_pools: HashMap<i32, i32>,
    /// `AmbientOverride` of each `apr_base` row that names one (lowercase tree, no `.anb`): the animation tree whose states
    /// replace the humanoid's for the creature's ambient animations (`ambient_override_gnlk`, `ambient_override_hrlk`:
    /// genlocks and hurlocks, which have their own twitches). Pass 700.
    pub ambient_override_trees: HashMap<i32, String>,
    /// The sounds of each `apr_base` row (see [`CreatureSounds`]).
    pub creature_sounds: HashMap<i32, CreatureSounds>,
    /// The rows of `nosynccombatanims` (the engine's pick of an unscripted swing's clip, see `World::swing_state`), in
    /// table order.
    pub swing_rows: Vec<SwingRow>,
    /// The `passive_abilities` rows by id.
    pub passives: HashMap<i32, PassiveDef>,
    /// `abi_base` `Passive_ID` by ability id, for the abilities that have one.
    pub ability_passives: HashMap<i32, i32>,
    /// `portraits` `PortraitTint` by creature tag (lower case): the frame (1 to 20) of the portrait background clip
    /// (`Portrait2_back`) behind a creature's picture. The `default` row is the fallback ([`Tables::portrait_tint`]).
    pub portrait_tints: HashMap<String, i32>,
}

/// Property ids of the attributes, which are also the ids of their ability scores.
pub const STRENGTH: i32 = 1;
pub const DEXTERITY: i32 = 2;
pub const WILLPOWER: i32 = 3;
pub const MAGIC: i32 = 4;
pub const CUNNING: i32 = 5;
pub const CONSTITUTION: i32 = 6;
/// The depletable health pool.
pub const HEALTH: i32 = 7;
/// The depletable mana and stamina pool (one pool in this port, see NOTES.md).
pub const MANA_STAMINA: i32 = 8;
pub const ATTACK: i32 = 9;
pub const DEFENSE: i32 = 10;
pub const ARMOR: i32 = 11;
pub const LEVEL: i32 = 15;
/// The experience points (`Experience`, property 19). The level follows it through `exptable`.
pub const EXPERIENCE: i32 = 19;
/// Spell power: a mage staff adds a quarter of it to its damage.
pub const SPELL_POWER: i32 = 13;
/// The percent chance that an attack on the creature misses outright.
pub const DISPLACEMENT: i32 = 16;
/// The creature's AI behaviour (`AI_BEHAVIOR`, property 18): the `aibehaviors` row (M2DA 187) the combat AI scripts read the
/// flags of (`GetCreatureProperty(creature, 18)`, then the column by name: ChaseEnemy, AttackBack, PreferRange...).
pub const AI_BEHAVIOR: i32 = 18;
/// The creature's class, stored as the class id in the property's base.
pub const CURRENT_CLASS: i32 = 27;
/// Character background in the properties table.
pub const BACKGROUND: i32 = 37;
/// The main-hand weapon damage property.
pub const DAMAGE_MAIN_HAND: i32 = 50;
/// The melee critical chance modifier, in percent.
pub const MELEE_CRIT_MODIFIER: i32 = 21;
/// Missile shield: added to the defense against ranged attacks.
pub const MISSILE_SHIELD: i32 = 22;
pub const RANGED_CRIT_MODIFIER: i32 = 23;
/// `AttackSpeedModifier`, the multiplier on the melee attack time.
pub const ATTACK_SPEED_MODIFIER: i32 = 31;
/// A flat addition to the damage of every attack.
pub const DAMAGE_BONUS: i32 = 39;
/// A flat addition to the armor penetration of the creature's weapon.
pub const AP_BONUS: i32 = 53;
/// `CriticalRange`, in percent, added to the critical multiplier of 1.5.
pub const CRITICAL_RANGE: i32 = 54;

/// Ability scores with no blueprint value start here (the attribute base before race and class).
pub const DEFAULT_ATTRIBUTE: f32 = 10.0;

/// The attribute ids in ability order.
pub const ATTRIBUTES: [i32; 6] = [STRENGTH, DEXTERITY, WILLPOWER, MAGIC, CUNNING, CONSTITUTION];

/// GDA names of the tables the rules layer reads.
const PROPERTIES: &str = "properties";
const EFFECTS: &str = "effects";
const EXPTABLE: &str = "exptable";
const CLA_DATA: &str = "cla_data";
const RACE_BASE: &str = "race_base";
const ITEMSTATS: &str = "itemstats";
const BITM_BASE: &str = "bitm_base";
const ITEMPROPS: &str = "itemprps";
const ITEMSTATDEFINES: &str = "itemstatdefines";
const MATERIALTYPES: &str = "materialtypes";
const MATERIALRULES: &str = "materialrules";
const CRAFTING_RECIPES: &str = "crafting_recipes";
const DIFFICULTY: &str = "difficulty";
const AUTOSCALE: &str = "autoscale";
const APR_BASE: &str = "apr_base";
const SOUND_ITEM_MATERIALS: &str = "sound_item_materials";
const INJURIES: &str = "injuries";
const APPROVAL_RANGES: &str = "approval_ranges";
const SURVIVAL: &str = "survival";
const UI_MESSAGES: &str = "ui_messages";
const EFFECT_IMMUNITIES: &str = "effect_immunities";
const PLOT_TYPES: &str = "plottypes";
const PASSIVE_ABILITIES: &str = "passive_abilities";
const ABI_BASE: &str = "abi_base";
const PACKAGES_BASE: &str = "packages_base";
const PORTRAITS: &str = "portraits";
const NOSYNC_COMBAT_ANIMS: &str = "nosynccombatanims";
const ANIM_COMBAT: &str = "anim_combat";

impl Tables {
    /// The portrait background frame of the creature with `tag` (`portraits.gda` `PortraitTint`): the creature's row,
    /// else the `default` row's, else 1. The movies' `PortraitTint` token is this number (a frame, 1 to 20), not a
    /// colour: the HUD's `Portrait` and the party picker's `PartyPickerPortrait` send it to `gotoAndStop`
    /// (`gfx-as portraits`, `gfx-as partypicker`).
    pub fn portrait_tint(&self, tag: &str) -> i32 {
        self.portrait_tints
            .get(&tag.to_ascii_lowercase())
            .or_else(|| self.portrait_tints.get("default"))
            .copied()
            .filter(|&t| t > 0)
            .unwrap_or(1)
    }

    /// Read every table from the resources. Missing tables are empty.
    ///
    /// The exe merges every GDA under a worksheet's name prefix (`TwoDARegistry::getMGDA`; the `m2da_base` rows `CLA_`,
    /// `ABI_`, `crafting_recipes`, ...), so Awakening's `cla_gxa`, `abi_gxa`, `crafting_recipes_gxa` (the rune recipes,
    /// types 20000 and 20001), `exptable_gxa`, ... add their rows to the base table of the same stem. Here that is the
    /// `<stem>_gxa` sheet of the mounted campaign (pass 797; the other add-ins' sheets are not merged, and a sheet whose
    /// headers differ from the base's is left out).
    pub fn load(resources: &ResMan) -> Tables {
        let mut worksheets = crate::script::funcs_m2da::TwoDaRegistry::for_mount(resources);
        let appearances = worksheets.merged(resources, "apr_");
        Tables::from_source(|name| {
            if name == APR_BASE {
                if let Some(table) = &appearances {
                    return Some((**table).clone());
                }
            }
            let ty = aurora::filetype::from_extension("gda")?;
            let base = Table::from_gda(&resources.get(name, ty).ok()?).ok()?;
            let stem = name
                .strip_suffix("_data")
                .or_else(|| name.strip_suffix("_base"))
                .unwrap_or(name);
            let Some(extra) = resources
                .get(&format!("{stem}_gxa"), ty)
                .ok()
                .and_then(|data| Table::from_gda(&data).ok())
            else {
                return Some(base);
            };
            Some(Table::merge(vec![base.clone(), extra]).unwrap_or(base))
        })
    }

    /// Build the tables from `source`, which gives a table by its GDA name.
    pub fn from_source(source: impl Fn(&str) -> Option<Table>) -> Tables {
        let mut tables = Tables::default();
        if let Some(t) = source(PROPERTIES) {
            tables.properties = read_properties(&t);
        }
        if let Some(t) = source(EFFECTS) {
            tables.effects = read_effects(&t);
        }
        if let Some(t) = source(CLA_DATA) {
            tables.classes = read_classes(&t);
        }
        if let Some(t) = source(RACE_BASE) {
            tables.races = read_races(&t);
        }
        if let Some(t) = source(ITEMSTATS) {
            tables.item_stats = read_item_stats(&t);
        }
        if let Some(t) = source(BITM_BASE) {
            tables.base_items = read_base_items(&t);
        }
        if let Some(t) = source(ITEMPROPS) {
            tables.item_properties = read_item_properties(&t);
            tables.on_hit_properties = (0..t.row_count())
                .filter_map(|i| t.row(i))
                .filter(|row| row.int("IPType") == 2)
                .map(|row| row.int("ID"))
                .collect();
        }
        if let Some(t) = source(ITEMSTATDEFINES) {
            tables.item_stat_labels = rows_by_id(&t)
                .map(|(id, row)| (id, row.string("Label").to_string()))
                .collect();
            tables.item_stat_properties = rows_by_id(&t)
                .map(|(id, row)| (id, row.int("CreatureProp")))
                .filter(|&(_, prop)| prop != 0)
                .collect();
        }
        if let Some(t) = source(MATERIALTYPES) {
            tables.material_types = rows_by_id(&t)
                .map(|(id, row)| (id, row.int("Material")))
                .collect();
        }
        if let Some(t) = source(MATERIALRULES) {
            tables.material_rules = read_material_rules(&t);
        }
        if let Some(t) = source(CRAFTING_RECIPES) {
            tables.recipes = super::crafting::read_recipes(&t);
        }
        if let Some(t) = source(EXPTABLE) {
            tables.xp_for_level = read_exptable_column(&t, "XP");
            tables.spec_points_for_level = read_exptable_column(&t, "SpecPoint");
        }
        if let Some(t) = source(DIFFICULTY) {
            tables.difficulties = read_difficulties(&t);
        }
        if let Some(t) = source(PORTRAITS) {
            tables.portrait_tints = (0..t.row_count())
                .filter_map(|i| t.row(i))
                .filter(|row| !row.string("Tag").is_empty())
                .map(|row| {
                    (
                        row.string("Tag").to_ascii_lowercase(),
                        row.int("PortraitTint"),
                    )
                })
                .collect();
        }
        if let Some(t) = source(AUTOSCALE) {
            tables.damage_scale = rows_by_id(&t)
                .map(|(id, row)| (id, row.float("FDamageScale")))
                .collect();
        }
        if let Some(t) = source(INJURIES) {
            tables.injuries = rows_by_id(&t)
                .map(|(id, row)| {
                    let def = InjuryDef {
                        label: row.string("Label").to_string(),
                        auto_apply: row.int("Auto_Apply") != 0,
                        effect: row.int("Effect"),
                        property: row.int("Effect_Int1"),
                        amount: row.float("Effect_Float1"),
                    };
                    (id, def)
                })
                .collect();
        }
        if let Some(t) = source(APPROVAL_RANGES) {
            tables.approval_bands = rows_by_id(&t)
                .map(|(_, row)| ApprovalBand {
                    label: row.string("Label").to_string(),
                    upper: row.int("Range"),
                    text: row.int("StringRef").max(0) as u32,
                })
                .collect();
        }
        if let Some(t) = source(EFFECT_IMMUNITIES) {
            let columns: Vec<(i32, String)> = t
                .headers()
                .iter()
                .filter_map(|h| Some((h.strip_prefix('E')?.parse().ok()?, h.clone())))
                .collect();
            tables.effect_immunities = rows_by_id(&t)
                .filter(|(id, _)| *id > 0)
                .map(|(id, row)| {
                    let levels = columns
                        .iter()
                        .map(|(effect, header)| (*effect, row.int(header.as_str())))
                        .filter(|&(_, level)| level > 0)
                        .collect();
                    (id, levels)
                })
                .collect();
        }
        if let Some(t) = source(UI_MESSAGES) {
            tables.ui_messages = rows_by_id(&t)
                .filter(|(id, row)| *id > 0 && !row.string("StringText").is_empty())
                .map(|(id, row)| {
                    (
                        id,
                        UiMessage {
                            text: row.string("StringText").to_string(),
                            colour: row.int("Color"),
                            disabled: row.int("BDisabled") != 0,
                            duration: row.float("Duration"),
                        },
                    )
                })
                .collect();
        }
        if let Some(t) = source(SURVIVAL) {
            tables.survival = rows_by_id(&t)
                .filter(|(id, _)| *id >= 1)
                .map(|(_, row)| SurvivalLevel {
                    range: row.float("Range"),
                    detect_level: row.int("DetectLevel"),
                    hostility: row.int("Hostility") != 0,
                    stealth: row.int("Stealth") != 0,
                })
                .collect();
        }
        if let Some(t) = source(PLOT_TYPES) {
            tables.plot_type_labels = rows_by_id(&t)
                .filter_map(|(id, row)| {
                    let label = row.int("GUILabel");
                    (label > 0).then_some((i64::from(id), label as u32))
                })
                .collect();
            tables.codex_plot_types = rows_by_id(&t)
                .filter(|(_, row)| row.int("IsCodex") == 1)
                .map(|(id, _)| i64::from(id))
                .collect();
        }
        if let Some(t) = source(PASSIVE_ABILITIES) {
            tables.passives = read_passives(&t);
        }
        if let Some(t) = source(ABI_BASE) {
            tables.ability_passives = rows_by_id(&t)
                .map(|(id, row)| (id, row.int("Passive_ID")))
                .filter(|&(_, passive)| passive != 0)
                .collect();
        }
        if let Some(t) = source(PACKAGES_BASE) {
            tables.package_classes = rows_by_id(&t)
                .map(|(id, row)| (id, row.int("StartingClass")))
                .filter(|&(_, class)| class > 0)
                .collect();
        }
        if let Some(t) = source(PACKAGES_BASE) {
            tables.package_switches = rows_by_id(&t)
                .map(|(id, row)| (id, (row.int("Switch1_Level"), row.int("Switch1_Class"))))
                .filter(|&(_, (_, ability))| ability >= 1000)
                .collect();
        }
        if let Some(t) = source(APR_BASE) {
            tables.humanoid_appearances = rows_by_id(&t)
                .filter(|(_, row)| row.string("CombatModelTree").contains("combat_humanoid"))
                .map(|(id, _)| id)
                .collect();
            tables.beast_deathblow_appearances = rows_by_id(&t)
                .filter(|(id, row)| {
                    !tables.humanoid_appearances.contains(id) && row.int("ValidDeathBlows") == 1
                })
                .map(|(id, _)| id)
                .collect();
            tables.combat_trees = rows_by_id(&t)
                .map(|(id, row)| {
                    (
                        id,
                        row.string("CombatModelTree")
                            .trim_end_matches(".anb")
                            .to_ascii_lowercase(),
                    )
                })
                .filter(|(_, tree)| !tree.is_empty() && tree != "****")
                .collect();
            tables.ambient_override_trees = rows_by_id(&t)
                .map(|(id, row)| {
                    // An appearance that plays no humanoid animations (the ogres, bears, nugs) takes its ambient
                    // states from its own model tree when the row names no override (pass 737, GUESSED)
                    let column = if row.string("AmbientOverride").is_empty()
                        || row.string("AmbientOverride") == "****"
                    {
                        if row.int("PlayHumanoidAnimations") == 0 {
                            "ModelTree"
                        } else {
                            "AmbientOverride"
                        }
                    } else {
                        "AmbientOverride"
                    };
                    (
                        id,
                        row.string(column)
                            .trim_end_matches(".anb")
                            .to_ascii_lowercase(),
                    )
                })
                .filter(|(_, tree)| !tree.is_empty() && tree != "****")
                .collect();
            tables.blood_pools = rows_by_id(&t)
                .map(|(id, row)| (id, row.int("BloodPool")))
                .filter(|&(_, pool)| pool != 0)
                .collect();
            let materials: HashMap<i32, String> = source(SOUND_ITEM_MATERIALS)
                .map(|m| {
                    rows_by_id(&m)
                        .map(|(id, row)| (id, row.string("Label").to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            let material = |row: &Row<'_>, column: &str| {
                materials.get(&row.int(column)).cloned().unwrap_or_default()
            };
            tables.creature_sounds = rows_by_id(&t)
                .map(|(id, row)| {
                    (
                        id,
                        CreatureSounds {
                            footstep: row.string("Sound_Footstep_Type").to_owned(),
                            unarmed: material(&row, "Sound_Unarmed"),
                            armor: material(&row, "Sound_Default_Armor"),
                            weapon_sounds_disabled: row.int("Disabled_Weapon_Sounds") != 0,
                            armor_sounds_disabled: row.int("Disabled_Armor_Sounds") != 0,
                        },
                    )
                })
                .collect();
        }
        if let (Some(rows), Some(anims)) = (source("syncdeathanimations"), source("anim_base")) {
            let transitions: HashMap<i32, i32> = rows_by_id(&anims)
                .map(|(id, row)| (id, row.int("TransitionTo")))
                .collect();
            tables.beast_deathblows = rows_by_id(&rows)
                .filter(|(_, row)| {
                    row.int("Appearance") == 1
                        && row.int("Position") == 0
                        && row.int("Partsbased") == 0
                })
                .filter_map(|(id, row)| {
                    let reaction = row.int("React");
                    let looping = u32::try_from(*transitions.get(&reaction)?).ok()?;
                    Some((
                        (row.int("WeaponWield"), row.int("PiercingType") != 0),
                        crate::animation::DeathBlowAnimation {
                            row: id,
                            cast: row.int("CastAnim"),
                            reaction,
                            looping,
                        },
                    ))
                })
                .collect();
        }
        if let (Some(rows), Some(anims)) = (source(NOSYNC_COMBAT_ANIMS), source(ANIM_COMBAT)) {
            let states: HashMap<i32, String> = rows_by_id(&anims)
                .map(|(id, row)| (id, row.string("AnimName").to_ascii_lowercase()))
                .collect();
            tables.swing_rows = rows_by_id(&rows)
                .map(|(_, row)| SwingRow {
                    result: row.int("AttackerResult"),
                    wield: row.int("WeaponWield"),
                    state: states
                        .get(&row.int("AttackerAnimation"))
                        .cloned()
                        .unwrap_or_default(),
                })
                .collect();
        }
        tables
    }

    /// The level for `xp`: the highest level whose threshold is at or below `xp`, and 1 at least.
    pub fn level_for_xp(&self, xp: f32) -> i32 {
        let mut level = 1;
        for (lvl, &threshold) in self.xp_for_level.iter().enumerate().skip(1) {
            if (threshold as f32) <= xp {
                level = lvl as i32;
            }
        }
        level
    }

    /// The highest level: the last row of `exptable` whose XP the Experience property can reach.
    pub fn level_cap(&self) -> i32 {
        self.max_level().max(1)
    }

    /// What `GetMaxLevel` answers (0x662f00, the party object's field `+0xc4`). The party constructor (0x63a3c0, its
    /// last block) walks the rows of the experience table (`exptable`, m2da id 164) in order, reads each row's `XP`
    /// (column hash 0xa0f02e99), and stops at the first row whose XP is above the `Max` (0x61d4debf) of the
    /// `properties` row 19 (Experience, 186001 in the install); every row before it sets the field to its index. So it
    /// is the highest level whose XP the Experience property's maximum allows: 25 in Origins, and a longer table or a
    /// higher maximum (Awakening) moves it. Without a `properties` row the whole table counts. 0 for no table (the
    /// field's initial value).
    pub fn max_level(&self) -> i32 {
        let cap = self
            .properties
            .get(&EXPERIENCE)
            .map_or(f32::INFINITY, |p| p.max.trunc());
        let mut level = 0;
        for (index, &xp) in self.xp_for_level.iter().enumerate() {
            if xp as f32 > cap {
                break;
            }
            level = index as i32;
        }
        level
    }

    /// The total XP that level `level` starts at (`exptable` XP of that row), None past the table.
    pub fn xp_for_level_at(&self, level: i32) -> Option<i32> {
        usize::try_from(level)
            .ok()
            .and_then(|i| self.xp_for_level.get(i).copied())
    }

    /// The specialization points that reaching `level` gives (`exptable` SpecPoint; 0 past the table).
    pub fn spec_points_at(&self, level: i32) -> i32 {
        usize::try_from(level)
            .ok()
            .and_then(|i| self.spec_points_for_level.get(i).copied())
            .unwrap_or(0)
    }

    /// The approval band of a companion at `approval`: the first band whose upper bound is not below
    /// it, and the last band for anything above them all.
    /// The `GUILabel` string reference of a plot type, 0 for none (the codex's group title).
    pub fn plot_type_label(&self, plot_type: i64) -> u32 {
        self.plot_type_labels.get(&plot_type).copied().unwrap_or(0)
    }

    /// Whether the codex lists entries of this plot type (`plottypes` `IsCodex`).
    pub fn plot_type_is_codex(&self, plot_type: i64) -> bool {
        self.codex_plot_types.contains(&plot_type)
    }

    pub fn approval_band(&self, approval: i32) -> Option<&ApprovalBand> {
        self.approval_bands
            .iter()
            .find(|band| approval <= band.upper)
            .or(self.approval_bands.last())
    }

    pub fn property(&self, id: i32) -> Option<&PropertyDef> {
        self.properties.get(&id)
    }

    pub fn effect(&self, id: i32) -> Option<&EffectDef> {
        self.effects.get(&id)
    }

    pub fn class(&self, id: i32) -> Option<&ClassDef> {
        self.classes.get(&id)
    }

    pub fn race(&self, id: i32) -> Option<&RaceDef> {
        self.races.get(&id)
    }

    pub fn item_stat(&self, id: i32) -> Option<&ItemStatDef> {
        self.item_stats.get(&id)
    }

    /// The multiplier `materialrules` gives stat `stat` of an item made of `material` (the item's `Material` field):
    /// the `materialtypes` row names the `materialrules` row, and the stat's `itemstatdefines` `Label` names the column.
    /// 1 when the material, the row or the column is missing (Attack, Defense, RngdPenalty and AttributeMod have no
    /// column), and 1 for a value of zero or less, as the exe's `0x753ce0` does.
    pub fn material_multiplier(&self, material: i32, stat: i32) -> f32 {
        let grade = self.material_types.get(&material);
        let column = self.item_stat_labels.get(&stat);
        grade
            .and_then(|grade| self.material_rules.get(grade))
            .zip(column)
            .and_then(|(rule, label)| rule.get(&label.to_ascii_lowercase()))
            .copied()
            .filter(|&m| m > 0.0)
            .unwrap_or(1.0)
    }

    /// What the item's material adds to a requirement value: the `materialrules` `ReqProp1Mod` of the material's grade
    /// (Grey Iron 2 up to Dragonbone 20). Exe `0x755270` (the requirement reader: the base item's `ReqProp<n>Val` float
    /// plus `materialrules` column hash 0xa8da350f, the grade from `0x753c90`). 0 for no material, row or column.
    pub fn material_requirement_mod(&self, material: i32) -> f32 {
        self.material_types
            .get(&material)
            .and_then(|grade| self.material_rules.get(grade))
            .and_then(|rule| rule.get("reqprop1mod"))
            .copied()
            .unwrap_or(0.0)
    }

    /// Value from decoded equipment properties when the item type is unknown.
    pub fn item_value<'a>(
        &self,
        cost: i32,
        material: i32,
        properties: impl Iterator<Item = &'a super::items::ItemProperty>,
    ) -> i32 {
        let raw = properties
            .filter(|p| !p.all_attributes || p.int0 == STRENGTH)
            .map(|p| (p.property_id, p.power));
        self.item_unit_value(-1, cost, material, raw).max(0)
    }

    /// DAOrigins.exe 0x755430. The input properties are the original ID/power pairs;
    /// a property granting six attributes is one entry. Attached runes are added by the caller.
    pub(crate) fn item_unit_value(
        &self,
        base_item: i32,
        cost: i32,
        material: i32,
        properties: impl Iterator<Item = (i32, i32)>,
    ) -> i32 {
        let multiplier = self
            .material_types
            .get(&material)
            .and_then(|grade| self.material_rules.get(grade))
            .and_then(|rule| rule.get("costmultiplier"))
            .copied()
            .unwrap_or(1.0);
        let base = (f64::from(cost) * f64::from(multiplier)) as i64;
        let total = properties.fold(base, |value, (id, power)| {
            value
                + self
                    .item_property(id)
                    .map_or(0, |def| i64::from(def.base_cost) * i64::from(power))
        });
        let value = total.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        if value > 0
            && self
                .base_item(base_item)
                .is_some_and(|item| item.item_type == 7)
        {
            ((f64::from(value) * 0.33) as i32).max(1)
        } else {
            value
        }
    }

    /// How many rune slots an item of base item `base_item` and `material` has, once its `ITEM_RUNE_ENABLED` variable is
    /// set: the base item's `bitm_base` `RuneCount` plus the `materialrules` `RuneCount` of the material's grade
    /// (`materialtypes` `Material`), at least 0 and at most 5. Exe `0x753d90` (table 6 = `bitm_base`, table 0x59 =
    /// `materialtypes` for the grade, table 0x9f = `materialrules`, column hash 0x17132ec = `RuneCount`; the clamp is the
    /// tail `max(n, 0)`, `n >= 5 -> 5`). 0 for a base item with no row. The bound of the count against the install: the
    /// saved Veshialle and the revenant sword (Dragonbone, grade 7: 3), the battle axe of the mage (Silverite, 2).
    pub fn rune_slot_capacity(&self, base_item: i32, material: i32) -> usize {
        let Some(def) = self.base_item(base_item) else {
            return 0;
        };
        let grade = self
            .material_types
            .get(&material)
            .and_then(|grade| self.material_rules.get(grade))
            .and_then(|rule| rule.get("runecount"))
            .map_or(0, |&count| count as i32);
        (def.rune_count + grade).clamp(0, 5) as usize
    }

    /// What GetItemStat gives (exe `0x665670` -> `0x753ce0`): the `itemstats` value of the base item for `stat`, times
    /// the multiplier of the item's material ([`Tables::material_multiplier`]). 0 for a base item with no row.
    pub fn item_stat_value(&self, base_item: i32, material: i32, stat: i32) -> f32 {
        self.item_stat(base_item).map_or(0.0, |def| {
            def.stat(stat) * self.material_multiplier(material, stat)
        })
    }

    /// The passive pairs `ability` gives its holder: its `abi_base` `Passive_ID` row of `passive_abilities`.
    pub fn ability_passive(&self, ability: i32) -> Option<&PassiveDef> {
        self.passives.get(self.ability_passives.get(&ability)?)
    }

    pub fn base_item(&self, id: i32) -> Option<&BaseItemDef> {
        self.base_items.get(&id)
    }

    pub fn item_property(&self, id: i32) -> Option<&ItemPropertyDef> {
        self.item_properties.get(&id)
    }

    pub fn difficulty(&self, id: i32) -> Option<&DifficultyDef> {
        self.difficulties.get(&id)
    }

    /// Whether the appearance is humanoid, as the engine's IsHumanoid decides it.
    pub fn is_humanoid_appearance(&self, appearance: i32) -> bool {
        self.humanoid_appearances.contains(&appearance)
    }
}

/// Rows keyed by their `ID` column. A row with an ID already seen keeps the first one.
fn rows_by_id(table: &Table) -> impl Iterator<Item = (i32, Row<'_>)> {
    (0..table.row_count())
        .filter_map(move |i| table.row(i))
        .map(|row| (row.int("ID"), row))
}

/// Read `passive_abilities`: the pairs of `Prop1..3` and `Modifier1..3` (0x71b600 stops at the first property 0).
fn read_passives(table: &Table) -> HashMap<i32, PassiveDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let pairs = (1..=3)
                .map(|i| {
                    let (prop, modifier) = (format!("Prop{i}"), format!("Modifier{i}"));
                    (row.int(prop.as_str()), row.float(modifier.as_str()))
                })
                .take_while(|&(prop, _)| prop != 0)
                .collect();
            let conditional = row.int("Conditional") as u32;
            (id, PassiveDef { pairs, conditional })
        })
        .collect()
}

fn read_properties(table: &Table) -> HashMap<i32, PropertyDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let kind = match row.string("Type") {
                "ATTRIBUTE" => PropertyKind::Attribute,
                "DEPLETABLE" => PropertyKind::Depletable,
                "SIMPLE" => PropertyKind::Simple,
                _ => PropertyKind::Other,
            };
            let def = PropertyDef {
                id,
                label: row.string("Stat").to_string(),
                kind,
                min: row.float("Min"),
                max: row.float("Max"),
                engine_link: row.int("EngineLink"),
            };
            (id, def)
        })
        .collect()
}

fn read_effects(table: &Table) -> HashMap<i32, EffectDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let def = EffectDef {
                id,
                label: row.string("Label").to_string(),
                allow_permanent: row.int("AllowPermanent") != 0,
                allow_instant: row.int("AllowInstant") != 0,
                allow_temporary: row.int("AllowTemp") != 0,
                ignore_death: row.int("IgnoreDeath") != 0,
                flags: row.int("Flags"),
                priority: row.int("Priority"),
                animation: row.int("Animation"),
            };
            (id, def)
        })
        .collect()
}

fn read_classes(table: &Table) -> HashMap<i32, ClassDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let def = ClassDef {
                id,
                label: row.string("Label").to_string(),
                base_health: row.float("BaseHealth"),
                uses_mana: row.int("BUsesMana") != 0,
                base_mana_stamina: row.float("BaseManaStamina"),
                depletable_progression: row.float("DepletableProgression"),
                base_attack: row.float("BaseAttack"),
                base_defense: row.float("BaseDefense"),
                defense_per_level: row.float("DefensePerLevel"),
                health_per_level: row.float("HealthPerLevel"),
                damage_per_level: row.float("DamagePerLevel"),
                levels_per_ability: row.int("LevelsPerAbility"),
                levels_per_skill: row.int("LevelsPerSkill"),
                adjust: [
                    row.float("StrAdjust"),
                    row.float("DexAdjust"),
                    row.float("WillAdjust"),
                    row.float("MagAdjust"),
                    row.float("IntAdjust"),
                    row.float("ConAdjust"),
                ],
            };
            (id, def)
        })
        .collect()
}

fn read_races(table: &Table) -> HashMap<i32, RaceDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let def = RaceDef {
                id,
                adjust: [
                    row.float("StrAdjust"),
                    row.float("DexAdjust"),
                    row.float("WillAdjust"),
                    0.0,
                    row.float("IntAdjust"),
                    0.0,
                ],
            };
            (id, def)
        })
        .collect()
}

fn read_item_stats(table: &Table) -> HashMap<i32, ItemStatDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let def = ItemStatDef {
                id,
                label: row.string("Label").to_string(),
                attack: row.float("Attack"),
                damage: row.float("Damage"),
                damage_range: row.float("DamageRange"),
                armor: row.float("Armor"),
                armor_penetration: row.float("ArmorPenetration"),
                defense: row.float("Defense"),
                base_aim_delay: row.float("BaseAimDelay"),
                crit_chance_modifier: row.float("CritChanceModifier"),
                attribute_mod: row.float("AttributeMod"),
                dspeed: row.float("DSpeed"),
                attributes: [row.int("Attribute0"), row.int("Attribute1")],
                ability_cost_modifier: row.float("AbilityCostModifier"),
                missile_deflection: row.float("MissileDeflection"),
                optimum_range: row.float("OptimumRange"),
                spell_power: row.float("SpellPower"),
                ranged_penalty: row.float("RngdPenalty"),
            };
            (id, def)
        })
        .collect()
}

/// The `materialrules` rows: every column but `ID` and `Label` as a float, by lower-case header.
fn read_material_rules(table: &Table) -> HashMap<i32, HashMap<String, f32>> {
    rows_by_id(table)
        .map(|(id, row)| {
            let columns = table
                .headers()
                .iter()
                .filter(|h| !h.eq_ignore_ascii_case("id") && !h.eq_ignore_ascii_case("label"))
                .map(|h| (h.to_ascii_lowercase(), row.float(h.as_str())))
                .collect();
            (id, columns)
        })
        .collect()
}

fn read_difficulties(table: &Table) -> HashMap<i32, DifficultyDef> {
    rows_by_id(table)
        .map(|(id, row)| {
            let def = DifficultyDef {
                attack_bonus: row.float("AttackBonus"),
                defense_bonus: row.float("DefenseBonus"),
                damage_bonus: row.float("DamageBonus"),
                damage_scaling_threshold: row.float("DmgScalingThresh"),
                healing_modifier: row.float("HealingModifier"),
                friendly_fire: row.float("FriendlyFire"),
            };
            (id, def)
        })
        .collect()
}

/// One integer column of `exptable`, indexed by the row's ID (the level).
fn read_exptable_column(table: &Table, column: &str) -> Vec<i32> {
    let mut values = Vec::new();
    for (id, row) in rows_by_id(table) {
        let Ok(index) = usize::try_from(id) else {
            continue;
        };
        if values.len() <= index {
            values.resize(index + 1, 0);
        }
        values[index] = row.int(column);
    }
    values
}

#[cfg(test)]
pub(crate) mod testing {
    use aurora::gda::Table;

    /// A table from text whose first line names the columns (starting with `ID`) and whose
    /// other lines are the rows, each starting with its ID. The 2DA row index is added here.
    pub(crate) fn table(text: &str) -> Table {
        let mut lines = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("2DA"));
        let header = lines.next().unwrap_or_default();
        let mut ascii = format!("2DA V2.0\n\n{header}\n");
        for (index, row) in lines.enumerate() {
            ascii.push_str(&format!("{index} {row}\n"));
        }
        Table::parse(ascii.as_bytes()).expect("2DA text")
    }
}

#[cfg(test)]
mod tests {
    /// The rune slots of an item are its base item's `RuneCount` plus its material grade's (`materialrules`), 0 to 5
    /// (exe `0x753d90`): the Veshialle's Dragonbone (grade 7: 3) on a melee base item (0) gives 3, the mage's
    /// Silverite battle axe (grade 6: 2) 2, a -100 base item (armour, bows) 0.
    #[test]
    fn rune_slots_are_the_base_item_plus_the_grade_clamped() {
        let mut tables = Tables::default();
        for (id, rune_count) in [(49, 0), (7, -100), (9, 6)] {
            tables.base_items.insert(
                id,
                BaseItemDef {
                    id,
                    rune_count,
                    ..Default::default()
                },
            );
        }
        tables.material_types.extend([(46, 7), (45, 6)]);
        for (grade, count) in [(7, 3.0), (6, 2.0)] {
            tables.material_rules.insert(
                grade,
                [("runecount".to_string(), count)].into_iter().collect(),
            );
        }
        assert_eq!(tables.rune_slot_capacity(49, 46), 3);
        assert_eq!(tables.rune_slot_capacity(49, 45), 2);
        assert_eq!(tables.rune_slot_capacity(7, 46), 0, "-100 stays 0");
        assert_eq!(tables.rune_slot_capacity(9, 46), 5, "more than 5 is 5");
        assert_eq!(tables.rune_slot_capacity(1, 46), 0, "no base item row");
    }

    use super::testing::table;
    use super::*;

    /// `portraits.gda`'s `PortraitTint` by tag is the frame of the portrait background (1 to 20); a tag without a row
    /// takes the `default` row's, and without any table it is 1 (pass 404).
    #[test]
    fn the_portrait_tint_is_the_row_of_the_creatures_tag() {
        let tables = Tables::from_source(|name| {
            (name == "portraits").then(|| {
                table(
                    "ID Label Tag PortraitTint\n\
                     0 **** **** 0\n\
                     1 Default default 1\n\
                     2 Alistair gen00fl_alistair 17\n\
                     3 Morrigan gen00fl_morrigan 16\n",
                )
            })
        });
        assert_eq!(tables.portrait_tint("gen00fl_alistair"), 17);
        assert_eq!(tables.portrait_tint("GEN00FL_MORRIGAN"), 16);
        assert_eq!(tables.portrait_tint("nobody"), 1, "the default row");
        assert_eq!(Tables::default().portrait_tint("gen00fl_alistair"), 1);
    }

    /// `passive_abilities` rows and the `Passive_ID` of `abi_base`: the pairs stop at the first property 0 (exe
    /// 0x71b600 breaks there), and an ability without a passive has none.
    #[test]
    fn passives_are_read_from_the_passive_table_and_the_ability_sheet() {
        let tables = Tables::from_source(|name| {
            match name {
            "passive_abilities" => Some(table(
                "ID Prop1 Modifier1 Prop2 Modifier2 Prop3 Modifier3 Conditional\n\
                 1005 11 2.0 10 5.0 1 3.0 0\n\
                 5200 9 5.0 0 0.0 10 9.0 8\n",
            )),
            "abi_base" => Some(table(
                "ID Label Passive_ID\n150005 TRAIT_HIGH_MORALE 1005\n5201 DUAL_WEAPON_EXPERT 5200\n1 SHIELD_PUMMEL 0\n",
            )),
            _ => None,
        }
        });
        let morale = tables.ability_passive(150005).expect("a passive");
        assert_eq!(morale.pairs, vec![(11, 2.0), (10, 5.0), (1, 3.0)]);
        assert_eq!(morale.conditional, 0);
        let dual = tables.ability_passive(5201).expect("a passive");
        assert_eq!(dual.pairs, vec![(9, 5.0)]);
        assert_eq!(dual.conditional, 8);
        assert!(tables.ability_passive(1).is_none());
        assert!(tables.ability_passive(777).is_none());
    }

    fn sample() -> Tables {
        Tables::from_source(|name| match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n\
                 0 INVALID INVALID 0 0\n\
                 7 Health DEPLETABLE 1 9999\n\
                 9 Attack ATTRIBUTE 0 1000\n",
            )),
            "exptable" => Some(table("2DA V2.0\n\n  ID XP\n 0 0\n 1 1\n 2 2001\n 3 4501\n")),
            _ => None,
        })
    }

    #[test]
    fn properties_read_their_kind_and_range() {
        let t = sample();
        let health = t.property(7).unwrap();
        assert_eq!(health.kind, PropertyKind::Depletable);
        assert_eq!((health.min, health.max), (1.0, 9999.0));
        assert_eq!(t.property(9).unwrap().label, "Attack");
        assert_eq!(t.property(0).unwrap().kind, PropertyKind::Other);
        assert!(t.property(1).is_none());
    }

    #[test]
    fn approval_bands_follow_their_upper_bounds() {
        let t = Tables::from_source(|name| match name {
            "approval_ranges" => Some(table(
                "2DA V2.0\n\n  ID Label StringRef Range\n\
                 0 Invalid 0 -101\n1 Crisis 371485 -100\n2 Hostile 371486 -26\n\
                 3 Neutral 371487 25\n4 Warm 371488 75\n5 Friendly 371489 100\n",
            )),
            _ => None,
        });
        let label = |a| t.approval_band(a).map(|b| b.label.as_str());
        assert_eq!(label(-150), Some("Invalid"));
        assert_eq!(label(-100), Some("Crisis"));
        assert_eq!(label(0), Some("Neutral"));
        assert_eq!(label(26), Some("Warm"));
        assert_eq!(label(500), Some("Friendly"));
        assert_eq!(t.approval_band(0).unwrap().text, 371487);
    }

    #[test]
    fn plot_type_labels_are_the_codex_group_titles() {
        let t = Tables::from_source(|name| match name {
            "plottypes" => Some(table(
                "2DA V2.0\n\n  ID Label GUILabel IsCodex\n\
                 0 Invalid 0 0\n7 Characters 296636 1\n16 Quest 399130 1\n",
            )),
            _ => None,
        });
        assert_eq!(t.plot_type_label(7), 296636);
        assert_eq!(t.plot_type_label(16), 399130);
        assert_eq!(t.plot_type_label(0), 0, "a row with no label gives none");
        assert_eq!(t.plot_type_label(3), 0, "a type with no row gives none");
        assert!(t.plot_type_is_codex(7) && t.plot_type_is_codex(16));
        assert!(!t.plot_type_is_codex(0), "IsCodex 0 is not a codex type");
        assert!(!t.plot_type_is_codex(1), "a type with no row is not one");
    }

    /// The tables a material needs: a longbow (itemstats 20), an armour base item (9), the stat names, and a bow
    /// material (`materialtypes` 39 -> grade 14) with its `materialrules` row.
    fn material_tables() -> Tables {
        Tables::from_source(|name| {
            match name {
            "itemstats" => Some(table(
                "2DA V2.0\n\n  ID Label Attack Damage Armor ArmorPenetration CritChanceModifier AttributeMod\n\
                 20 Longbow 0 6 0 4 1 1\n9 ArmorLight 0 0 3 0 0 0\n",
            )),
            "itemstatdefines" => Some(table(
                "2DA V2.0\n\n  ID Label\n1 Armor\n2 Damage\n4 Attack\n5 CritChanceModifier\n6 ArmorPenetration\n\
                 10 Spellpower\n12 AttributeMod\n",
            )),
            "materialtypes" => Some(table(
                "2DA V2.0\n\n  ID Label Material\n32 DrakeLeather 21\n39 BowDragonthorn 14\n40 WeaponIron 1\n\
                 41 Unlisted 99\n",
            )),
            "materialrules" => Some(table(
                "2DA V2.0\n\n  ID Label Damage Armor CritChanceModifier ArmorPenetration SpellPower AbilityScoreModifier\n\
                 1 Iron 1.0 1.0 1.0 1.0 1.0 1.0\n\
                 14 Dragonthorn 1.6 2.66 1.6 2.2 4.0 1.15\n\
                 21 Drakeskin 1.6 3.0 1.6 2.0 1.0 1.15\n",
            )),
            _ => None,
        }
        })
    }

    /// GetItemStat scales a stat by the item's material (exe 0x753ce0): the item's material is a `materialtypes` row, its
    /// `Material` column the `materialrules` row, the stat's `itemstatdefines` label the column. The pass 170 bug: the
    /// hero's Dragonthorn longbow gave the bare base item's 6 damage, not 6 x 1.6.
    #[test]
    fn a_material_scales_the_item_stats_it_has_a_column_for() {
        let t = material_tables();
        assert_eq!(t.item_stat_value(20, 39, 2), 6.0 * 1.6);
        assert_eq!(t.item_stat_value(20, 39, 6), 4.0 * 2.2);
        assert_eq!(t.item_stat_value(20, 39, 5), 1.6);
        // The armour stat takes the Armor column: light armour of Drakeskin leather.
        assert_eq!(t.item_stat_value(9, 32, 1), 3.0 * 3.0);
        // Attack, Defense and AttributeMod have no column, so the factor stays 1 (AttributeMod is not
        // AbilityScoreModifier).
        assert_eq!(t.item_stat_value(20, 39, 12), 1.0);
        // The label's case does not matter (Spellpower in itemstatdefines, SpellPower in materialrules).
        assert_eq!(t.material_multiplier(39, 10), 4.0);
    }

    #[test]
    fn an_unknown_material_leaves_the_stat_as_it_is() {
        let t = material_tables();
        // No material, a material with no materialtypes row, and a grade with no materialrules row.
        assert_eq!(t.item_stat_value(20, 0, 2), 6.0);
        assert_eq!(t.item_stat_value(20, 77, 2), 6.0);
        assert_eq!(t.item_stat_value(20, 41, 2), 6.0);
        // Iron is 1.
        assert_eq!(t.item_stat_value(20, 40, 2), 6.0);
        // A base item with no itemstats row has no stats.
        assert_eq!(t.item_stat_value(99, 39, 2), 0.0);
    }

    /// The shipped `exptable` gives the level that the original saved for the same XP. The pairs are the hero's
    /// `level` and `xp` in nine real saves of one player's run (Slots 2, 3, 5, 6, 7, 8, 9, 12, 18 of the sample
    /// saves; the metadata level and the PLAYERCHAR XP agree), so the threshold table (1, 2001, 4501, ...) is checked
    /// against the engine's own level choice. The pairs sit inside a level, so a shifted row fails them.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_levels_match_the_real_saves() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let t = Tables::load(&rm);
        for (level, xp) in [
            (5, 12172.0),
            (6, 15172.0),
            (10, 40049.0),
            (14, 68395.0),
            (12, 51359.0),
            (13, 64723.0),
            (14, 69322.0),
            (17, 100385.0),
            (22, 157187.0),
        ] {
            assert_eq!(t.level_for_xp(xp), level, "xp {xp}");
        }
        assert_eq!(t.level_cap(), 25);
    }

    /// The install's tables give the hero's gear of the Landsmeet saves their material scale: the Dragonthorn longbow
    /// `gen_im_wep_rng_lbw_fal` (base item 20, `Material` 39), the Dragonbone longsword `gen_im_wep_mel_lsw_hon`
    /// (base item 2, material 46) and the Drakescale light chest `gen_im_arm_cht_lgt_drw` (base item 9, material 32).
    /// The totals match the hero's saved Armor modifier: 9 + 2.25 + 1.5 = 12.75 of the save's 13.75.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn the_install_scales_the_heros_gear_by_material() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let (rm, _) = aurora::dao::index_dao_with_names(&game).expect("index the install");
        let t = Tables::load(&rm);
        // Longbow: Damage 6, ArmorPenetration 4 at Dragonthorn (1.6 and 2.2).
        assert!((t.item_stat_value(20, 39, 2) - 9.6).abs() < 1e-4);
        assert!((t.item_stat_value(20, 39, 6) - 8.8).abs() < 1e-4);
        // Longsword: Damage 7 at Dragonbone (1.6), ArmorPenetration 2 at 2.0.
        assert!((t.item_stat_value(2, 46, 2) - 11.2).abs() < 1e-4);
        assert!((t.item_stat_value(2, 46, 6) - 4.0).abs() < 1e-4);
        // Drakescale: light chest 3.0, boots 0.75, gloves 0.5 at Armor 3.0.
        let armor: f32 = [9, 1, 32]
            .iter()
            .map(|&base| t.item_stat_value(base, 32, 1))
            .sum();
        assert!((armor - 12.75).abs() < 1e-3, "armor {armor}");
        // The attribute scale is not a material column.
        assert_eq!(
            t.item_stat_value(2, 46, 12),
            t.item_stat(2).unwrap().attribute_mod
        );
    }

    #[test]
    fn missing_tables_load_empty() {
        let t = sample();
        assert!(t.classes.is_empty());
        assert!(t.effects.is_empty());
    }

    #[test]
    fn level_follows_the_xp_thresholds() {
        let t = sample();
        assert_eq!(t.level_for_xp(0.0), 1);
        assert_eq!(t.level_for_xp(2000.0), 1);
        assert_eq!(t.level_for_xp(2001.0), 2);
        assert_eq!(t.level_for_xp(4501.0), 3);
        assert_eq!(t.level_for_xp(1e9), 3);
    }

    /// `apr_base`'s `BloodPool` is kept for the rows that have a pool (1 to 3); the rows with 0 are left out.
    #[test]
    fn the_blood_pool_of_an_appearance_is_its_row_s_column() {
        let tables = Tables::from_source(|name| {
            (name == "apr_base").then(|| {
                table(
                    "2DA V2.0\n\n  ID Label CombatModelTree BloodPool\n\
                     0 INVALID **** 0\n\
                     1 Elf combat_humanoid.anb 1\n\
                     4 Dragon combat_dragon.anb 3\n\
                     5 Wraith combat_wraith.anb 0\n",
                )
            })
        });
        assert_eq!(tables.blood_pools.get(&1), Some(&1));
        assert_eq!(tables.blood_pools.get(&4), Some(&3));
        assert_eq!(tables.blood_pools.get(&5), None);
        assert_eq!(tables.blood_pools.len(), 2);
    }

    /// `apr_base`'s `AmbientOverride` names the tree a creature's ambient animations come from (genlocks and hurlocks).
    #[test]
    fn an_appearance_may_name_an_ambient_override_tree() {
        let tables = Tables::from_source(|name| match name {
            "apr_base" => Some(table(
                "2DA V2.0\n\n  ID Label AmbientOverride\n\
                 1 Human ****\n\
                 50 Genlock ambient_override_gnlk\n",
            )),
            _ => None,
        });
        assert_eq!(tables.ambient_override_trees.get(&1), None);
        assert_eq!(
            tables.ambient_override_trees.get(&50).map(String::as_str),
            Some("ambient_override_gnlk")
        );
    }

    /// `apr_base`'s `Sound_Footstep_Type` is a column name of `sound_movement_footsteps`; `Sound_Unarmed` and
    /// `Sound_Default_Armor` are ids of `sound_item_materials`, kept as its labels.
    #[test]
    fn the_sounds_of_an_appearance_are_its_rows_columns() {
        let tables = Tables::from_source(|name| {
            match name {
            "apr_base" => Some(table(
                "2DA V2.0\n\n  ID Label Sound_Footstep_Type Sound_Unarmed Sound_Default_Armor Disabled_Armor_Sounds Disabled_Weapon_Sounds\n\
                 1 Human Humanoid_Large 19 16 0 0\n\
                 2 Golem Stone_golem 28 24 1 1\n",
            )),
            "sound_item_materials" => Some(table(
                "2DA V2.0\n\n  ID Label\n\
                 16 Flesh\n19 BareHands\n24 Stone_Golem\n28 Golem-Barehands\n",
            )),
            _ => None,
        }
        });
        let human = &tables.creature_sounds[&1];
        assert_eq!(
            (&*human.footstep, &*human.unarmed, &*human.armor),
            ("Humanoid_Large", "BareHands", "Flesh")
        );
        let golem = &tables.creature_sounds[&2];
        assert_eq!(
            (&*golem.footstep, &*golem.unarmed, &*golem.armor),
            ("Stone_golem", "Golem-Barehands", "Stone_Golem")
        );
        assert!(!human.weapon_sounds_disabled && !human.armor_sounds_disabled);
        assert!(golem.weapon_sounds_disabled && golem.armor_sounds_disabled);
    }

    /// Pass 767: an item's value is `Cost` times its material's `CostMultiplier` plus each property's `BaseCost` times
    /// its power (runes included); a material or row the tables lack counts for 1 and 0.
    #[test]
    fn an_item_is_worth_its_cost_times_the_material_plus_its_properties() {
        use super::super::items::ItemPropertyDef;
        let mut tables = Tables::default();
        tables.material_types.insert(7, 7);
        tables.material_rules.insert(
            7,
            std::iter::once(("costmultiplier".to_string(), 18.0)).collect(),
        );
        tables.item_properties.insert(
            1000,
            ItemPropertyDef {
                id: 1000,
                base_cost: 5000,
                ..Default::default()
            },
        );
        let props = [(1000, 2), (9999, 3)];
        assert_eq!(
            tables.item_unit_value(0, 7000, 7, props.into_iter()),
            7000 * 18 + 10_000
        );
        assert_eq!(tables.item_unit_value(0, 7000, 0, std::iter::empty()), 7000);
        tables.base_items.insert(
            27,
            BaseItemDef {
                item_type: 7,
                ..Default::default()
            },
        );
        assert_eq!(tables.item_unit_value(27, 1, 0, std::iter::empty()), 1);
        assert_eq!(tables.item_unit_value(27, 1, 0, props.into_iter()), 3300);
    }
}
