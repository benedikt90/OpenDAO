//! Combat: the attack roll, critical hits, armor, the attack action, damage and death.
//!
//! The rolls are pure functions of an [`Rng`], so a fixed seed gives the same fight every time.
//! The World methods apply the results: they lower health, signal the DAMAGED and DEATH events,
//! and mark a creature dead for IsDead.
//!
//! The formulas are the engine's. They are not in `DAOrigins.exe` but in the compiled script
//! `rules_core.ncs` that ships with the install (the engine only calls SetAttackResult and the
//! like), and were read from its code, see NOTES.md ("Combat formulas"): the hit roll is
//! `GetAttackResult` (script offset 0x0174FC), the damage `0x01895F`, the weapon roll `0x0191D6`,
//! the attribute bonus `0x019592`, the armor roll `0x019AB7` and the attack time `0x01A910`.
//! What the port leaves out is listed there too (flanking, range penalty, abilities).

use nwscript::ObjectId;

use super::items::BaseItemDef;
use super::tables::{
    ItemStatDef, SwingRow, AP_BONUS, ARMOR, ATTACK, ATTACK_SPEED_MODIFIER, CRITICAL_RANGE,
    DAMAGE_BONUS, DEFENSE, DISPLACEMENT, HEALTH, MELEE_CRIT_MODIFIER, SPELL_POWER, STRENGTH,
};
use super::Rules;
use crate::events::{Event, EventType};
use crate::world::World;
use nwscript::Variable;

/// The health an immortal creature keeps when damage would take it to zero or below (SetImmortal). The floor is
/// the port's reading of the engine (the script's "1 HP" for an immortal, see gaps/world-flow.md), not an exe value.
const IMMORTAL_FLOOR: f32 = 1.0;
/// Effect types the exe's apply gate (`0x7a0e30`: types 1 to 11 only go through its per-type table) keeps on the creature with
/// on the creature. The shipped damage script tests Lifeward and Mana Shield with GetHasEffects.
/// Antimagic Ward is checked during APPLY_EFFECT and Autocrit in combat_h.GetAttackResult.
pub const LIFE_WARD: i32 = 1040;
pub const SPELL_WARD: i32 = 1053;
pub const MANA_SHIELD: i32 = 1069;
pub const AUTOCRIT: i32 = 1071;
/// rules_core uses the Evasion talent's displacement bonus (ability 3069, passive row 107)
/// for the miss roll. Its 1055 effect is the reaction played after an evade, not a dodge bonus.
/// Curse of Mortality is tested by the heal helper. Death Hex and Autocrit can force a critical.
pub const EVASION: i32 = 1055;
/// Ability 3069, the Evasion talent (passive row 107, +20 displacement).
pub const EVASION_TALENT: i32 = 3069;
pub const CURSE_OF_MORTALITY: i32 = 1046;
pub const DEATH_HEX: i32 = 1049;
pub const FLANK_IMMUNITY: i32 = 1050;
/// `EFFECT_TYPE_SCREEN_SHAKE`: type 6, built by ten ability scripts from a `screenshake` row (pass 772).
pub const SCREEN_SHAKE: i32 = 6;
/// rules_core.ncs 0x606F compares projected health with precisely 0.33 times maximum health.
const LIFE_WARD_THRESHOLD: f32 = 0.33;

/// The equip slot of the main hand and the off hand. These are the slot numbers of the C++
/// `InventorySlot` enum (`kInventorySlotMain` and `kInventorySlotOffhand`). The install's
/// `Equip_ItemList` ids are not checked against them (unverified).
pub const MAIN_HAND_SLOT: u32 = 0;
pub const OFF_HAND_SLOT: u32 = 1;
/// The slot of a creature's natural weapon (`bitm_base` rows 23, 56 and 57 allow only this slot: EquippableSlots 8192).
pub const NATURAL_WEAPON_SLOT: u32 = 13;

/// The radius of the melee ring around a point, in metres (unverified: the engine's ring is not
/// reproduced, see NOTES.md).
pub const MELEE_RING_RADIUS: f32 = 2.0;

/// How far from the party leader a creature's swing still lands, in metres (guess, between 14 and
/// 89: the original lands a hit only on its attack animation's strike event, and in its Redcliffe
/// night saves the fights 89 m and more from the party swing for ten minutes without a hit while
/// those within 14 m resolve). Pass 530 read the exe: the creature side has no distance test (the
/// game loop `0x64a2d0`, the update `0x6bd4d0`, its throttle `0x6a5200` and the event pull `0x69a600`
/// never drop a strike), so whatever stops a far model's event is in the model's animation task
/// (`0x8154d0`), probably visibility, and is not found; this radius has no exe basis.
pub const STRIKE_RANGE: f32 = 50.0;

/// The seed a new world's rules RNG starts from.
pub const DEFAULT_SEED: u64 = 0xDA0_0000_5EED;

/// Seconds an attack takes when no script set a duration and the creature's combat tree has no attack clip to take it
/// from (a guess: the engine then asks for the `attk_v1` clip, which such a tree lacks).
pub const DEFAULT_ATTACK_DURATION: f32 = 1.0;

/// The share of the attack clip's length that an unscripted swing lasts (verified: `0x6a41a0` returns the clip's length
/// minus the 20 percent `0x694fe0` gives for its blend argument -2.0, when the attack record's `+0x64` holds no duration).
pub const CLIP_ATTACK_SHARE: f32 = 0.8;

/// The hit score before attack and defense: the attack roll succeeds when a number in `[0, 100)`
/// is below `BASE_HIT_SCORE + attack - defense` (`GetAttackResult`, verified).
pub const BASE_HIT_SCORE: f32 = 50.0;

/// Added to the attacker's attack in every hit score (verified).
pub const ATTACK_FLAT_BONUS: f32 = 4.0;

/// The critical multiplier before the attacker's `CriticalRange` percent (verified).
pub const CRITICAL_MULTIPLIER: f32 = 1.5;

/// The `screenshake` row of a critical hit: "Critical Hit" (row 2, amplitude 0.01 and 0.002 m for one second).
const CRITICAL_HIT_SHAKE: i32 = 2;
/// The `screenshake` row "Default".
const DEFAULT_SHAKE: i32 = 1;

/// The weapon damage of an unarmed attack, and the attribute-bonus multiplier it uses (verified).
pub const UNARMED_DAMAGE: f32 = 3.0;
/// A hit of more than this share of the target's health plays the heavy hit reaction (the
/// `hvyDam` state instead of `bdmg`; the share is a guess).
pub const HEAVY_HIT_SHARE: f32 = 0.2;
pub const UNARMED_ATTRIBUTE_MOD: f32 = 1.25;

/// The share of the target's armor that is always counted; the rest is a random part (verified).
pub const ARMOR_FIXED_SHARE: f32 = 0.7;

/// No hit deals less than this (verified).
pub const MIN_DAMAGE: f32 = 1.0;

/// The creature rank of the player's party. Only these get the difficulty bonuses (verified).
pub const PLAYER_RANK: i32 = 100;

/// The damage scaling threshold when the difficulty row has none (verified).
pub const DEFAULT_SCALING_THRESHOLD: f32 = 5.0;

/// The base item of the mage staff: it always hits and has its own damage (verified).
pub const STAFF_BASE_ITEM: i32 = 16;

/// A small deterministic generator (SplitMix64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rng(u64);

impl Rng {
    pub fn seeded(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `[0, 1)`, from the top 24 bits.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / 16_777_216.0
    }

    /// A number in `[0, 100)`: the engine's `RandomFloat() * 100`.
    pub fn percent(&mut self) -> f32 {
        self.next_f32() * 100.0
    }
}

/// The key of an unscripted swing's clip row (exe `0x6a40d0`, `0x69f530`): the combined attack result and the mask of
/// the hands that attacked. `main` and `off` are the results `SetAttackResult` stored for the two hands (1 hit,
/// 2 critical, 3 miss, 4 death blow, 9 backstab, 0 none) and `style` the attacker's weapon style (`GetWeaponStyle`: 1
/// one-handed, 2 dual, 3 two-handed, 0 none). None when the engine picks no clip: no result at all, or a death blow
/// (the command then returns -1 at `0x7a8965`). A critical counts as a hit; two results combine only as hit and hit,
/// hit and miss or miss and miss (a pair that agrees gives its result, a mixed pair 0, whose row is `Invalid`).
fn swing_key(main: i32, off: i32, style: i32) -> Option<(i32, i32)> {
    if (main == 0 && off == 0) || main == 4 || off == 4 {
        return None;
    }
    let main = if main == 2 { 1 } else { main };
    let off = if off == 2 { 1 } else { off };
    let result = match (main, off) {
        (m, 0) => m,
        (0, o) => o,
        (1, 1 | 3) | (3, 1) => 1,
        (3, 3) => 3,
        _ => 0,
    };
    // A dual wielder serves the hands that attacked (a result of 1, 3 or 9); everyone else both sets of rows.
    let hand = |r: i32| matches!(r, 1 | 3 | 9) as i32;
    let wield = if style == 2 {
        hand(off) << 1 | hand(main)
    } else {
        3
    };
    Some((result, wield))
}

/// The states of the `nosynccombatanims` rows `key` matches (`swing_key`), in the engine's list order: the rows whose
/// `AttackerResult` is the key's and whose `WeaponWield` bits are all in the key's mask (`0xa3b240`), ordered by wield
/// and then by row. The order is the engine's set order, which is assumed from the row keys, not read.
fn swing_candidates(rows: &[SwingRow], (result, wield): (i32, i32)) -> Vec<&str> {
    let mut rows: Vec<&SwingRow> = rows
        .iter()
        .filter(|row| row.result == result && row.wield & !wield == 0)
        .collect();
    rows.sort_by_key(|row| row.wield);
    rows.iter().map(|row| row.state.as_str()).collect()
}

/// The engine's choice among `len` candidates (exe `0xa3afe0`): the first when there is one, else a random one, and
/// when the attacker's last pick (`last`: its index and key) was for the same key, one of the others at an offset of
/// 1 to `len - 2` from it (so never the same one twice, nor the one just before it). The engine draws with the C
/// `rand()`, 15 bits; `rng` stands in.
fn pick_index(
    len: usize,
    last: Option<(usize, (i32, i32))>,
    key: (i32, i32),
    rng: &mut Rng,
) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut draw = || (rng.next_u64() >> 49) as usize;
    match last {
        Some((index, last_key)) if last_key == key => {
            let step = if len > 2 { 1 + draw() % (len - 2) } else { 1 };
            (index + step) % len
        }
        _ => draw() % len,
    }
}

/// The outcome of one attack roll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Miss,
    Hit,
    Critical,
}

/// The score an attack must beat: `50 + attack + 4 - defense`, in percent points. Not clamped, as
/// in the engine: a score of 100 or more always hits and one of 0 or less never does.
pub fn hit_score(attack: f32, defense: f32) -> f32 {
    BASE_HIT_SCORE + attack + ATTACK_FLAT_BONUS - defense
}

/// The chance that a hit score hits, as a fraction.
pub fn hit_chance(score: f32) -> f32 {
    (score / 100.0).clamp(0.0, 1.0)
}

/// Roll an attack, drawing in the engine's order. First the target's displacement (percent) may
/// make it miss at once. Then the critical roll (`critical`, percent) is drawn, and last the hit
/// roll against `score`. A hit is critical when the critical roll succeeded.
pub fn roll(displacement: f32, score: f32, critical: f32, rng: &mut Rng) -> Hit {
    roll_with_dodge(displacement, score, critical, rng).0
}

/// [`roll`] that also returns the displacement roll (percent) when it made the attack miss: `rules_core` 0x175C6 keeps it
/// to tell an Evasion dodge from the rest of the displacement ([`evasion_reaction_due`]).
pub fn roll_with_dodge(
    displacement: f32,
    score: f32,
    critical: f32,
    rng: &mut Rng,
) -> (Hit, Option<f32>) {
    let dodge = rng.percent();
    if dodge < displacement {
        return (Hit::Miss, Some(dodge));
    }
    let critical = rng.percent() < critical;
    let hit = if rng.percent() >= score {
        Hit::Miss
    } else if critical {
        Hit::Critical
    } else {
        Hit::Hit
    };
    (hit, None)
}

/// Creature property 20: the half-width in degrees of the arc behind a target in which the creature's attacks flank
/// (`rules_core` 0x182FD reads it from the attacker; 10 or less means 60, more than 180 means 180).
pub const FLANKING_ANGLE: i32 = 20;
/// Ability 21, Combat Movement: the flank bonus base is 20.0 for its holder instead of 15.0 (`rules_core` 0x18378).
pub const COMBAT_MOVEMENT: i32 = 21;
/// Ability 3030, Shield Tactics: a holder with a shield worn cannot be flanked (`rules_core` 0x1820B).
pub const SHIELD_TACTICS: i32 = 3030;
/// Ability 4020, the Backstab talent: the one ability a backstab (attack result 9) needs (`rules_core` 0x18754).
pub const BACKSTAB_TALENT: i32 = 4020;
/// Ability 150007, the trait that makes a creature immune to criticals and to backstabs (`rules_core` 0x187D0, 0x17CA3).
pub const CRIT_IMMUNITY: i32 = 150007;

