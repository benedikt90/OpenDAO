//! Localized strings and languages (src/aurora/locstring.cpp, language.h).

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Language {
    English,
    French,
    German,
    Italian,
    Spanish,
    Polish,
    Czech,
    Hungarian,
    Russian,
    Korean,
    ChineseTraditional,
    ChineseSimplified,
    Japanese,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Gender {
    Male = 0,
    Female = 1,
}

/// Gendered language ID as stored in LocStrings: `2 * id + gender`.
pub fn gendered_id(id: u32, gender: Gender) -> u32 {
    id * 2 + gender as u32
}

pub fn split_gendered_id(gid: u32) -> (u32, Gender) {
    (
        gid / 2,
        if gid.is_multiple_of(2) {
            Gender::Male
        } else {
            Gender::Female
        },
    )
}

pub const STRREF_INVALID: u32 = 0xFFFF_FFFF;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocString {
    /// Talk table reference, or `STRREF_INVALID`.
    pub str_ref: u32,
    /// (gendered language id, text)
    pub strings: Vec<(u32, String)>,
}

impl LocString {
    pub fn new() -> Self {
        LocString {
            str_ref: STRREF_INVALID,
            strings: Vec::new(),
        }
    }

    /// Text for a language, falling back to the other gender.
    pub fn get(&self, lang_id: u32, gender: Gender) -> Option<&str> {
        let find = |g: u32| self.strings.iter().find(|s| s.0 == g).map(|s| s.1.as_str());
        find(gendered_id(lang_id, gender)).or_else(|| {
            find(gendered_id(
                lang_id,
                if gender == Gender::Male {
                    Gender::Female
                } else {
                    Gender::Male
                },
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gender_fallback() {
        let mut l = LocString::new();
        l.strings
            .push((gendered_id(2, Gender::Female), "hallo".into()));
        assert_eq!(l.get(2, Gender::Male), Some("hallo"));
        assert_eq!(l.get(1, Gender::Male), None);
        assert_eq!(split_gendered_id(5), (2, Gender::Female));
    }
}
