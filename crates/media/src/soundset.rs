//! Sound sets and voice lines: which sample a creature's sound set entry plays, and which sample
//! a conversation line plays.
//!
//! A creature's blueprint names its sound set (`SoundSet`, such as `ss_g_male_high_6`). The set's
//! table is the GDA `sse_<set>` (`sse_ss_g_male_high_6.gda`). Its rows give an entry number (`ID`)
//! and a talk string reference (`StrID`). The voice line is the sample named after the string
//! reference (`371802_m.wav`), in the FSB bank of the set (`ss_g_male_high_6.fsb`). Nearly every
//! sample is `<strref>_m`, also in female sets. Ten samples in five banks have a `<strref>_f` twin
//! too; the male one is preferred, since which one an engine plays for a speaker is not decoded.
//!
//! Entry numbers are the sound types of `ss_types.gda` (`NodeName`, `EntryIdx`): `1800` is COMBAT
//! DEATH and its variants are `1800` to `1899`. A set has a row for each variant it has (the
//! human set has `1800` to `1804`). A number that is a row's ID plays that row; a number with no
//! row plays the variants of its type, the 100 numbers from its hundred down.
//!
//! Conversation lines use the same names: a line's talk string reference is the sample's stem in
//! the conversation's voice bank (`vo_bank`, the FSB named `alistair_main`).
//!
//! The mapping is read from the install's tables. Which variant an engine picks at random, and the
//! probability column of `ss_types`, are not decoded: the caller picks among the variants.

use aurora::gda::Table;
use aurora::Result;

/// Suffixes of a voice sample's name after its talk string reference, the male one first.
///
/// The engine builds the voice event name `<bank>/VO/<strref>` (format `%ls/VO/%ld`, verified at
/// 0x7f2be9) and appends `_f` when the player character is female (the creature's byte at
/// `+0x7b0 -> +0x50` equals 2, verified 0x6a3650 and 0x7f2c28) and that `_f` event exists, `_m`
/// otherwise (0x7f2c2c..0x7f2c87). So the gender is the player's, not the speaker's. See
/// [`voice_stems_for`].
pub const VOICE_SUFFIXES: [&str; 2] = ["_m", "_f"];

/// Width of a sound type's range of entry numbers: `1800` to `1899`.
const TYPE_RANGE: i32 = 100;

/// One row of a sound set table: an entry number and the talk string of its voice line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetEntry {
    pub id: i32,
    pub str_ref: u32,
}

/// The rows of a sound set table (`sse_<set>.gda`, the bytes of the resource), in file order.
pub fn parse_set_table(gda: &[u8]) -> Result<Vec<SetEntry>> {
    let table = Table::from_gda(gda)?;
    let mut out = Vec::with_capacity(table.row_count());
    for i in 0..table.row_count() {
        let Some(row) = table.row(i) else { continue };
        out.push(SetEntry {
            id: row.int("ID"),
            str_ref: row.int("StrID") as u32,
        });
    }
    Ok(out)
}

/// The probability a sound type plays with when the script gives none: the `Probability` column
/// of the `ss_types` row whose `ID` is `type_id` (verified 0x6b5740, which reads that column of
/// table 0x8a). `None` when the table has no such type.
pub fn type_probability(ss_types: &[u8], type_id: i32) -> Result<Option<f32>> {
    let table = Table::from_gda(ss_types)?;
    Ok(table
        .find_row("ID", &type_id.to_string())
        .map(|row| row.float("Probability")))
}

/// Whether the `ss_types` row of `type_id` multiplies its probability by the per-count modifier: the
/// `BUseProbablityModifier` column (exe `0x6b5a0c`, hash `0x6ddd6b8b`; 20 of the 33 rows). The exe starts from 1, so a
/// type the table lacks (or a table without the column) uses it.
pub fn type_uses_modifier(ss_types: &Table, type_id: i32) -> bool {
    ss_types
        .find_row("ID", &type_id.to_string())
        .is_none_or(|row| row.int("BUseProbablityModifier") > 0)
}

/// The line count of a sound type in a set: the `Count` of the row `type_id` in `sst_<set>` (exe `0x6b5740`, hash
/// `0x1bd4c5a2`, read before anything plays: a count of 0 plays nothing). `None` when the table has no such row.
pub fn type_count(sst: &Table, type_id: i32) -> Option<i32> {
    sst.find_row("ID", &type_id.to_string())
        .map(|row| row.int("Count"))
}

/// The `ProbabilityModifier` of `ss_probabilitymodif.gda` (the exe's m2da `0x119`, column hash `0x29f4e2fb`) for a
/// sound type with `count` lines: the row whose `ID` is `count` (rows 0 to 5: 1.0, 0.2, 0.33, 0.5, 0.8, 1.0). A count
/// with no row leaves the exe's initial 1.0 (`0x6b5a49` to `0x6b5a5d`). Read with `0x6b5740`: the index is the sst count, not the
/// number of rows in the set table.
pub fn probability_modifier(table: &Table, count: i32) -> f32 {
    table
        .find_row("ID", &count.to_string())
        .map_or(1.0, |row| row.float("ProbabilityModifier"))
}