/// The flank factor of an attack (`rules_core` function 0x181F0), `angle` being `GetAngleBetweenObjects(target, attacker)`
/// (180 straight behind the target). Zero outside the arc `180 +/- width`. Inside it is the base (15, or 20 with Combat
/// Movement) times a falloff from 1 straight behind to 0 at the arc's edge, times 1.0 for a two-handed weapon and 0.5 for
/// any other (0x1853F: `GetWeaponStyle == 3`). The arc, the base and the weapon factor are read from the disassembly; the
/// linear falloff is GUESSED (the divide at 0x18519 was not traced to its operands) and so is the shield-block variation
/// of the arc test (0x1842B to 0x184EA, ability 3074), which is left out.
pub fn flank_factor(angle: f32, width: f32, combat_movement: bool, two_handed: bool) -> f32 {
    let width = if width <= 10.0 {
        60.0
    } else {
        width.min(180.0)
    };
    let off = (angle - 180.0).abs();
    if off > width {
        return 0.0;
    }
    let base = if combat_movement { 20.0 } else { 15.0 };
    base * ((width - off) / width) * if two_handed { 1.0 } else { 0.5 }
}

/// The share the attack score grows by under a flank factor: `score * (1 + flank / 5)` (`rules_core` 0x179B0 to 0x179D2,
/// applied only when the factor is above zero).
pub fn flank_attack(attack: f32, flank: f32) -> f32 {
    if flank > 0.0 {
        attack * (1.0 + flank / 5.0)
    } else {
        attack
    }
}

/// Whether a plain hit becomes a backstab (attack result 9, `rules_core` 0x17DB0 and the test 0x18754): the attacker has the
/// Backstab talent, the target is humanoid and not critical-immune, the Backstab-blocking modal 11 is off, and the attack
/// flanks (a flank factor above zero). The alternative arm (ability 3002 against a target holding effect 1027 or 8) is left
/// out (GUESSED: those effect ids were not matched to their names).
pub fn backstab_due(talent: bool, humanoid: bool, immune: bool, modal: bool, flank: f32) -> bool {
    talent && humanoid && !immune && !modal && flank > 0.0
}

/// The Evasion talent's displacement bonus (`rules_core` 0x1760D: the reaction roll compares the dodge with 20.0 minus up to
/// 10.0 of a second random).
pub const EVASION_BONUS: f32 = 20.0;

/// Whether a dodge by the displacement roll `dodge` plays Evasion's reaction (effect 1055, `rules_core` 0x175FB to 0x17734,
/// verified from the disassembly, not run): the defender holds the Evasion talent (ability 3069), the dodge fell inside the
/// talent's own share (`dodge < 20.0 - 10.0 * r`, `r` a fresh random float) and the defender's current command is
/// type 13 (Wait), 1 (Attack) or none (type 0), so a creature that is walking or casting does not react.
pub fn evasion_reaction_due(has_talent: bool, dodge: f32, r: f32, command_type: i32) -> bool {
    has_talent && dodge < EVASION_BONUS - r * 10.0 && matches!(command_type, 0 | 1 | 13)
}

/// The damage roll of a weapon: between its `Damage` and `Damage * max(DamageRange, 1)`.
pub fn weapon_roll(damage: f32, range: f32, rng: &mut Rng) -> f32 {
    let top = damage * range.max(1.0);
    damage + rng.next_f32() * (top - damage)
}

/// The attribute bonus of a main-hand attack: `points` is how far the attribute (or the mean of the
/// weapon's two) is above 10. A single weapon gives half to three quarters of it and two weapons
/// a quarter to a half.
pub fn attribute_bonus(points: f32, dual_wielding: bool, rng: &mut Rng) -> f32 {
    let points = points.max(0.0);
    let fixed = if dual_wielding { 0.25 } else { 0.5 };
    points * fixed + rng.next_f32() * points * 0.25
}

/// The armor that counts against one hit: 70 percent of it and a random 0 to 30 percent more.
pub fn armor_roll(armor: f32, rng: &mut Rng) -> f32 {
    rng.next_f32() * armor * (1.0 - ARMOR_FIXED_SHARE) + armor * ARMOR_FIXED_SHARE
}

/// The parts of one hit's damage.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DamageParts {
    /// The weapon roll plus the attribute bonus plus the difficulty damage bonus.
    pub raw: f32,
    pub critical: bool,
    /// The attacker's `CriticalRange` property, in percent.
    pub critical_range: f32,
    /// The target's armor roll and the attacker's armor penetration.
    pub armor_roll: f32,
    pub armor_penetration: f32,
    /// The attacker's `DamageBonus` property, added after the armor.
    pub damage_bonus: f32,
    /// The attacker's rank scaling (`autoscale` `FDamageScale`) and the threshold above which it
    /// applies.
    pub scale: f32,
    pub scale_threshold: f32,
}

/// The damage ledger's note on one damage (`World::log_damage`): empty when the health changed, else why it did not
/// change, or a flag when no reason explains it.
fn ledger_note(before: f32, after: f32, immortal: bool, plot: bool) -> &'static str {
    if after != before {
        ""
    } else if before <= 0.0 {
        " (no change: health already 0)"
    } else if immortal {
        " (no change: immortal)"
    } else if plot {
        " (no change: plot)"
    } else {
        " FLAG: no health change, no reason"
    }
}

/// The damage of a hit. A critical multiplies the raw damage by `1.5 + CriticalRange / 100`. The
/// armor then takes off what it has beyond the penetration, a flat amount and not a percentage.
/// The damage bonus is added, a rank scale applies to damage above the threshold, and at least 1
/// remains.
pub fn damage(parts: &DamageParts) -> f32 {
    let mut total = parts.raw;
    if parts.critical {
        total *= CRITICAL_MULTIPLIER + parts.critical_range / 100.0;
    }
    total -= (parts.armor_roll - parts.armor_penetration).max(0.0);
    total += parts.damage_bonus;
    if parts.scale > 0.0 && total > parts.scale_threshold {
        total *= parts.scale;
    }
    total.max(MIN_DAMAGE)
}

/// Seconds a humanoid's melee attack with a weapon takes: the base time of its weapon style plus
/// the weapon's `DSpeed`, times `AttackSpeedModifier` limited to 0.5 to 1.5 (1 when below 0.5).
pub fn melee_attack_time(style: WeaponStyle, dspeed: f32, speed_modifier: f32) -> f32 {
    let base = match style {
        WeaponStyle::Single => 2.0,
        WeaponStyle::Dual => 1.5,
        WeaponStyle::TwoHanded => 2.5,
    };
    let modifier = if speed_modifier < 0.5 {
        1.0
    } else {
        speed_modifier.min(1.5)
    };
    (base + dspeed) * modifier
}

/// How a creature holds its weapons. The attack time switches on the engine's GetWeaponStyle
/// (0 and 1 give the single time, 2 dual, 3 two-handed); see [`Rules::weapon_style_code`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponStyle {
    Single,
    Dual,
    TwoHanded,
}

/// An action a creature is carrying out, advanced by [`World::tick_rules`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    /// Attack `target`: the blow resolves when `remaining` has run down to `blow` seconds (0 = the end of the swing's
    /// time; the view sets a later value, [`World::set_swing_blow`], so the blow lands on the clip's strike event, which
    /// is part-way through it), and the action ends, freeing the attacker, when `remaining` reaches 0.
    Attack {
        target: ObjectId,
        remaining: f32,
        blow: f32,
        landed: bool,
    },
}

/// The result of an attack that was resolved.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackResult {
    pub hit: Hit,
    pub damage: f32,
    pub killed: bool,
}

/// The `sound_weapon_hits` class of a `bitm_base` label ("Weapon - Battleaxe" is `Axe`, "Weapon - Maul" `Blunt`).
fn sound_class_of_label(label: &str) -> Option<&'static str> {
    let label = label.to_ascii_lowercase();
    if label.contains("axe") {
        Some("Axe")
    } else if label.contains("mace") || label.contains("maul") || label.contains("hammer") {
        Some("Blunt")
    } else {
        None
    }
}

/// The `sound_weapon_hits` column of a chest piece of `ArmorType` `armor_type` (see [`Rules::chest_sound_column`]).
fn armor_sound_column(armor_type: i32) -> Option<&'static str> {
    match armor_type {
        1 => Some("Armor-Leather"),
        2 => Some("Armor-Chain"),
        3 | 4 => Some("Armor-Metal"),
        5 => Some("Armor-Cloth"),
        _ => None,
    }
}

#[cfg(test)]
mod sound_class_tests {
    use super::{armor_sound_column, sound_class_of_label};

    #[test]
    fn a_worn_chest_asks_for_its_materials_column() {
        assert_eq!(armor_sound_column(1), Some("Armor-Leather"));
        assert_eq!(armor_sound_column(2), Some("Armor-Chain"));
        assert_eq!(armor_sound_column(4), Some("Armor-Metal"));
        assert_eq!(armor_sound_column(5), Some("Armor-Cloth"));
        assert_eq!(armor_sound_column(0), None);
    }

    #[test]
    fn axes_and_maces_ask_for_their_own_impact_row() {
        assert_eq!(sound_class_of_label("Weapon - Battleaxe"), Some("Axe"));
        assert_eq!(sound_class_of_label("Weapon - Waraxe"), Some("Axe"));
        assert_eq!(sound_class_of_label("Weapon - Mace"), Some("Blunt"));
        assert_eq!(sound_class_of_label("Weapon - Maul"), Some("Blunt"));
        assert_eq!(sound_class_of_label("Weapon - Longsword"), None);
    }
}

impl Rules {
    /// The item `creature` swings from `hand`: hand 1 is the main hand and any other value the off hand. The main
    /// hand is the natural weapon (the bite or claw in slot 13) when the creature has one, else the item in slot 0:
    /// `GetItemInEquipSlot(0, creature)` (handler 0x669c70) looks the slot-13 key up first and falls back to the
    /// slot. The off hand is slot 1 only. Verified for that routine; applying it to the weapon queries is a guess.
    pub fn weapon_item(&self, creature: ObjectId, hand: i32) -> Option<ObjectId> {
        let equipped = &self.creatures.get(&creature)?.inventory.equipped;
        if hand == 1 {
            equipped
                .get(&NATURAL_WEAPON_SLOT)
                .or_else(|| equipped.get(&MAIN_HAND_SLOT))
                .copied()
        } else {
            equipped.get(&OFF_HAND_SLOT).copied()
        }
    }

    /// The base item stats of the weapon `creature` holds in `hand` (see [`Rules::weapon_item`]). None when the
    /// creature is unknown, the hand is empty, or the base item has no stats row.
    pub fn weapon_stats(&self, creature: ObjectId, hand: i32) -> Option<&ItemStatDef> {
        let item = self.weapon_item(creature, hand)?;
        let base = self.items.get(&item)?.base_item;
        self.tables.item_stat(base)
    }

    /// The `bitm_base` row of the weapon `creature` holds in `hand` (see [`Rules::weapon_stats`]).
    pub fn weapon_base(&self, creature: ObjectId, hand: i32) -> Option<&BaseItemDef> {
        let item = self.weapon_item(creature, hand)?;
        self.tables.base_item(self.items.get(&item)?.base_item)
    }

