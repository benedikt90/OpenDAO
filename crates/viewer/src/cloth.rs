//! Optional microfiber sheen for identifiable textiles in the installed materials.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::scene::{AlphaMode, Surface};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn compatible(surface: Surface) -> bool {
    matches!(
        surface,
        Surface::Opaque
            | Surface::Translucent
            | Surface::AuthoredAlpha {
                mode: AlphaMode::Mask | AlphaMode::Blend | AlphaMode::DepthBlend,
                glass: false,
                ..
            }
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Sheen {
    pub(crate) strength: f32,
    pub(crate) roughness: f32,
    pub(crate) skin_mask: Option<usize>,
}

impl Sheen {
    pub(crate) fn uniform(self) -> [f32; 4] {
        [
            self.strength,
            self.roughness.recip(),
            f32::from(self.skin_mask.is_some()),
            0.0,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Textile {
    Canvas,
    Pile,
    Garment,
    Brocade,
}

impl Textile {
    pub(crate) fn needs_skin_mask(self) -> bool {
        matches!(self, Self::Garment | Self::Brocade)
    }

    pub(crate) fn sheen(self, skin_mask: Option<usize>) -> Option<Sheen> {
        // Worn atlases include bare hands, necks and legs. Skip any atlas for
        // which the authored armour-skin alpha has not been loaded.
        if self.needs_skin_mask() && skin_mask.is_none() {
            return None;
        }
        let (strength, roughness) = match self {
            Self::Canvas => (0.26, 0.76),
            Self::Pile => (0.52, 0.55),
            Self::Garment => (0.31, 0.70),
            Self::Brocade => (0.44, 0.55),
        };
        Some(Sheen {
            strength,
            roughness,
            skin_mask,
        })
    }
}

/// Character and environment textures use different, fairly regular naming.
/// A prop class alone says nothing about its surface, and Cloth.mat also
/// animates hide, flesh and material placeholders.
pub(crate) fn classify(class: &str, name: &str, diffuse: &str) -> Option<Textile> {
    let name = name.to_ascii_lowercase();
    let diffuse = diffuse.to_ascii_lowercase();
    if class == "character.mat" {
        let mut parts = name.split('_');
        let prefix = parts.next()?;
        let category = parts.next()?;
        let pattern = parts.next()?;
        if !matches!(prefix, "pm" | "pf" | "pn")
            || !diffuse.starts_with(&format!("{prefix}_{category}_"))
        {
            return None;
        }
        return match category {
            "cth" if pattern.starts_with("nbl") => Some(Textile::Brocade),
            "cth" => Some(Textile::Garment),
            "rob" if !pattern.starts_with("mor") => Some(Textile::Brocade),
            _ => None,
        };
    }
    if !matches!(class, "static.mat" | "prop.mat" | "cloth.mat") {
        return None;
    }
    let matches_either = |patterns: &[&str]| {
        patterns
            .iter()
            .any(|p| name.contains(p) || diffuse.contains(p))
    };
    if matches_either(&["flesh", "leather", "furdoor", "dryingrack", "default_"]) {
        return None;
    }
    if matches_either(&[
        "tapestry",
        "carpet",
        "_redcarp",
        "_bluecarp",
        "dwfrug",
        "velvet",
    ]) {
        return Some(Textile::Pile);
    }
    if class == "cloth.mat"
        || matches_either(&["cloth", "canvas", "banner", "curtain", "_sackclth"])
    {
        return Some(Textile::Canvas);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_authored_textiles_from_other_surfaces_in_the_same_shader_classes() {
        for (class, name, diffuse, kind) in [
            (
                "static.mat",
                "FVE_Cloth",
                "fci_canvas2_d.dds",
                Textile::Canvas,
            ),
            (
                "prop.mat",
                "plc_redcarpet",
                "prp_redcarp_d.dds",
                Textile::Pile,
            ),
            (
                "cloth.mat",
                "largebanner",
                "newflags_diff.dds",
                Textile::Canvas,
            ),
            (
                "character.mat",
                "PF_CTH_COMA_L2",
                "pf_cth_coma_0dl2.dds",
                Textile::Garment,
            ),
            (
                "character.mat",
                "pm_rob_appa",
                "pm_rob_appa_0d.dds",
                Textile::Brocade,
            ),
        ] {
            assert_eq!(classify(class, name, diffuse), Some(kind), "{name}");
        }
        for (class, name, diffuse) in [
            (
                "cloth.mat",
                "plc_ds_flesh_banner_01",
                "p_ds_flesh_banner_01d.dds",
            ),
            ("cloth.mat", "prp_furdoor", "p_dryingrack_01d.dds"),
            ("cloth.mat", "default_clth01", "matdef_dn_diffuse.dds"),
            ("prop.mat", "plc_dwsign01", "prp_dwsign01d.dds"),
            ("character.mat", "pf_rob_mora", "pf_rob_mora_0d.dds"),
            ("character.mat", "pf_arm_hvya", "pf_arm_hvya_0d.dds"),
            ("character.mat", "hm_arm_nuda", "hm_arm_nuda_0d.dds"),
            ("face.mat", "pf_cth_coma", "pf_cth_coma_0d.dds"),
        ] {
            assert_eq!(classify(class, name, diffuse), None, "{name}");
        }
    }

    #[test]
    fn worn_fabric_needs_the_skin_mask() {
        assert!(Textile::Garment.sheen(None).is_none());
        assert_eq!(Textile::Garment.sheen(Some(11)).unwrap().uniform()[2], 1.0);
        assert_eq!(Textile::Canvas.sheen(None).unwrap().uniform()[2], 0.0);
    }
}
