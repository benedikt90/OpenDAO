//! Dragon Age II support: the game variant that the Dragon Age layer switches on where Dragon Age II
//! differs from Dragon Age: Origins.
//!
//! Most of the format and script layer is shared. This module holds what differs: the single-player
//! campaign's directory, file and UID ([`GameVariant::campaign_dir`] and friends), the RIM list of a
//! campaign node (three archives, not two), and the script routine table. Dragon Age II's routines
//! are numbered differently, so [`crate::script::host::DaHost::da2`] binds the Origins
//! implementations by NWScript name, where the signature matches.
//!
//! What is not covered: the creature model assembly (`Creature::createModelPrefix` and the
//! appearance overrides differ in Dragon Age II), the `_p` talk table patches, and the Dragon Age II
//! add-in layout. `src-rs/NOTES.md` section "Dragon Age II" lists the differences and their status.
//!
//! - [`routines`] reports which Dragon Age II routines the Origins implementations cover.
//! - [`install`] summarises a Dragon Age II install: resources, campaign and routine coverage.

pub mod install;
pub mod routines;

/// The game a Dragon Age install is, and so the layout, campaign and routine table to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GameVariant {
    /// Dragon Age: Origins. The default, and the game the rest of the layer was written for.
    #[default]
    Origins,
    /// Dragon Age II.
    Dragon2,
}

impl GameVariant {
    /// The game's name, as shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            GameVariant::Origins => "Dragon Age: Origins",
            GameVariant::Dragon2 => "Dragon Age II",
        }
    }

    /// The single-player campaign's directory, relative to the install root.
    pub fn campaign_dir(self) -> &'static str {
        match self {
            GameVariant::Origins => "modules/single player",
            GameVariant::Dragon2 => "modules/campaign_base",
        }
    }

    /// The file stem of the single-player campaign's CIF (`singleplayer.cif` in Origins).
    pub fn campaign_stem(self) -> &'static str {
        match self {
            GameVariant::Origins => "singleplayer",
            GameVariant::Dragon2 => "campaign_base",
        }
    }

    /// The UID of the single-player campaign. Origins names it "Single Player".
    pub fn campaign_uid(self) -> &'static str {
        match self {
            GameVariant::Origins => "Single Player",
            GameVariant::Dragon2 => "campaign_base",
        }
    }

    /// How many RIM files a campaign node lists: the environment, the area's RIM and, in Dragon
    /// Age II, the FXE. Origins has two.
    pub fn rim_list_len(self) -> usize {
        match self {
            GameVariant::Origins => 2,
            GameVariant::Dragon2 => 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_is_the_default() {
        assert_eq!(GameVariant::default(), GameVariant::Origins);
    }

    #[test]
    fn campaign_names_follow_the_game() {
        assert_eq!(GameVariant::Origins.campaign_dir(), "modules/single player");
        assert_eq!(GameVariant::Origins.campaign_stem(), "singleplayer");
        assert_eq!(GameVariant::Origins.campaign_uid(), "Single Player");
        assert_eq!(GameVariant::Origins.rim_list_len(), 2);

        assert_eq!(GameVariant::Dragon2.campaign_dir(), "modules/campaign_base");
        assert_eq!(GameVariant::Dragon2.campaign_stem(), "campaign_base");
        assert_eq!(GameVariant::Dragon2.campaign_uid(), "campaign_base");
        assert_eq!(GameVariant::Dragon2.rim_list_len(), 3);
    }
}