    /// The `sound_weapon_hits` row the main-hand weapon's class asks for, when it is not the sword's: `Axe` for the
    /// battleaxe and the waraxe, `Blunt` for the mace and the maul. GUESSED from the base item's label: the exe takes the
    /// row from an item material id (`0x5b8c60`) that no item table holds (pass 666), and the table's labels are the
    /// weapon classes. None for any other weapon or an empty hand.
    pub fn weapon_sound_class(&self, creature: ObjectId) -> Option<&'static str> {
        sound_class_of_label(&self.weapon_base(creature, 1)?.label)
    }

    /// The `sound_weapon_hits` column a blow on `creature` lands on when it wears a chest piece: `Armor-Cloth` for
    /// clothing, `Armor-Leather` for light armour, `Armor-Chain` for medium and `Armor-Metal` for heavy and massive
    /// (GUESSED from the `bitm_base` `ArmorType` of the worn chest: the exe builds the kind-4 record from an item
    /// material id, `0x5b8c60`, that no item table holds). None with no chest piece or an unknown base item.
    pub fn chest_sound_column(&self, creature: ObjectId) -> Option<&'static str> {
        let chest = *self
            .creatures
            .get(&creature)?
            .inventory
            .equipped
            .get(&crate::rules::items::slot::CHEST)?;
        let base = self.tables.base_item(self.items.get(&chest)?.base_item)?;
        armor_sound_column(base.armor_type)
    }

    /// The base item id of the weapon in the main hand, if any.
    fn main_hand_base_item(&self, creature: ObjectId) -> Option<i32> {
        let item = self.weapon_item(creature, 1)?;
        Some(self.items.get(&item)?.base_item)
    }

    /// The value `GetWeaponStyle` returns (0x668a20 case 354 -> 0x6a3c30: the word at +0x5c of the creature's combat
    /// record). 0x6b8d40 refreshes it from the equipment: 0x7c3500 picks a style (OW, WS, TW or DW) and 0x7c3600
    /// stores 1 for OW (one weapon) and WS (weapon and shield), 2 for DW (two weapons), 3 for TW (two-handed) and 0
    /// for no style. The pick: the main-hand item must be a melee weapon (`Type` 2); a base item that fits the main
    /// hand only (`EquippableSlots` 1, 0xa664c0) is TW whatever the off hand holds; else a melee off hand is DW, a
    /// shield (`Type` 3) or an empty off hand is WS or OW, and any other pairing is no style.
    pub fn weapon_style_code(&self, creature: ObjectId) -> i32 {
        let kind = |hand: i32| {
            let item = self.weapon_item(creature, hand)?;
            self.tables.base_item(self.items.get(&item)?.base_item)
        };
        let Some(main) = kind(1).filter(|main| main.item_type == 2) else {
            return 0;
        };
        if main.equippable_slots == 1 {
            return 3;
        }
        match kind(0).map(|off| off.item_type) {
            None | Some(3) => 1,
            Some(2) => 2,
            Some(_) => 0,
        }
    }

    /// How `creature` holds its weapons (see [`WeaponStyle`]), from [`Rules::weapon_style_code`].
    pub fn weapon_style(&self, creature: ObjectId) -> WeaponStyle {
        match self.weapon_style_code(creature) {
            2 => WeaponStyle::Dual,
            3 => WeaponStyle::TwoHanded,
            _ => WeaponStyle::Single,
        }
    }

    /// The weapon mode a conditional passive is tested against (exe `0x71a0c0`): 1 a one-handed melee weapon alone,
    /// 2 a melee weapon and a shield, 4 a two-handed melee weapon (a base item that fits the main hand only:
    /// `EquippableSlots` 1, `0xa664c0`), 8 two melee weapons, 0x10 a ranged weapon or a staff (`Type` 6 or 5), and
    /// 0xff otherwise (no weapon, a weapon and something else), where no conditional passive counts.
    pub fn weapon_mode(&self, creature: ObjectId) -> u32 {
        let kind = |hand: i32| {
            let item = self.weapon_item(creature, hand)?;
            self.tables.base_item(self.items.get(&item)?.base_item)
        };
        let Some(main) = kind(1) else { return 0xff };
        match main.item_type {
            5 | 6 => 0x10,
            2 => match kind(0).map(|off| off.item_type) {
                None if main.equippable_slots == 1 => 4,
                None => 1,
                Some(3) => 2,
                Some(2) => 8,
                Some(_) => 0xff,
            },
            _ => 0xff,
        }
    }

    /// The attribute points above 10 that add to the damage of `creature`'s main-hand weapon
    /// (or to an unarmed attack, which uses Strength). Two attributes give their mean.
    fn attribute_points(&self, creature: ObjectId, weapon: Option<&ItemStatDef>) -> f32 {
        let [first, second] = weapon
            .filter(|w| w.attributes[0] > 0)
            .map_or([STRENGTH, 0], |w| w.attributes);
        let over = |attribute: i32| (self.value(creature, attribute) - 10.0).max(0.0);
        if second == 0 {
            over(first)
        } else {
            (over(first) + over(second)) / 2.0
        }
    }
}

impl World {
    /// The creature's rank: the one a script set, else its blueprint's (0 when unknown).
    pub fn creature_rank(&self, id: ObjectId) -> i32 {
        match self.game().value(id, "Rank") {
            Some(Variable::Int(rank)) => *rank,
            _ => self.rules.creatures.get(&id).map_or(0, |c| c.rank),
        }
    }

    /// The difficulty row in force: the game's `Difficulty` setting.
    fn difficulty_row(&self) -> super::tables::DifficultyDef {
        let id = self.difficulty();
        self.rules
            .tables
            .difficulty(id)
            .cloned()
            .unwrap_or_default()
    }

    /// The share of an area or ranged hit by `attacker` that lands on `target`: the difficulty's `FriendlyFire` when the
    /// target is not hostile to the attacker (an ally caught in the hit), else 1. The attacker itself is not friendly
    /// fire. 1 as well when the difficulty table is missing (the `healing_modifier` rule). Not decoded: the exe's reader
    /// of the column (no script names it), and which creatures count as allies (the hostility test is the port's).
    /// Pass 638: the exe has no reader of the column (no `difficulty` column has a name or hash in it, and no script
    /// names `FriendlyFire`). The difficulty enters friendly fire through the scripts: `rules_core` 0x7105 to 0x7281
    /// (the check before a damage is dealt) compares `GetGameDifficulty()` with 0 (Casual) and the damage's flag bits 128
    /// and 2048, and for two creatures of one group where the target is a follower (0x73A5: equal `GetGroupId` and
    /// `IsFollower`) returns 0 (read in the disassembly, not traced to its caller; it looks like the "may this hurt"
    /// test, so friendly fire would be off at Casual only). The port runs that script unchanged, so this share is 1.0 on every row and
    /// changes nothing; it stays for a modded `difficulty` table.
    pub(crate) fn friendly_fire_share(&mut self, attacker: ObjectId, target: ObjectId) -> f32 {
        if attacker == target || self.is_hostile_to(attacker, target) {
            return 1.0;
        }
        let id = self.difficulty();
        self.rules
            .tables
            .difficulty(id)
            .map_or(1.0, |def| def.friendly_fire)
    }

    /// Seconds the next attack by `attacker` takes: its shot time (see `shot_duration`), for a ranged weapon too. The
    /// attack command is type 1 for every weapon (`CommandAttack`, 0x66e710, sets type 1 through 0x742090), its handler
    /// 0x7a87c0 takes its total from `0x6a41a0`, which returns the attack record's `+0x64` (SetAttackDuration) exactly, and
    /// nothing in it reads `+0x60`, the aim loop (SetAimLoopDuration, 0x659d30). `+0x60` is the total of the handler
    /// 0x7a2410 only, a command type no script builder makes (the 13 command routines the scripts call build types 1 and
    /// up by their own names, none an aim) and `CommandAttack` never queues (pass 684, decompiled). Round 108 added the
    /// aim to the shot (a staff swing of 0.4 s); the exe's staff swing is the script's 0.3 s alone.
    pub fn attack_duration(&mut self, attacker: ObjectId) -> f32 {
        self.shot_duration(attacker)
    }

    /// The state name of the clip the next unscripted swing of `attacker` plays, picked as the engine does: the attack
    /// command (`0x7a87c0`) builds a key from the attacker's attack results and weapon style (`swing_key`), takes the
    /// rows of `nosynccombatanims` that match it (`swing_candidates`) and picks one at random, never the one it picked
    /// last for that key (`0xa3afe0`, [`pick_index`]). A swing with no stored result counts as a hit (the Rust formulas
    /// and a placeable target store none). None when the engine picks no clip (`swing_key`).
    fn swing_state(&mut self, attacker: ObjectId) -> Option<String> {
        let (main, off) = match self.rules.scripted.results.get(&attacker) {
            Some([main, off]) => (
                main.as_ref().map_or(0, |h| h.result),
                off.as_ref().map_or(0, |h| h.result),
            ),
            None => (1, 0),
        };
        let key = swing_key(main, off, self.rules.weapon_style_code(attacker))?;
        let candidates = swing_candidates(&self.rules.tables.swing_rows, key);
        let last = self.rules.swing_picks.get(&attacker).copied();
        let index = pick_index(candidates.len(), last, key, &mut self.rules.swing_rng);
        if candidates.len() > 1 {
            self.rules.swing_picks.insert(attacker, (index, key));
        }
        candidates.get(index).map(|state| (*state).to_owned())
    }

    /// Seconds an unscripted swing of `attacker`, whose appearance is `appearance`, lasts: [`CLIP_ATTACK_SHARE`] of the
    /// length of the clip its pick names (`swing_state`) in its `CombatModelTree`. A clip the tree lacks becomes
    /// `attk_v1` (the `Replacement` of every `anim_combat` swing row, `0x6a41a0`). None when the appearance has no tree,
    /// the tree no such clip, or the engine picks none.
    pub(crate) fn clip_attack_seconds(
        &mut self,
        attacker: ObjectId,
        appearance: i32,
    ) -> Option<f32> {
        let tree = self.rules.tables.combat_trees.get(&appearance)?.clone();
        let state = self.swing_state(attacker)?;
        let mut cache = self.attack_clips.borrow_mut();
        let clips = cache
            .entry(tree.clone())
            .or_insert_with(|| crate::anim_lookup::swing_seconds(&self.resources, &tree));
        let seconds = clips.get(&state).or_else(|| clips.get("attk_v1"))?;
        Some(seconds * CLIP_ATTACK_SHARE)
    }

    /// The shot time of the next attack by `attacker`: a script's SetAttackDuration wins. A humanoid with a weapon
    /// takes the engine's melee time (the script sets it for humanoids only: `rules_core` 0x16937). Anything else takes
    /// the engine's own time, from its attack clip (`0x6a41a0`, see [`World::clip_attack_seconds`]).
    fn shot_duration(&mut self, attacker: ObjectId) -> f32 {
        if let Some(seconds) = self
            .rules
            .creatures
            .get(&attacker)
            .and_then(|c| c.attack_duration)
        {
            return seconds;
        }
        // The appearance is the blueprint's unless a script recorded another (`appearance_of`, the same
        // answer IsHumanoid gives). A hero straight from its blueprint has no recorded row, so reading
        // the recorded row alone made it non-humanoid and gave it the default swing.
        let appearance = crate::script::funcs_state::appearance_of(self, attacker);
        let humanoid = self.rules.tables.is_humanoid_appearance(appearance);
        match self.rules.weapon_stats(attacker, 1) {
            Some(weapon) if humanoid => melee_attack_time(
                self.rules.weapon_style(attacker),
                weapon.dspeed,
                self.rules.value(attacker, ATTACK_SPEED_MODIFIER),
            ),
            // An unarmed humanoid is on the clip path too: `rules_core` passes the (invalid) weapon to its attack-time
            // helper 0x01A910, which returns 0.0 for it, so no SetAttackDuration (pass 539); `0x6a40d0` reads the hands'
            // attack RESULTS, which the script stored, so the attack command reaches `0x6a41a0` (the clip's 0.8).
            _ => self
                .clip_attack_seconds(attacker, appearance)
                .unwrap_or(DEFAULT_ATTACK_DURATION),
        }
    }

    /// Start an attack by `attacker` on `target`. The attack resolves after its duration, in
    /// [`World::tick_rules`]. Returns false if either creature is missing, the attacker is dead,
    /// or the attacker is already doing something.
    pub fn start_attack(&mut self, attacker: ObjectId, target: ObjectId) -> bool {
        if self.is_placeable(target) {
            return self.start_attack_on_placeable(attacker, target);
        }
        if !self.ensure_creature(attacker) || !self.ensure_creature(target) {
            return false;
        }
        if self.is_down(attacker) {
            return false;
        }
        if self.rules.creatures[&attacker].action.is_some() {
            return false;
        }
        self.set_attack_target_record(attacker, target);
        if std::env::var_os("DAO_COMBAT_LOG").is_some() && self.hero() == Some(attacker) {
            println!("[combat] hero swings at {target:?}");
        }
        // The install's scripts roll the attack and set its duration (SetAttackDuration); the
        // Rust formulas run only when they set no result.
        if !self.scripted_attack_begin(attacker, target) && !self.rules.scripted.disabled {
            self.rules.scripted.fallbacks += 1;
            if self.rules.scripted.fallbacks <= 3 {
                eprintln!(
                    "rules: attack {attacker:?} -> {target:?} uses the Rust formulas (the scripts set no result)"
                );
            }
        }
        let duration = self.attack_duration(attacker);
        // A melee swing begins (pass 751): COMBAT_INITIATED (30, `rules_core` builds the weapon arc of the swing) and
        // MELEE_ATTACK_START (5, the cores' debug case) to the attacker, the target as event object 0. GUESSED moment.
        if self.ranged_reach(attacker).is_none() {
            for kind in [EventType::COMBAT_INITIATED, EventType::MELEE_ATTACK_START] {
                let mut event = Event::new(kind, target, attacker);
                event.set_object(0, target);
                self.dispatch(event);
            }
        }
        if self.ranged_reach(attacker).is_some() {
            if std::env::var_os("DAO_COMBAT_LOG").is_some() {
                println!(
                    "[combat] t={:.2} shot {attacker:?} -> {target:?} ammunition {:?}",
                    self.now().as_secs_f32(),
                    self.ammunition_of(attacker).map(|(_, stack)| stack)
                );
            }
            self.spend_ammunition(attacker);
        }
        if std::env::var_os("DAO_COMBAT_LOG").is_some() {
            println!(
                "[combat] t={:.2} swing {attacker:?} -> {target:?} duration {duration:.2} target health {:.1}/{:.1} attack {:.1} defense {:.1} armor {:.1} (base {:.2} modifier {:.2}) str {:.1} rank {}",
                self.now().as_secs_f32(),
                self.rules.current(target, HEALTH),
                self.rules.value(target, HEALTH),
                self.rules.value(attacker, ATTACK),
                self.rules.value(target, DEFENSE),
                self.rules.value(target, ARMOR),
                self.rules.base(target, ARMOR),
                self.rules.modifier(target, ARMOR),
                self.rules.value(attacker, STRENGTH),
                self.creature_rank(attacker),
            );
        }
        // The attacker turns to its target for the swing
        if let (Some(a), Some(t)) = (
            self.object(attacker).map(|o| o.position),
            self.object(target).map(|o| o.position),
        ) {
            if (t[0] - a[0]).hypot(t[1] - a[1]) > 1e-3 {
                self.face_direction(attacker, [t[0] - a[0], t[1] - a[1], 0.0]);
            }
        }
        let miss = self
            .rules
            .scripted
            .results
            .get(&attacker)
            .and_then(|slots| slots[0].as_ref())
            .is_some_and(|h| h.result == 3);
        self.push_anim_event(crate::animation::AnimEvent::Attack {
            who: attacker,
            target,
            duration,
            miss,
        });
        self.rules.creatures.entry(attacker).or_default().action = Some(Action::Attack {
            target,
            remaining: duration,
            blow: 0.0,
            landed: false,
        });
        true
    }