/// The talk string references a sound set entry number plays, in table order. `PlaySoundSet`
/// passes a sound TYPE id (1 to 99): the engine plays the rows `id * 100 + i` of the set's table
/// (verified 0x6b5740, which reads `sse_<set>` row `type * 100`), so a number below 100 means the
/// type's rows. Otherwise the rows with that ID if there are any, else the variants of the type
/// the number is in.
pub fn variants(entries: &[SetEntry], entry: i32) -> Vec<u32> {
    if (1..TYPE_RANGE).contains(&entry) {
        let base = entry * TYPE_RANGE;
        return entries
            .iter()
            .filter(|e| (base..base + TYPE_RANGE).contains(&e.id))
            .map(|e| e.str_ref)
            .collect();
    }
    let exact: Vec<u32> = entries
        .iter()
        .filter(|e| e.id == entry)
        .map(|e| e.str_ref)
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let base = entry.div_euclid(TYPE_RANGE) * TYPE_RANGE;
    entries
        .iter()
        .filter(|e| (base..base + TYPE_RANGE).contains(&e.id))
        .map(|e| e.str_ref)
        .collect()
}

/// The sample stems a talk string reference can name, for [`VOICE_SUFFIXES`]: `371802_m`, `371802_f`.
pub fn voice_stems(str_ref: u32) -> [String; 2] {
    voice_stems_for(str_ref, false)
}

/// Both candidate stems, the matching player gender first. The native dialogue request uses only
/// `_m` for a male player. A female player uses `_f` if that event exists, else `_m` (0x7f2b70).
pub fn voice_stems_for(str_ref: u32, female_player: bool) -> [String; 2] {
    let order = if female_player { [1, 0] } else { [0, 1] };
    order.map(|i| format!("{str_ref}{}", VOICE_SUFFIXES[i]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(rows: &[(i32, u32)]) -> Vec<SetEntry> {
        rows.iter()
            .map(|&(id, str_ref)| SetEntry { id, str_ref })
            .collect()
    }

    #[test]
    fn an_entry_number_with_a_row_plays_that_row() {
        let entries = set(&[(1800, 371802), (1801, 371803), (1600, 371807)]);
        assert_eq!(variants(&entries, 1801), vec![371803]);
    }

    #[test]
    fn a_type_base_plays_the_variants_of_its_range() {
        let entries = set(&[
            (1801, 371803),
            (1802, 371804),
            (1600, 371807),
            (6000, 371820),
        ]);
        assert_eq!(variants(&entries, 1800), vec![371803, 371804]);
        assert_eq!(variants(&entries, 6000), vec![371820]);
    }

    #[test]
    fn a_number_inside_a_range_plays_the_range() {
        let entries = set(&[(1800, 1), (1802, 2), (1900, 3)]);
        assert_eq!(variants(&entries, 1850), vec![1, 2]);
    }

    #[test]
    fn a_type_with_no_variants_plays_nothing() {
        let entries = set(&[(1800, 371802)]);
        assert!(variants(&entries, 1700).is_empty());
        assert!(variants(&[], 1800).is_empty());
    }

    #[test]
    fn a_type_id_plays_the_rows_of_its_range() {
        let entries = set(&[(1800, 371802), (1801, 371803), (1900, 5)]);
        assert_eq!(variants(&entries, 18), vec![371802, 371803]);
        assert_eq!(variants(&entries, 19), vec![5]);
        assert_eq!(variants(&entries, 1801), vec![371803]);
    }

    fn ascii(text: &str) -> Table {
        Table::parse(text.as_bytes()).expect("a 2DA")
    }

    /// Pass 782: the exe's `0x6b5740` multiplies the type's probability by the `ss_probabilitymodif` row of the sst line
    /// count (a lone line plays at a fifth of the type's chance), only for a type that sets the flag, and a count past the
    /// table's last row leaves the factor at 1.0.
    #[test]
    fn the_probability_modifier_is_the_row_of_the_line_count() {
        let modif =
            ascii("2DA V2.0\n\n ID ProbabilityModifier\n0 0 1.0\n1 1 0.2\n2 2 0.33\n3 5 1.0\n");
        assert_eq!(probability_modifier(&modif, 1), 0.2);
        assert_eq!(probability_modifier(&modif, 2), 0.33);
        assert_eq!(
            probability_modifier(&modif, 9),
            1.0,
            "no row: the initial 1.0"
        );
        let types = ascii("2DA V2.0\n\n ID BUseProbablityModifier\n0 1 1\n1 15 0\n");
        assert!(type_uses_modifier(&types, 1));
        assert!(!type_uses_modifier(&types, 15));
        assert!(type_uses_modifier(&types, 99), "the exe starts from 1");
        let sst = ascii("2DA V2.0\n\n ID Count\n0 58 0\n1 60 1\n");
        assert_eq!(type_count(&sst, 60), Some(1));
        assert_eq!(type_count(&sst, 58), Some(0));
        assert_eq!(type_count(&sst, 2), None);
    }

    #[test]
    fn a_female_player_tries_the_female_sample_first() {
        assert_eq!(
            voice_stems_for(5, true),
            ["5_f".to_string(), "5_m".to_string()]
        );
        assert_eq!(voice_stems_for(5, false), voice_stems(5));
    }

    #[test]
    fn voice_stems_use_both_suffixes() {
        assert_eq!(
            voice_stems(371802),
            ["371802_m".to_string(), "371802_f".to_string()]
        );
    }
}