    fn is_placeable(&self, id: ObjectId) -> bool {
        self.object(id)
            .is_some_and(|o| o.object_type & crate::world::object_type::PLACEABLE != 0)
    }

    /// A swing at a placeable (the oil barrels the knights shoot with a fire arrow, the night's `arl101ip_fire_target`).
    /// It has no stats to roll against: the swing takes the attacker's time, turns it to the target, and at the end
    /// signals ATTACKED (1001) at the placeable, whose script reacts (the fire target lights the trap when the shooter is
    /// the knight, `arl101ip_fire_target` 0x44D). Pass 379: before this, `start_attack` refused a placeable (no creature
    /// record), the knight's order ended at once and the trap never started. The exe's own path is not read; the event
    /// and its creator are what the fire target's script reads.
    fn start_attack_on_placeable(&mut self, attacker: ObjectId, target: ObjectId) -> bool {
        if !self.ensure_creature(attacker) || self.is_down(attacker) {
            return false;
        }
        if self.rules.creatures[&attacker].action.is_some() {
            return false;
        }
        self.set_attack_target_record(attacker, target);
        let duration = self.attack_duration(attacker);
        if let (Some(a), Some(t)) = (
            self.object(attacker).map(|o| o.position),
            self.object(target).map(|o| o.position),
        ) {
            if (t[0] - a[0]).hypot(t[1] - a[1]) > 1e-3 {
                self.face_direction(attacker, [t[0] - a[0], t[1] - a[1], 0.0]);
            }
        }
        self.push_anim_event(crate::animation::AnimEvent::Attack {
            who: attacker,
            target,
            duration,
            miss: false,
        });
        self.rules.creatures.entry(attacker).or_default().action = Some(Action::Attack {
            target,
            remaining: duration,
            blow: 0.0,
            landed: false,
        });
        true
    }

    /// The blow of `attacker` on a placeable that has health (pass 704: the Alienage ogre bashing `cli600ip_closed_gate`,
    /// UTP `Health` 150). A placeable has no defense or armor, so the blow always lands for the attacker's weapon roll
    /// (its natural weapon for an ogre, the unarmed 3 without one). GUESSED: the exe's damage on a placeable is not read.
    fn strike_placeable(&mut self, attacker: ObjectId, target: ObjectId) {
        let weapon = self.rules.weapon_stats(attacker, 1).cloned();
        let amount = match &weapon {
            Some(w) => weapon_roll(w.damage, w.damage_range, &mut self.rules.rng),
            None => UNARMED_DAMAGE,
        };
        self.damage_placeable(target, amount, attacker);
    }

    /// Lower a placeable's health by `amount` (rounded up to whole points) and signal DAMAGED at it; when it runs out
    /// signal DEATH once and leave the health at 0. A placeable whose health is 0 or less (no `Health` in its UTP, or
    /// already down) takes nothing; an immortal one keeps 1 as a creature does. The `Plot` flag does not protect it:
    /// the gate is `Plot` 1 and its own script reacts to the death (it destroys `cli600ip_gate_blocker`). Returns true
    /// if this blow brought it down.
    pub fn damage_placeable(&mut self, target: ObjectId, amount: f32, creator: ObjectId) -> bool {
        let Some(before) = self.placeable_health(target).filter(|&h| h > 0) else {
            return false;
        };
        if amount <= 0.0 {
            return false;
        }
        // A placeable whose blueprint gives it 1 point of health and no script set it is a scripted target, not a thing to
        // break (`arl101ip_fire_target`, the night's fire target, died to a knight's fire arrow and has no DEATH branch).
        // Pass 734, GUESSED: the exe's rule for such a target was not read; the gate (150) and any health a script set break.
        if before <= 1 && !self.creation.placeable_health.contains_key(&target) {
            return false;
        }
        let mut health = before - amount.ceil() as i32;
        if health <= 0 && self.is_immortal(target) {
            health = 1;
        }
        let health = health.max(0);
        self.creation.placeable_health.insert(target, health);
        self.signal_event(Event::new(EventType::DAMAGED, creator, target), None);
        if health == 0 {
            self.signal_event(Event::new(EventType::DEATH, creator, target), None);
            return true;
        }
        false
    }

    /// Resolve one attack now: roll it, work out the damage and apply it. Returns None if either
    /// creature is missing.
    pub fn resolve_attack(&mut self, attacker: ObjectId, target: ObjectId) -> Option<AttackResult> {
        if !self.ensure_creature(attacker) || !self.ensure_creature(target) {
            return None;
        }
        let difficulty = self.difficulty_row();
        let player = |world: &World, id| world.creature_rank(id) == PLAYER_RANK;
        let weapon = self.rules.weapon_stats(attacker, 1).cloned();
        let staff = self.rules.main_hand_base_item(attacker) == Some(STAFF_BASE_ITEM);

        let mut attack = self.rules.value(attacker, ATTACK);
        attack += weapon.as_ref().map_or(0.0, |w| w.attack);
        if player(self, attacker) {
            attack += difficulty.attack_bonus;
        }
        // Flanking (`rules_core` 0x17986): an attack from behind the target scales the attack score.
        let flank = self.flank_of(attacker, target);
        attack = flank_attack(attack, flank);
        let mut defense = self.rules.value(target, DEFENSE);
        if player(self, target) {
            defense += difficulty.defense_bonus;
        }
        let critical_chance = self.rules.value(attacker, MELEE_CRIT_MODIFIER)
            + weapon.as_ref().map_or(0.0, |w| w.crit_chance_modifier);
        let displacement = self.rules.value(target, DISPLACEMENT);

        // Arrow geometry (pass 772, GUESSED: the exe's projectile step is undecoded): a shot whose straight line from the
        // shooter's chest to the target's meets level geometry (the sight mask, as a perception line) ends in the wall.
        if self.ranged_reach(attacker).is_some() {
            let chest = |w: &World, id: ObjectId| {
                w.object(id)
                    .map(|o| [o.position[0], o.position[1], o.position[2] + 1.0])
            };
            if let (Some(from), Some(to)) = (chest(self, attacker), chest(self, target)) {
                if !self.line_clear(from, to) {
                    return Some(AttackResult {
                        hit: Hit::Miss,
                        damage: 0.0,
                        killed: false,
                    });
                }
            }
        }
        let autocrit = self.rules.creature_has_effect(attacker, AUTOCRIT);
        let (hit, dodge) = if staff {
            // A mage staff always hits (GetAttackResult).
            (Hit::Hit, None)
        } else {
            roll_with_dodge(
                displacement,
                hit_score(attack, defense),
                critical_chance,
                &mut self.rules.rng,
            )
        };
        // rules_core 0x17b3e and 0x17b77 test the target's Death Hex and the attacker's Autocrit.
        let hit =
            if (autocrit || self.rules.creature_has_effect(target, DEATH_HEX)) && hit == Hit::Hit {
                Hit::Critical
            } else {
                hit
            };
        // 0x17c18–0x17cc6 checks the target's trait after both ordinary and forced criticals.
        let hit = if hit == Hit::Critical
            && self.rules.creatures[&target]
                .abilities
                .contains(&CRIT_IMMUNITY)
        {
            Hit::Hit
        } else {
            hit
        };
        // A plain hit from behind by a Backstab rogue is a backstab (result 9). The port deals it as a critical hit
        // (GUESSED: the damage script's backstab branch was not read).
        let hit = if hit == Hit::Hit && self.backstab_due_for(attacker, target, flank) {
            Hit::Critical
        } else {
            hit
        };
        if let Some(dodge) = dodge {
            let r = self.rules.rng.next_f32();
            let command = self
                .current_command(target)
                .map_or(0, |c| c.borrow().ty as i32);
            let talent = self.rules.creatures[&target]
                .abilities
                .contains(&EVASION_TALENT);
            if evasion_reaction_due(talent, dodge, r, command) {
                // Effect 1055, applied instantly by the script after the dodge; its handler plays the reaction.
                self.apply_effect(
                    target,
                    crate::rules::effects::EffectSpec::new(
                        EVASION,
                        crate::rules::effects::DurationType::Instant,
                        0.0,
                        target,
                    ),
                );
            }
        }
        if hit == Hit::Miss {
            self.push_anim_event(crate::animation::AnimEvent::Evade { who: target });
            // "Miss!" over the one who evaded (`ui_messages` 4); only a party member's fight floats it, as the
            // floaty range test would drop the rest (GUESSED placement: over the target)
            if self.party_members().contains(&attacker) || self.party_members().contains(&target) {
                self.ui_message(target, 4);
            }
            return Some(AttackResult {
                hit,
                damage: 0.0,
                killed: false,
            });
        }

        if hit == Hit::Critical && (player(self, attacker) || player(self, target)) {
            // The "Critical Hit" row of `screenshake` (presentation 8). The engine's gate for a blow out of the
            // party's sight is not decoded, so only the party's own blows shake the screen.
            self.push_screen_shake(CRITICAL_HIT_SHAKE);
        }
        let weapon_damage = match &weapon {
            Some(w) => weapon_roll(w.damage, w.damage_range, &mut self.rules.rng),
            None => UNARMED_DAMAGE,
        };
        let amount = if staff {
            // A staff adds a quarter of the spell power, three to four parts in four, and ignores
            // armor (`0x01905D`).
            let power = self.rules.value(attacker, SPELL_POWER) / 4.0;
            weapon_damage + power * 0.75 + self.rules.rng.next_f32() * power * 0.25
        } else {
            let dual = self.rules.weapon_style(attacker) == WeaponStyle::Dual;
            let points = self.rules.attribute_points(attacker, weapon.as_ref());
            let attribute_mod = weapon
                .as_ref()
                .map_or(UNARMED_ATTRIBUTE_MOD, |w| w.attribute_mod);
            let attribute = attribute_bonus(points, dual, &mut self.rules.rng) * attribute_mod;
            let armor = self.rules.value(target, ARMOR);
            let penetration = weapon.as_ref().map_or(0.0, |w| w.armor_penetration)
                + self.rules.value(attacker, AP_BONUS);
            let scale_threshold = match difficulty.damage_scaling_threshold {
                t if t > 0.0 => t,
                _ => DEFAULT_SCALING_THRESHOLD,
            };
            let parts = DamageParts {
                raw: weapon_damage
                    + attribute
                    + if player(self, attacker) {
                        difficulty.damage_bonus
                    } else {
                        0.0
                    },
                critical: hit == Hit::Critical,
                critical_range: self.rules.value(attacker, CRITICAL_RANGE),
                armor_roll: armor_roll(armor, &mut self.rules.rng),
                armor_penetration: penetration,
                damage_bonus: self.rules.value(attacker, DAMAGE_BONUS),
                scale: self
                    .rules
                    .tables
                    .damage_scale
                    .get(&self.creature_rank(attacker))
                    .copied()
                    .unwrap_or(0.0),
                scale_threshold,
            };
            damage(&parts)
        };
        // A ranged hit that catches an ally is cut to the difficulty's friendly fire share (1 for a hostile target).
        let amount = if self.ranged_reach(attacker).is_some() {
            amount * self.friendly_fire_share(attacker, target)
        } else {
            amount
        };
        let killed = self.damage_creature(target, amount, attacker);
        Some(AttackResult {
            hit,
            damage: amount,
            killed,
        })
    }

    /// The flank factor of `attacker`'s blow on `target` ([`flank_factor`]); 0 for a target that cannot be flanked: it holds
    /// flank immunity (effect 1050), or Shield Tactics with a shield worn (`rules_core` 0x181F0 to 0x18251).
    pub fn flank_of(&self, attacker: ObjectId, target: ObjectId) -> f32 {
        let (Some(a), Some(t)) = (
            self.rules.creatures.get(&attacker),
            self.rules.creatures.get(&target),
        ) else {
            return 0.0;
        };
        let shield = self.rules.weapon_item(target, 0).is_some_and(|item| {
            self.rules
                .items
                .get(&item)
                .and_then(|i| self.rules.tables.base_item(i.base_item))
                .is_some_and(|b| b.item_type == 3)
        });
        if (t.abilities.contains(&SHIELD_TACTICS) && shield)
            || self.rules.creature_has_effect(target, FLANK_IMMUNITY)
        {
            return 0.0;
        }
        let Some(angle) = crate::script::funcs_ai::angle_between(self, target, attacker) else {
            return 0.0;
        };
        flank_factor(
            angle,
            self.rules.value(attacker, FLANKING_ANGLE),
            a.abilities.contains(&COMBAT_MOVEMENT),
            self.rules.weapon_style_code(attacker) == 3,
        )
    }

    /// [`backstab_due`] for a blow of `attacker` on `target` whose flank factor is `flank`.
    fn backstab_due_for(&self, attacker: ObjectId, target: ObjectId, flank: f32) -> bool {
        let Some(creature) = self.rules.creatures.get(&attacker) else {
            return false;
        };
        let appearance = crate::script::funcs_state::appearance_of(self, target);
        backstab_due(
            creature.abilities.contains(&BACKSTAB_TALENT),
            self.rules.tables.is_humanoid_appearance(appearance),
            self.rules
                .creatures
                .get(&target)
                .is_some_and(|t| t.abilities.contains(&CRIT_IMMUNITY)),
            self.ai.is_modal(attacker, 11),
            flank,
        )
    }

    /// A screen-shake effect (type 6) from `creator` on `target`: the camera shakes when the party is in it, as the critical
    /// hit's does (GUESSED: the exe's gate for who sees a shake is unread). The effect's floats are the `screenshake` row's
    /// frequencies and amplitudes (the scripts read them from the table, m2da 193), so the row is found by its amplitudes;
    /// the Default row (1) when none matches.
    pub fn screen_shake_effect(
        &mut self,
        creator: ObjectId,
        target: ObjectId,
        floats: &crate::det::HashMap<i32, f32>,
    ) {
        let party = self.party_members();
        if !party.contains(&creator) && !party.contains(&target) && target != ObjectId::INVALID {
            return;
        }
        let (ax, ay) = (
            floats.get(&2).copied().unwrap_or(0.0),
            floats.get(&3).copied().unwrap_or(0.0),
        );
        let row = self.twoda("screenshake").and_then(|t| {
            (0..t.row_count())
                .filter_map(|i| t.row(i))
                .find(|r| {
                    (r.float("Amplitude_X") - ax).abs() < 1e-4
                        && (r.float("Amplitude_Y") - ay).abs() < 1e-4
                })
                .map(|r| r.int("ID"))
        });
        self.push_screen_shake(row.unwrap_or(DEFAULT_SHAKE));
    }

    /// rules_core 0x56B0–0x597F. The budget uses property selector 1 (maximum) while the debit
    /// uses selector 3 (current). A fully absorbed hit returns before the health/damage events.
    fn mana_shield_share(
        &mut self,
        target: ObjectId,
        amount: f32,
        damage_type: i32,
    ) -> Option<f32> {
        use super::tables::MANA_STAMINA;
        if amount < 1.0 || damage_type == 6 {
            return Some(amount);
        }
        let shield = self
            .rules
            .creatures
            .get(&target)?
            .effects
            .active()
            .iter()
            .find(|e| e.spec.kind == MANA_SHIELD)
            .cloned()
            .or_else(|| {
                crate::script::funcs_effects::worn_engine_effects(self, target)
                    .into_iter()
                    .find(|e| e.spec.kind == MANA_SHIELD)
            });
        let Some(shield) = shield else {
            return Some(amount);
        };
        let expansion = self.package_loaded("core_ep1")
            || crate::script::funcs_object::module_int_local(self, "VAR_MODULE_EP1_SUCCESSOR")
                .is_some_and(|value| value != 0);
        let factor = |index, default| {
            shield
                .spec
                .floats
                .get(&index)
                .copied()
                .filter(|&v| expansion && v > 0.0)
                .unwrap_or(default)
        };
        let cost = self
            .rules
            .value(target, MANA_STAMINA)
            .min(amount * factor(0, 1.5));
        let remaining = (amount - cost * factor(1, 0.75)).max(0.0);
        let pool = self.rules.script_current(target, MANA_STAMINA);
        self.rules.set_current(target, MANA_STAMINA, pool - cost);
        (remaining >= 1.0).then_some(remaining)
    }

    /// rules_core 0x602E–0x614D invokes its heal helper before subtracting damage. Healing
    /// at full health is capped immediately. The first ward is consumed even when healing fails.
    fn trigger_life_ward(&mut self, target: ObjectId, damage: f32) {
        let maximum = self.rules.value(target, HEALTH);
        let current = self.rules.current(target, HEALTH);
        if current - damage >= maximum * LIFE_WARD_THRESHOLD {
            return;
        }
        let Some(ward) = self.rules.creatures.get(&target).and_then(|c| {
            c.effects
                .active()
                .iter()
                .find(|e| e.spec.kind == LIFE_WARD)
                .cloned()
        }) else {
            return;
        };
        // Effects_HandleApplyEffectHeal (0x82D9): Healing_Effect_Factor, difficulty for
        // rank 100, and the Blood Magic penalty. The caller passes the normal-heal flag.
        if !self.rules.creature_has_effect(target, CURSE_OF_MORTALITY) {
            let mut heal = ward.spec.floats.get(&0).copied().unwrap_or(0.0)
                * (self.rules.value(target, 51) / 100.0);
            if self.creature_rank(target) == 100 {
                let modifier = self.healing_modifier();
                if modifier > 0.0 {
                    heal *= modifier;
                }
            }
            if self.ai.is_modal(target, 10700) {
                heal /= 10.0;
            }
            if heal > 0.0 {
                self.rules.set_current(target, HEALTH, current + heal);
            }
        }
        crate::script::funcs_effects::remove_effects_firing(self, target, |e| {
            e.handle == ward.handle
        });
    }

    /// rules_core 0x3493–0x3531 checks AbilityType 2 and the target's current Antimagic
    /// Ward. This guard serves recipients without an APPLY_EFFECT handler.
    pub(crate) fn spell_warded(&mut self, target: ObjectId, ability: i32) -> bool {
        ability > 0
            && self.rules.creature_has_effect(target, SPELL_WARD)
            && self.ability_row(ability, "AbilityType") as i32 == 2
    }

    /// Lower the health of `target` by `amount`, signal DAMAGED, and kill it if health runs out.
    /// Returns true if this damage killed it. Damage of zero or less does nothing.
    pub fn damage_creature(&mut self, target: ObjectId, amount: f32, creator: ObjectId) -> bool {
        self.damage_creature_of_type(target, amount, creator, 1)
    }

    pub(crate) fn damage_creature_of_type(
        &mut self,
        target: ObjectId,
        amount: f32,
        creator: ObjectId,
        damage_type: i32,
    ) -> bool {
        if amount <= 0.0 || !self.ensure_creature(target) {
            return false;
        }
        let before = self.rules.current(target, HEALTH);
        let Some(amount) = self.mana_shield_share(target, amount, damage_type) else {
            return false;
        };
        self.trigger_life_ward(target, amount);
        let mut health = self.rules.current(target, HEALTH) - amount;
        // An immortal creature (SetImmortal) keeps one health: it is hurt and never killed.
        if health <= 0.0 && self.is_immortal(target) {
            health = IMMORTAL_FLOOR;
        }
        if health > 0.0 {
            let max = self.rules.value(target, HEALTH).max(1.0);
            self.push_anim_event(crate::animation::AnimEvent::Hurt {
                who: target,
                heavy: amount > max * HEAVY_HIT_SHARE,
            });
        }
        super::stats::set_hp_cause("damage");
        self.rules.set_current(target, HEALTH, health.max(0.0));
        let after = self.rules.current(target, HEALTH);
        self.log_damage(target, amount, before, after, "damage");
        self.heroic_damage(creator, target, before - after);
        self.signal_event(Event::new(EventType::DAMAGED, creator, target), None);
        if health <= 0.0 {
            return self.kill_creature(target, creator);
        }
        false
    }

    /// The damage ledger (`DAO_DAMAGE_LEDGER=1`, todo-inventory 2b.9): one line per damage a creature takes, with its
    /// health before and after and the path that applied it (`damage`: [`World::damage_creature`]; `script`: a script's
    /// write of the current health). Damage that changed no health is flagged unless a reason explains it: the health
    /// was already 0, the creature is immortal, or it is plot-critical (the plot reasons are not checked further).
    pub(crate) fn log_damage(
        &self,
        target: ObjectId,
        amount: f32,
        before: f32,
        after: f32,
        path: &str,
    ) {
        static LEDGER: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if amount <= 0.0 || !*LEDGER.get_or_init(|| std::env::var_os("DAO_DAMAGE_LEDGER").is_some())
        {
            return;
        }
        let resref = self.object(target).map_or("?", |o| o.resref.as_str());
        let note = ledger_note(
            before,
            after,
            self.is_immortal(target),
            crate::script::funcs_query::is_plot_of(self, target),
        );
        eprintln!(
            "[damage] {target:?} {resref} amount {amount:.2} health {before:.2} -> {after:.2} ({path}){note}"
        );
    }

    /// Advance the rules by `dt` seconds: expire effects, and carry out the actions of the
    /// creatures that have one. An attack whose target is gone or dead does nothing, and one
    /// farther than `STRIKE_RANGE` from the party leader swings without landing.
    pub fn tick_rules(&mut self, dt: f32) {
        let ids: Vec<ObjectId> = self.rules.creatures.keys().copied().collect();
        for id in ids {
            let expired = match self.rules.creatures.get_mut(&id) {
                Some(creature) => {
                    // DAOrigins 0x6fa1d0 primes a new owner's timestamp with zero elapsed time.
                    // Effect update 0x7a0b10 uses that owner delta, rather than time since load.
                    let effect_dt = if std::mem::take(&mut creature.restored_effect_clock_pending) {
                        0.0
                    } else {
                        dt
                    };
                    creature.effects.tick(effect_dt)
                }
                None => continue,
            };
            // The effects that ran out are removed, and their REMOVE_EFFECT runs before the creature's action is read.
            for active in &expired {
                self.fire_removed_effect(id, active);
            }
            let Some(action) = self
                .rules
                .creatures
                .get(&id)
                .map(|creature| creature.action)
            else {
                continue;
            };
            let Some(Action::Attack {
                target,
                remaining,
                blow,
                landed,
            }) = action
            else {
                continue;
            };
            let remaining = remaining - dt;
            let keep = |this: &mut Self, landed: bool| {
                this.set_action(
                    id,
                    Some(Action::Attack {
                        target,
                        remaining,
                        blow,
                        landed,
                    }),
                );
            };
            if landed {
                // The blow has landed on the strike event; the rest of the swing is the recovery (audit-combat 2).
                if remaining > 0.0 {
                    keep(self, true);
                } else {
                    self.set_action(id, None);
                }
                continue;
            }
            if remaining > blow.max(0.0) {
                keep(self, false);
                continue;
            }
            if remaining > 0.0 {
                keep(self, true);
            } else {
                self.set_action(id, None);
            }
            let target_alive = self.contains(target) && !self.is_down(target);
            if target_alive && !self.is_down(id) && self.is_placeable(target) {
                self.signal_event(Event::new(EventType(1001), id, target), None);
                self.strike_placeable(id, target);
            } else if target_alive && !self.is_down(id) && !self.strikes(id) {
                self.rules.scripted.scripted_swings.remove(&id);
            } else if target_alive && !self.is_down(id) {
                if !self.scripted_impact(id) {
                    self.resolve_attack(id, target);
                }
            } else {
                self.rules.scripted.scripted_swings.remove(&id);
            }
        }
    }

    /// The view tells the rules the swing of `id` in progress (a swing of `duration` seconds) lands its blow on the clip's
    /// strike event: `at` seconds after the swing began instead of at its end (the exe lands the blow on the animation's strike event, audit-combat 2;
    /// the port had it land when the whole swing time had run). The rest of the time is the recovery. Without a view (a
    /// headless run) the blow stays at the end.
    pub fn set_swing_blow(&mut self, id: ObjectId, duration: f32, at: f32) {
        if let Some(Action::Attack {
            remaining,
            blow,
            landed: false,
            ..
        }) = self
            .rules
            .creatures
            .get_mut(&id)
            .and_then(|c| c.action.as_mut())
        {
            *blow = (duration - at).clamp(0.0, *remaining);
        }
    }

    /// Whether the swing of `id` lands: it is within `STRIKE_RANGE` of the party leader, or there
    /// is no leader.
    fn strikes(&self, id: ObjectId) -> bool {
        let leader = self
            .party_leader()
            .and_then(|l| self.object(l))
            .map(|o| o.position);
        match (leader, self.object(id).map(|o| o.position)) {
            (Some(l), Some(p)) => (p[0] - l[0]).hypot(p[1] - l[1]) <= STRIKE_RANGE,
            _ => true,
        }
    }

    fn set_action(&mut self, id: ObjectId, action: Option<Action>) {
        if let Some(creature) = self.rules.creatures.get_mut(&id) {
            creature.action = action;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::scripted::HandResult;
    use super::super::tables::testing::table;
    use super::super::tables::{Tables, CURRENT_CLASS};
    use super::super::Rules;
    use super::*;
    use crate::game_state::GLOBAL;

    /// A world whose rules hold a warrior class and the health, attack and defense properties.
    fn world_with_warriors() -> (World, ObjectId, ObjectId) {
        let tables = Tables::from_source(|name| {
            match name {
            "properties" => Some(table(
                "2DA V2.0\n\n  ID Stat Type Min Max\n\
                 1 Strength ATTRIBUTE 0 1000\n\
                 7 Health DEPLETABLE 1 9999\n\
                 9 Attack ATTRIBUTE 0 1000\n\
                 10 Defense ATTRIBUTE 0 1000\n\
                 11 Armor ATTRIBUTE 0 1000\n",
            )),
            "cla_data" => Some(table(
                "2DA V2.0\n\n  ID Label BaseHealth BaseAttack BaseDefense\n 1 Warrior 100 60 45\n",
            )),
            "bitm_base" => Some(table(
                "2DA V2.0\n\n  ID Label EquippableSlots Range\n 2 Longsword 3 0\n 16 Staff 1 45\n",
            )),
            "itemstats" => Some(table(
                "2DA V2.0\n\n  ID Label Attack Damage DamageRange ArmorPenetration AttributeMod \
                 CritChanceModifier DSpeed Attribute0 Attribute1\n 2 Longsword 0 7 1.5 2 1 2 -0.1 1 0\n",
            )),
            "difficulty" => Some(table(
                "2DA V2.0\n\n  ID Label AttackBonus DefenseBonus DamageBonus DmgScalingThresh\n \
                 0 Casual 20 20 10 2\n",
            )),
            _ => None,
        }
        });
        let mut world = crate::world::test_world();
        world.rules = Rules::for_tests(tables);
        let a = world.create_fake_pc();
        let b = world.create_fake_pc();
        world.rules.set_base(a, CURRENT_CLASS, 1.0);
        world.rules.set_base(b, CURRENT_CLASS, 1.0);
        (world, a, b)
    }

    /// Pass 379: a swing at a placeable (the knights' fire arrow at `arl101ip_fire_target`) was refused because the
    /// placeable has no creature record, so the order ended at once and ATTACKED never reached the barrel. It now takes
    /// the swing's time and signals ATTACKED (1001) at the placeable, creator the attacker.
    #[test]
    fn a_swing_at_a_placeable_signals_attacked_on_it() {
        let (mut world, a, _b) = world_with_warriors();
        let barrel = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "arl101ip_fire_target",
        ));
        assert!(world.start_attack(a, barrel), "the swing is accepted");
        assert!(world.rules.creatures[&a].action.is_some());
        let before = world.pending_events();
        world.tick_rules(5.0);
        assert!(
            world.rules.creatures[&a].action.is_none(),
            "the swing ended"
        );
        assert_eq!(world.pending_events(), before + 1, "ATTACKED was signalled");
    }

    /// Pass 704: a blow on a placeable with health lowers it, signals DAMAGED each time and DEATH once at 0; one
    /// without health (the barrel) takes nothing; an immortal one stays at 1.
    #[test]
    fn blows_on_a_placeable_lower_its_health_and_signal_damaged_then_death() {
        let (mut world, a, _b) = world_with_warriors();
        let gate = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "cli600ip_closed_gate",
        ));
        let barrel = world.insert(crate::world::Object::new(
            crate::world::object_type::PLACEABLE,
            "barrel",
        ));
        world.creation.placeable_health.insert(gate, 10);
        let before = world.pending_events();
        assert!(!world.damage_placeable(gate, 4.0, a));
        assert_eq!(world.placeable_health(gate), Some(6));
        assert_eq!(world.pending_events(), before + 1, "DAMAGED");
        assert!(
            world.damage_placeable(gate, 7.0, a),
            "this blow brings it down"
        );
        assert_eq!(world.placeable_health(gate), Some(0));
        assert_eq!(world.pending_events(), before + 3, "DAMAGED and DEATH");
        assert!(
            !world.damage_placeable(gate, 7.0, a),
            "a down placeable takes nothing"
        );
        assert_eq!(world.pending_events(), before + 3);
        assert!(
            !world.damage_placeable(barrel, 7.0, a),
            "no health, no damage"
        );
        assert_eq!(world.placeable_health(barrel), None);
        // a swing through the action runs the same path
        world.creation.placeable_health.insert(barrel, 2);
        assert!(world.start_attack(a, barrel));
        world.tick_rules(5.0);
        assert_eq!(
            world.placeable_health(barrel),
            Some(0),
            "UNARMED_DAMAGE 3 > 2"
        );
    }

    #[test]
    fn the_same_seed_gives_the_same_rolls() {
        let mut a = Rng::seeded(7);
        let mut b = Rng::seeded(7);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut c = Rng::seeded(8);
        assert_ne!(Rng::seeded(7).next_u64(), c.next_u64());
    }

    #[test]
    fn next_f32_is_in_the_unit_interval() {
        let mut rng = Rng::seeded(1);
        for _ in 0..10_000 {
            let x = rng.next_f32();
            assert!((0.0..1.0).contains(&x));
        }
    }

    #[test]
    fn the_hit_score_is_fifty_plus_attack_and_four_minus_defense() {
        assert_eq!(hit_score(0.0, 0.0), 54.0);
        assert_eq!(hit_score(60.0, 45.0), 69.0);
        // Not clamped in the score. The chance is, so a score over 100 always hits.
        assert_eq!(hit_score(200.0, 0.0), 254.0);
        assert_eq!(hit_chance(254.0), 1.0);
        assert_eq!(hit_chance(-10.0), 0.0);
        assert_eq!(hit_chance(69.0), 0.69);
    }

    #[test]
    fn displacement_misses_before_the_other_rolls_and_a_sure_score_hits() {
        let mut rng = Rng::seeded(3);
        assert!((0..100).all(|_| roll(100.0, 1000.0, 100.0, &mut rng) == Hit::Miss));
        assert!((0..100).all(|_| roll(0.0, 1000.0, 0.0, &mut rng) == Hit::Hit));
        assert!((0..100).all(|_| roll(0.0, 1000.0, 100.0, &mut rng) == Hit::Critical));
        assert!((0..100).all(|_| roll(0.0, 0.0, 100.0, &mut rng) == Hit::Miss));
    }

    #[test]
    fn the_hit_rate_follows_the_score() {
        let mut rng = Rng::seeded(11);
        let hits = (0..10_000)
            .filter(|_| roll(0.0, 69.0, 0.0, &mut rng) != Hit::Miss)
            .count();
        assert!((6700..7100).contains(&hits), "about 69 percent: {hits}");
    }

    #[test]
    fn a_weapon_roll_stays_between_its_damage_and_its_range() {
        let mut rng = Rng::seeded(2);
        for _ in 0..1000 {
            let damage = weapon_roll(7.0, 1.5, &mut rng);
            assert!((7.0..=10.5).contains(&damage));
        }
        // A range below one cannot shrink the damage.
        assert_eq!(weapon_roll(4.0, 0.5, &mut rng), 4.0);
    }

    #[test]
    fn the_attribute_bonus_is_half_to_three_quarters_of_the_points() {
        let mut rng = Rng::seeded(2);
        for _ in 0..1000 {
            assert!((5.0..=7.5).contains(&attribute_bonus(10.0, false, &mut rng)));
            assert!((2.5..=5.0).contains(&attribute_bonus(10.0, true, &mut rng)));
        }
        assert_eq!(attribute_bonus(-3.0, false, &mut rng), 0.0);
    }

    #[test]
    fn the_armor_roll_is_seventy_to_one_hundred_percent() {
        let mut rng = Rng::seeded(2);
        for _ in 0..1000 {
            assert!((14.0..=20.0).contains(&armor_roll(20.0, &mut rng)));
        }
    }

    #[test]
    fn armor_takes_off_a_flat_amount_beyond_the_penetration() {
        let parts = DamageParts {
            raw: 10.0,
            armor_roll: 6.0,
            ..Default::default()
        };
        assert_eq!(damage(&parts), 4.0);
        assert_eq!(
            damage(&DamageParts {
                armor_penetration: 4.0,
                ..parts
            }),
            8.0
        );
        // Penetration beyond the armor adds nothing.
        assert_eq!(
            damage(&DamageParts {
                armor_penetration: 40.0,
                ..parts
            }),
            10.0
        );
        // At least one point goes through.
        assert_eq!(
            damage(&DamageParts {
                armor_roll: 50.0,
                ..parts
            }),
            MIN_DAMAGE
        );
    }

    #[test]
    fn a_critical_multiplies_by_one_and_a_half_plus_the_critical_range() {
        let parts = DamageParts {
            raw: 10.0,
            critical: true,
            ..Default::default()
        };
        assert_eq!(damage(&parts), 15.0);
        assert_eq!(
            damage(&DamageParts {
                critical_range: 50.0,
                ..parts
            }),
            20.0
        );
    }

    #[test]
    fn the_damage_bonus_adds_after_the_armor_and_the_scale_applies_over_the_threshold() {
        let parts = DamageParts {
            raw: 10.0,
            armor_roll: 4.0,
            damage_bonus: 2.0,
            ..Default::default()
        };
        assert_eq!(damage(&parts), 8.0);
        let scaled = DamageParts {
            scale: 0.5,
            scale_threshold: 7.0,
            ..parts
        };
        assert_eq!(damage(&scaled), 4.0);
        let below = DamageParts {
            scale_threshold: 9.0,
            ..scaled
        };
        assert_eq!(damage(&below), 8.0);
    }

    #[test]
    fn the_melee_attack_time_follows_the_style_the_dspeed_and_the_speed_modifier() {
        assert_eq!(melee_attack_time(WeaponStyle::Single, -0.1, 1.0), 1.9);
        assert_eq!(melee_attack_time(WeaponStyle::Dual, 0.0, 1.0), 1.5);
        assert_eq!(melee_attack_time(WeaponStyle::TwoHanded, 0.5, 1.0), 3.0);
        // A modifier under half counts as one, and one over one and a half as one and a half.
        assert_eq!(melee_attack_time(WeaponStyle::Dual, 0.0, 0.2), 1.5);
        assert_eq!(melee_attack_time(WeaponStyle::Dual, 0.0, 9.0), 2.25);
        assert_eq!(melee_attack_time(WeaponStyle::Dual, 0.0, 0.5), 0.75);
    }

    #[test]
    fn a_fixed_seed_gives_the_same_fight() {
        // Two identical fights from the same seed: the same sequence of outcomes.
        let fight = |seed: u64| {
            let mut rng = Rng::seeded(seed);
            (0..200)
                .map(|_| roll(0.0, hit_score(60.0, 45.0), 5.0, &mut rng))
                .collect::<Vec<_>>()
        };
        assert_eq!(fight(42), fight(42));
        let outcomes = fight(42);
        assert!(outcomes.contains(&Hit::Miss));
        assert!(outcomes.contains(&Hit::Hit));
    }

    #[test]
    fn a_fixed_seed_gives_the_same_damage_in_the_world() {
        let run = || {
            let (mut world, a, b) = world_with_warriors();
            world.rules.seed(99);
            let hits: Vec<Hit> = (0..10)
                .map(|_| world.resolve_attack(a, b).unwrap().hit)
                .collect();
            (hits, world.rules.current(b, HEALTH))
        };
        let (first_hits, first_health) = run();
        assert_eq!(run(), (first_hits.clone(), first_health));
        assert!(
            first_hits.iter().any(|&h| h != Hit::Miss),
            "some attack lands"
        );
        assert!(first_health < 100.0, "the target took damage");
    }

    #[test]
    fn the_damage_ledger_flags_only_damage_that_changes_nothing_for_no_reason() {
        // Health that moved needs no reason. Damage to a creature at 0, an immortal or a plot creature is explained.
        assert_eq!(ledger_note(50.0, 40.0, false, false), "");
        assert_eq!(
            ledger_note(0.0, 0.0, false, false),
            " (no change: health already 0)"
        );
        assert_eq!(ledger_note(1.0, 1.0, true, false), " (no change: immortal)");
        assert_eq!(ledger_note(50.0, 50.0, false, true), " (no change: plot)");
        assert!(ledger_note(50.0, 50.0, false, false).contains("FLAG"));
    }

    #[test]
    fn a_creature_dies_once_its_health_runs_out_and_is_marked_dead() {
        let (mut world, a, b) = world_with_warriors();
        assert!(!world.damage_creature(b, 60.0, a));
        assert!(world.damage_creature(b, 60.0, a), "this damage kills");
        assert!(world.script.state.is_dead(b));
        assert_eq!(world.rules.current(b, HEALTH), 0.0);
        assert!(
            !world.damage_creature(b, 60.0, a),
            "a dead creature dies only once"
        );
    }

    /// An immortal creature (SetImmortal) takes the damage down to 1 health and is not killed. The DAMAGED event
    /// still goes out, with the creature at 1: `creature_core`'s DAMAGED branch (the surrender) reads health below 2.
    #[test]
    fn an_immortal_creature_drops_to_one_health_and_is_not_killed() {
        let (mut world, a, b) = world_with_warriors();
        world.object_mut(b).unwrap().overrides.immortal = Some(true);
        assert!(
            !world.damage_creature(b, 1000.0, a),
            "an immortal creature is not killed"
        );
        assert_eq!(
            world.rules.current(b, HEALTH),
            1.0,
            "the floor is one health"
        );
        assert!(!world.script.state.is_dead(b));
        world.tick(0.1);
        assert!(
            world.dispatched.contains(&(b, EventType::DAMAGED)),
            "DAMAGED is signalled to the immortal creature"
        );
        assert!(!world.dispatched.contains(&(b, EventType::DEATH)));
    }

    /// Pass 751: a melee swing starts with COMBAT_INITIATED (30) and MELEE_ATTACK_START (5) at the attacker.
    #[test]
    fn a_melee_swing_sends_combat_initiated_and_melee_attack_start_to_the_attacker() {
        let (mut world, a, b) = world_with_warriors();
        world.dispatched.clear();
        assert!(world.start_attack(a, b));
        let sent: Vec<_> = world
            .dispatched
            .iter()
            .filter(|(to, _)| *to == a)
            .map(|(_, kind)| *kind)
            .collect();
        assert!(sent.contains(&EventType::COMBAT_INITIATED), "{sent:?}");
        assert!(sent.contains(&EventType::MELEE_ATTACK_START), "{sent:?}");
    }

    #[test]
    fn an_attack_resolves_after_its_duration() {
        let (mut world, a, b) = world_with_warriors();
        assert!(world.start_attack(a, b));
        assert!(!world.start_attack(a, b), "one action at a time");
        world.tick_rules(0.5);
        assert!(matches!(
            world.rules.creatures[&a].action,
            Some(Action::Attack { .. })
        ));
        world.tick_rules(DEFAULT_ATTACK_DURATION);
        assert_eq!(world.rules.creatures[&a].action, None);
    }

    /// Pass 765: the view tells the rules where the clip's strike event falls; the blow resolves there and the attacker
    /// stays busy to the end of the swing's time.
    #[test]
    fn a_blow_lands_on_the_strike_event_and_the_swing_runs_on() {
        let (mut world, a, b) = world_with_warriors();
        // a sure hit: the test is about when the blow lands, not whether it does
        world.rules.set_base(a, ATTACK, 1000.0);
        assert!(world.start_attack(a, b));
        world.set_swing_blow(a, DEFAULT_ATTACK_DURATION, 0.3);
        let before = world.rules.current(b, HEALTH);
        world.tick_rules(0.2);
        assert_eq!(world.rules.current(b, HEALTH), before, "not yet struck");
        world.tick_rules(0.2);
        assert!(
            matches!(
                world.rules.creatures[&a].action,
                Some(Action::Attack { landed: true, .. })
            ),
            "the blow has landed and the attacker is still in the swing"
        );
        assert!(
            world.rules.current(b, HEALTH) < before,
            "the target felt the blow"
        );
        world.tick_rules(DEFAULT_ATTACK_DURATION);
        assert_eq!(world.rules.creatures[&a].action, None);
    }

    /// Pass 772: a screen-shake effect shakes the camera when the party is in it, and not for a fight elsewhere.
    #[test]
    fn a_screen_shake_effect_shakes_the_camera_for_the_party_only() {
        let (mut world, a, b) = world_with_warriors();
        let floats = crate::det::HashMap::default();
        world.screen_shake_effect(a, b, &floats);
        assert!(world.take_screen_shakes().is_empty(), "strangers fight");
        let hero = world.create_fake_pc();
        world.set_hero_for_tests(hero);
        world.screen_shake_effect(a, hero, &floats);
        assert_eq!(world.take_screen_shakes(), vec![DEFAULT_SHAKE]);
    }

    /// Pass 489: the original's village fight 89 m and more from the party swings for ten minutes without a hit
    /// (night13 saves), while the fights near the party resolve.
    #[test]
    fn a_swing_far_from_the_party_leader_does_not_land() {
        let (mut world, a, b) = world_with_warriors();
        let leader = world.create_fake_pc();
        world.set_hero_for_tests(leader);
        world.object_mut(leader).unwrap().position = [STRIKE_RANGE + 10.0, 0.0, 0.0];
        let full = world.rules.current(b, HEALTH);
        for _ in 0..20 {
            assert!(world.start_attack(a, b));
            world.tick_rules(5.0);
            assert_eq!(world.rules.creatures[&a].action, None, "the swing ended");
        }
        assert_eq!(world.rules.current(b, HEALTH), full, "no far swing landed");
        world.object_mut(leader).unwrap().position = [10.0, 0.0, 0.0];
        for _ in 0..20 {
            assert!(world.start_attack(a, b));
            world.tick_rules(5.0);
        }
        assert!(world.rules.current(b, HEALTH) < full, "a near swing landed");
    }

    /// The `nosynccombatanims` rows of the install, by `(AttackerResult, WeaponWield, state)`.
    fn swing_rows() -> Vec<SwingRow> {
        [
            (0, 0, ""),
            (1, 1, "attk_v1"),
            (1, 1, "attk_v2"),
            (1, 1, "attk_v3"),
            (1, 2, "attk_v4"),
            (1, 2, "attk_v5"),
            (1, 2, "attk_v6"),
            (3, 1, "miss_v1"),
            (3, 1, "miss_v2"),
            (3, 2, "miss_v3"),
            (3, 2, "miss_v4"),
            (9, 0, "talent_backstab"),
            (4, 0, ""),
        ]
        .iter()
        .map(|&(result, wield, state)| SwingRow {
            result,
            wield,
            state: state.to_owned(),
        })
        .collect()
    }

    #[test]
    fn a_swings_key_combines_the_hand_results_as_the_engine_does() {
        // One hand: its own result, a critical as a hit; every wield for anyone but a dual wielder.
        assert_eq!(swing_key(1, 0, 0), Some((1, 3)));
        assert_eq!(swing_key(2, 0, 1), Some((1, 3)));
        assert_eq!(swing_key(3, 0, 3), Some((3, 3)));
        assert_eq!(swing_key(9, 0, 1), Some((9, 3)));
        // No result, or a death blow: no clip.
        assert_eq!(swing_key(0, 0, 0), None);
        assert_eq!(swing_key(4, 0, 0), None);
        assert_eq!(swing_key(1, 4, 2), None);
        // Two hands: hit with miss is a hit, miss with miss a miss, a backstab with anything a mixed 0.
        assert_eq!(swing_key(1, 3, 2), Some((1, 3)));
        assert_eq!(swing_key(3, 1, 2), Some((1, 3)));
        assert_eq!(swing_key(3, 3, 2), Some((3, 3)));
        assert_eq!(swing_key(9, 1, 2), Some((0, 3)));
        // A dual wielder with one hand's result serves that hand's rows only.
        assert_eq!(swing_key(1, 0, 2), Some((1, 1)));
        assert_eq!(swing_key(0, 3, 2), Some((3, 2)));
    }

    #[test]
    fn a_swings_candidates_are_the_rows_of_its_key() {
        let rows = swing_rows();
        assert_eq!(
            swing_candidates(&rows, (1, 3)),
            ["attk_v1", "attk_v2", "attk_v3", "attk_v4", "attk_v5", "attk_v6"]
        );
        assert_eq!(
            swing_candidates(&rows, (1, 1)),
            ["attk_v1", "attk_v2", "attk_v3"]
        );
        assert_eq!(
            swing_candidates(&rows, (1, 2)),
            ["attk_v4", "attk_v5", "attk_v6"]
        );
        assert_eq!(
            swing_candidates(&rows, (3, 3)),
            ["miss_v1", "miss_v2", "miss_v3", "miss_v4"]
        );
        // A row with no wield serves every mask.
        assert_eq!(swing_candidates(&rows, (9, 1)), ["talent_backstab"]);
        assert_eq!(swing_candidates(&rows, (0, 3)), [""]);
    }

    /// Real data: the table's rows and every combat tree's swing clips (a survey, printed with `--nocapture`): the rows
    /// of a hit and a miss, and for each tree the mean length of the clips a hit and a miss can pick, with the fallback
    /// to `attk_v1` for the ones the tree lacks.
    #[test]
    #[ignore = "needs DAO_PATH pointing at a Dragon Age: Origins install"]
    fn swing_rows_and_clips_on_real_data() {
        let game = std::path::PathBuf::from(std::env::var("DAO_PATH").expect("set DAO_PATH"));
        let rm = aurora::dao::index_dao(&game).expect("index the install");
        let tables = Tables::load(&rm);
        assert_eq!(tables.swing_rows.len(), 13);
        let hit = swing_candidates(&tables.swing_rows, (1, 3));
        assert_eq!(
            hit,
            ["attk_v1", "attk_v2", "attk_v3", "attk_v4", "attk_v5", "attk_v6"]
        );
        let miss = swing_candidates(&tables.swing_rows, (3, 3));
        assert_eq!(miss, ["miss_v1", "miss_v2", "miss_v3", "miss_v4"]);
        let mean = |clips: &crate::det::HashMap<String, f32>, states: &[&str]| -> Option<f32> {
            let seconds: Vec<f32> = states
                .iter()
                .filter_map(|s| clips.get(*s).or_else(|| clips.get("attk_v1")))
                .copied()
                .collect();
            (!seconds.is_empty()).then(|| seconds.iter().sum::<f32>() / seconds.len() as f32)
        };
        let mut trees: Vec<_> = tables.combat_trees.iter().collect();
        trees.sort();
        let mut done = std::collections::BTreeSet::new();
        for (id, tree) in trees {
            if !done.insert(tree.clone()) {
                continue;
            }
            let clips = crate::anim_lookup::swing_seconds(&rm, tree);
            let old = {
                let attk: Vec<f32> = (1..=6)
                    .filter_map(|n| clips.get(&format!("attk_v{n}")))
                    .copied()
                    .collect();
                (!attk.is_empty()).then(|| attk.iter().sum::<f32>() / attk.len() as f32)
            };
            let mut states: Vec<_> = clips.keys().cloned().collect();
            states.sort();
            eprintln!(
                "{id:>3} {tree}: old mean {old:?}, hit {:?}, miss {:?}, states {states:?}",
                mean(&clips, &hit),
                mean(&clips, &miss),
            );
        }
    }

    #[test]
    fn the_pick_never_repeats_the_last_one_nor_the_one_before_it() {
        let key = (1, 3);
        let mut rng = Rng::seeded(7);
        // The first pick of a key is any; one candidate is always that one.
        assert_eq!(pick_index(1, Some((0, key)), key, &mut rng), 0);
        let mut seen = [false; 6];
        for _ in 0..200 {
            seen[pick_index(6, None, key, &mut rng)] = true;
        }
        assert!(seen.iter().all(|&s| s), "every candidate can come first");
        // The next pick of the same key: offset 1 to 4 of 6, so never 0 (the same) or 5 (the one before).
        let mut offsets = [false; 6];
        for _ in 0..200 {
            offsets[(pick_index(6, Some((2, key)), key, &mut rng) + 6 - 2) % 6] = true;
        }
        assert_eq!(offsets, [false, true, true, true, true, false]);
        // Two candidates alternate; a pick for another key starts afresh.
        assert_eq!(pick_index(2, Some((0, key)), key, &mut rng), 1);
        assert_eq!(pick_index(2, Some((1, key)), key, &mut rng), 0);
        let other = (3, 3);
        let firsts: std::collections::HashSet<_> = (0..100)
            .map(|_| pick_index(4, Some((1, key)), other, &mut rng))
            .collect();
        assert!(firsts.len() > 2);
    }

    #[test]
    fn an_unscripted_non_humanoid_swings_for_the_clip_it_picks() {
        let (mut world, a, _b) = world_with_warriors();
        world.rules.tables.swing_rows = swing_rows();
        // Appearance 26 (the revenant) with a combat tree that has the six attack clips of 2.0 to 3.0 s and one miss
        // clip of 1.0 s (the cache is filled here, in place of the files).
        world.creation.appearance.insert(a, 26);
        world
            .rules
            .tables
            .combat_trees
            .insert(26, "c_reva_cbt".to_owned());
        let clips: crate::det::HashMap<String, f32> = [
            ("attk_v1", 2.0),
            ("attk_v2", 2.5),
            ("attk_v3", 3.0),
            ("attk_v4", 2.0),
            ("attk_v5", 2.5),
            ("attk_v6", 3.0),
            ("miss_v1", 1.0),
        ]
        .iter()
        .map(|&(state, seconds)| (state.to_owned(), seconds))
        .collect();
        world
            .attack_clips
            .borrow_mut()
            .insert("c_reva_cbt".to_owned(), clips);
        // A hit (no stored result counts as one): 0.8 of one of the six, and each of the first three picks is a
        // different clip of the set while the key is the same.
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..40 {
            let seconds = world.attack_duration(a);
            assert!(
                [1.6, 2.0, 2.4].iter().any(|s| (seconds - s).abs() < 1e-5),
                "{seconds}"
            );
            seen.insert((seconds * 100.0).round() as i32);
        }
        assert_eq!(seen.len(), 3, "all three lengths come up");
        // A miss plays a miss clip; a tree without the picked miss clip falls back to attk_v1.
        let miss = || {
            [
                Some(HandResult {
                    result: 3,
                    effect: Variable::Void,
                }),
                None,
            ]
        };
        world.rules.scripted.results.insert(a, miss());
        let seconds: Vec<f32> = (0..40).map(|_| world.attack_duration(a)).collect();
        assert!(seconds.iter().any(|s| (s - 0.8).abs() < 1e-5), "miss_v1");
        assert!(seconds
            .iter()
            .all(|&s| (s - 0.8).abs() < 1e-5 || (s - 1.6).abs() < 1e-5));
        // A death blow picks no clip: the default.
        world.rules.scripted.results.insert(
            a,
            [
                Some(HandResult {
                    result: 4,
                    effect: Variable::Void,
                }),
                None,
            ],
        );
        assert_eq!(world.attack_duration(a), DEFAULT_ATTACK_DURATION);
        world.rules.scripted.results.remove(&a);
        // A script's duration still wins.
        world.rules.creatures.get_mut(&a).unwrap().attack_duration = Some(0.5);
        assert!((world.attack_duration(a) - 0.5).abs() < 1e-6);
        // A tree with no swing clip (a raven) keeps the default.
        world.rules.creatures.get_mut(&a).unwrap().attack_duration = None;
        world.creation.appearance.insert(a, 84);
        world
            .rules
            .tables
            .combat_trees
            .insert(84, "c_ravena_cbt".to_owned());
        world
            .attack_clips
            .borrow_mut()
            .insert("c_ravena_cbt".to_owned(), Default::default());
        assert_eq!(world.attack_duration(a), DEFAULT_ATTACK_DURATION);
    }

    #[test]
    fn an_unarmed_humanoid_swings_for_its_attack_clip() {
        let (mut world, a, _b) = world_with_warriors();
        // A humanoid with empty hands takes 0.8 of its tree's clip, as a non-humanoid does (pass 539).
        world.rules.tables.swing_rows = swing_rows();
        world.creation.appearance.insert(a, 2);
        world
            .rules
            .tables
            .combat_trees
            .insert(2, "combat_humanoid".to_owned());
        world.attack_clips.borrow_mut().insert(
            "combat_humanoid".to_owned(),
            [("attk_v1".to_owned(), 2.75)].into_iter().collect(),
        );
        world.rules.tables.humanoid_appearances.insert(2);
        assert!((world.attack_duration(a) - 2.2).abs() < 1e-5);
        // A script's duration still wins.
        world.rules.creatures.get_mut(&a).unwrap().attack_duration = Some(0.5);
        assert!((world.attack_duration(a) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_ranged_attack_takes_its_shot_time_and_not_its_aim_loop() {
        use super::super::items::Item;
        let (mut world, a, _b) = world_with_warriors();
        for (id, base) in [(0x600, 16), (0x601, 2)] {
            world.rules.items.insert(
                ObjectId(id),
                Item {
                    base_item: base,
                    ..Default::default()
                },
            );
            world
                .rules
                .creatures
                .get_mut(&a)
                .unwrap()
                .inventory
                .carried
                .push(ObjectId(id));
        }
        // The staff (SetAttackDuration 0.3 for item 16) with an aim loop of 0.5 (SetAimLoopDuration): the attack command
        // (0x7a87c0) lasts the 0.3 alone (pass 684).
        let equip = |world: &mut World, item: u32| {
            let creature = world.rules.creatures.get_mut(&a).unwrap();
            assert!(creature.inventory.equip(ObjectId(item), MAIN_HAND_SLOT));
        };
        equip(&mut world, 0x600);
        let creature = world.rules.creatures.get_mut(&a).unwrap();
        creature.attack_duration = Some(0.3);
        creature.aim_loop_duration = Some(0.5);
        assert!(
            (world.attack_duration(a) - 0.3).abs() < 1e-6,
            "the shot alone, the aim loop is the total of another command"
        );

        // A longsword is melee: the aim loop does not apply to it.
        equip(&mut world, 0x601);
        assert!(
            (world.attack_duration(a) - 0.3).abs() < 1e-6,
            "melee ignores the aim loop"
        );
    }

    #[test]
    fn the_main_hand_weapon_sets_the_damage_of_an_attack() {
        use super::super::items::Item;
        let (mut world, a, b) = world_with_warriors();
        world.rules.items.insert(
            ObjectId(0x600),
            Item {
                base_item: 2,
                ..Default::default()
            },
        );
        let creature = world.rules.creatures.get_mut(&a).unwrap();
        creature.inventory.carried.push(ObjectId(0x600));
        assert!(creature.inventory.equip(ObjectId(0x600), MAIN_HAND_SLOT));
        world.rules.seed(5);
        // The longsword rolls 7 to 10.5 and Strength 10 adds nothing. The target has no armor. A
        // critical hit is 1.5 times that.
        let results: Vec<AttackResult> = (0..200)
            .map(|_| world.resolve_attack(a, b).unwrap())
            .collect();
        for r in &results {
            match r.hit {
                Hit::Miss => assert_eq!(r.damage, 0.0),
                Hit::Hit => assert!((7.0..=10.5).contains(&r.damage), "{}", r.damage),
                Hit::Critical => assert!((10.5..=15.75).contains(&r.damage), "{}", r.damage),
            }
        }
        assert!(results.iter().any(|r| r.hit == Hit::Hit));
        assert!(results.iter().any(|r| r.hit == Hit::Critical));
    }

    #[test]
    fn a_staff_attacks_from_its_range_and_a_longsword_from_melee() {
        use super::super::items::Item;
        let (mut world, a, _b) = world_with_warriors();
        assert_eq!(world.ranged_reach(a), None, "no weapon: melee");
        // The mage's staff is base item 16 (`bitm_base` Range 45, Type 5); the longsword is 2 (Range 0).
        for (id, base) in [(0x600, 16), (0x601, 2)] {
            world.rules.items.insert(
                ObjectId(id),
                Item {
                    base_item: base,
                    ..Default::default()
                },
            );
            world
                .rules
                .creatures
                .get_mut(&a)
                .unwrap()
                .inventory
                .carried
                .push(ObjectId(id));
        }
        let equip = |world: &mut World, item: u32| {
            let creature = world.rules.creatures.get_mut(&a).unwrap();
            assert!(creature.inventory.equip(ObjectId(item), MAIN_HAND_SLOT));
        };
        equip(&mut world, 0x601);
        assert_eq!(world.ranged_reach(a), None, "the longsword is melee");
        // Equipping the staff in its place swaps the longsword back into the pack.
        equip(&mut world, 0x600);
        assert_eq!(world.ranged_reach(a), Some(45.0), "the staff is ranged");
    }

    /// Pass 772 (GUESSED): a ranged shot through level geometry ends in the wall and does no damage.
    #[test]
    fn a_shot_through_a_wall_misses() {
        use super::super::items::Item;
        use crate::physics::{Collision, NavGrid, NavMesh};
        let (mut world, a, b) = world_with_warriors();
        world.rules.items.insert(
            ObjectId(0x600),
            Item {
                base_item: 16,
                ..Default::default()
            },
        );
        let creature = world.rules.creatures.get_mut(&a).unwrap();
        creature.inventory.carried.push(ObjectId(0x600));
        assert!(creature.inventory.equip(ObjectId(0x600), MAIN_HAND_SLOT));
        world.object_mut(a).unwrap().position = [0.0, 0.0, 0.0];
        world.object_mut(b).unwrap().position = [10.0, 0.0, 0.0];
        let full = world.rules.current(b, HEALTH);
        let mesh = |tris: Vec<[[f32; 3]; 3]>| {
            let grid = NavGrid::from_cells(10, 10, 1.0, [0.0; 3], vec![1u8; 100]);
            NavMesh::from_parts(grid, Collision::from_triangles(tris))
        };
        world.set_navmesh(mesh(vec![[
            [5.0, -5.0, 0.0],
            [5.0, 5.0, 0.0],
            [5.0, 0.0, 10.0],
        ]]));
        let blocked = world.resolve_attack(a, b).unwrap();
        assert_eq!(blocked.hit, Hit::Miss);
        assert_eq!(world.rules.current(b, HEALTH), full, "the wall took it");
        world.set_navmesh(mesh(Vec::new()));
        assert_eq!(world.resolve_attack(a, b).unwrap().hit, Hit::Hit);
    }

    #[test]
    fn armor_and_the_difficulty_change_the_damage_of_a_player_party_member() {
        let (mut world, a, b) = world_with_warriors();
        // The party rank gets the difficulty's bonuses, here +10 damage.
        world.game.set_int(a, "Rank", PLAYER_RANK);
        world.game.set_int(GLOBAL, "Difficulty", 0);
        world.rules.set_base(b, ARMOR, 0.0);
        world.rules.seed(1);
        let unarmed = world.resolve_attack(a, b).unwrap();
        // Unarmed: 3 damage, Strength 10 adds no points, the difficulty adds 10.
        if unarmed.hit == Hit::Hit {
            assert_eq!(unarmed.damage, 13.0);
        }
        world.rules.set_base(b, ARMOR, 1000.0);
        let armored = (0..50)
            .map(|_| world.resolve_attack(a, b).unwrap())
            .filter(|r| r.hit != Hit::Miss)
            .all(|r| r.damage == MIN_DAMAGE);
        assert!(armored, "heavy armor leaves only the minimum");
    }

    #[test]
    fn a_dead_attacker_cannot_start_an_attack() {
        let (mut world, a, b) = world_with_warriors();
        world.script.state.mark_dead(a, true);
        assert!(!world.start_attack(a, b));
    }
    /// Pass 798: the dodge roll is kept and the draw order is the one `roll` always had.
    #[test]
    fn roll_with_dodge_keeps_the_displacement_roll_and_the_draw_order() {
        for seed in 0..50 {
            let (mut a, mut b) = (Rng::seeded(seed), Rng::seeded(seed));
            let plain = roll(30.0, 60.0, 20.0, &mut a);
            let (hit, dodge) = roll_with_dodge(30.0, 60.0, 20.0, &mut b);
            assert_eq!(plain, hit);
            assert!(dodge.is_none_or(|d| d < 30.0 && hit == Hit::Miss));
            assert_eq!(a.next_u64(), b.next_u64(), "the same draws");
        }
        assert_eq!(
            roll_with_dodge(100.0, 100.0, 0.0, &mut Rng::seeded(1)).0,
            Hit::Miss
        );
        assert!(roll_with_dodge(100.0, 100.0, 0.0, &mut Rng::seeded(1))
            .1
            .is_some());
        assert_eq!(
            roll_with_dodge(0.0, 100.0, 0.0, &mut Rng::seeded(1)),
            (Hit::Hit, None)
        );
    }

    /// Pass 798 (`rules_core` 0x175FB to 0x17734): Evasion's reaction needs the talent, a dodge inside its 10 to 20 point
    /// share, and an idle, waiting or attacking defender.
    #[test]
    fn evasion_reacts_only_for_the_talent_inside_its_share_and_when_not_moving() {
        assert!(evasion_reaction_due(true, 5.0, 0.5, 0), "idle");
        assert!(evasion_reaction_due(true, 5.0, 0.5, 1), "attacking");
        assert!(evasion_reaction_due(true, 5.0, 0.5, 13), "waiting");
        assert!(!evasion_reaction_due(true, 5.0, 0.5, 21), "walking");
        assert!(!evasion_reaction_due(true, 5.0, 0.5, 25), "casting");
        assert!(!evasion_reaction_due(false, 5.0, 0.5, 0), "no talent");
        // The share is 20 - 10 r: a roll of 12 is inside it for r 0.1 (19) and outside it for r 0.9 (11).
        assert!(evasion_reaction_due(true, 12.0, 0.1, 0));
        assert!(!evasion_reaction_due(true, 12.0, 0.9, 0));
        assert!(
            !evasion_reaction_due(true, 25.0, 0.0, 0),
            "a dodge from the base displacement alone"
        );
    }

    /// Pass 798 (`rules_core` 0x181F0): the flank arc is behind the target, 60 degrees wide each side unless the attacker's
    /// property 20 says more, and a two-handed weapon doubles the factor of the others.
    #[test]
    fn the_flank_factor_lives_behind_the_target_and_doubles_for_a_two_hander() {
        assert_eq!(
            flank_factor(180.0, 0.0, false, true),
            15.0,
            "straight behind, width 0 -> 60"
        );
        assert_eq!(flank_factor(180.0, 0.0, false, false), 7.5);
        assert_eq!(
            flank_factor(180.0, 0.0, true, true),
            20.0,
            "Combat Movement"
        );
        assert_eq!(flank_factor(0.0, 0.0, true, true), 0.0, "from the front");
        assert_eq!(flank_factor(90.0, 0.0, true, true), 0.0, "from the side");
        assert_eq!(
            flank_factor(241.0, 60.0, false, true),
            0.0,
            "just outside the arc"
        );
        assert!(
            (flank_factor(210.0, 60.0, false, true) - 7.5).abs() < 1e-4,
            "half way to the edge"
        );
        assert!(
            flank_factor(100.0, 90.0, false, true) > 0.0,
            "a wider arc reaches the side"
        );
        assert_eq!(
            flank_factor(0.0, 400.0, false, true),
            0.0,
            "capped at 180 degrees: the front is the edge"
        );
    }

    /// Pass 798 (`rules_core` 0x179B0): a flank scales the attack by one plus a fifth of the factor, and nothing without.
    #[test]
    fn a_flank_scales_the_attack_score() {
        assert_eq!(flank_attack(20.0, 0.0), 20.0);
        assert_eq!(flank_attack(20.0, 5.0), 40.0);
        assert_eq!(flank_attack(10.0, 7.5), 25.0);
    }

    /// Pass 798 (`rules_core` 0x18754): a backstab needs the talent, a humanoid that is not critical-immune, the modal off
    /// and a flank.
    #[test]
    fn a_backstab_needs_the_talent_a_humanoid_and_a_flank() {
        assert!(backstab_due(true, true, false, false, 7.5));
        assert!(!backstab_due(false, true, false, false, 7.5));
        assert!(!backstab_due(true, false, false, false, 7.5));
        assert!(!backstab_due(true, true, true, false, 7.5));
        assert!(!backstab_due(true, true, false, true, 7.5));
        assert!(!backstab_due(true, true, false, false, 0.0));
    }
}
