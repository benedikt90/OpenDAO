//! Directional highlight profiles for shipped metalwork with identifiable UV orientation.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::scene::{Draw, Scene, Surface};

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

/// XY is the wide lobe axis in the texture's tangent frame, Z its anisotropy, and W the
/// reflectance floor for a mixed atlas. A zero floor means the whole texture is metal.
pub(crate) fn settings(scene: &Scene, draw: &Draw) -> [f32; 4] {
    if !ENABLED.load(Ordering::Relaxed)
        || !matches!(draw.surface, Surface::Opaque)
        || draw.cutout
        || !(draw.lit || draw.lightmap.is_some())
    {
        return [0.0; 4];
    }
    let Some((diffuse, specular)) = scene
        .textures
        .get(draw.diffuse)
        .zip(draw.specular.and_then(|id| scene.textures.get(id)))
    else {
        return [0.0; 4];
    };
    profile(&diffuse.name, &specular.name)
}

fn paired_stem(name: &str, channel: char) -> Option<&str> {
    // Equipment variants append the dye or item material to the source texture name.
    let name = name.split_once('*').map_or(name, |(source, _)| source);
    let name = name.strip_suffix(".dds").unwrap_or(name);
    let name = name
        .strip_suffix("l2")
        .or_else(|| name.strip_suffix("l3"))
        .unwrap_or(name);
    name.strip_suffix(channel)
}

fn profile(diffuse: &str, specular: &str) -> [f32; 4] {
    let diffuse = diffuse.to_ascii_lowercase();
    let specular = specular.to_ascii_lowercase();
    let Some(stem) = paired_stem(&diffuse, 'd') else {
        return [0.0; 4];
    };
    if paired_stem(&specular, 's') != Some(stem) {
        // In particular, a default or missing specular mask is no evidence of metal.
        return [0.0; 4];
    }

    // The blade atlas long axes were checked against the game's diffuse and specular maps.
    // Most run along V. LS02 is diagonal, while GS01 and DG01 are laid out along U.
    // Axes encode the cross-grain roughness, perpendicular to machining strokes.
    match stem {
        "w_lsw_ls02a_0" => [1.0, 1.0, 0.62, 0.29],
        "w_gsw_gs01a_0" | "w_dgr_dg01a_0" => [0.0, 1.0, 0.62, 0.27],
        "w_dgr_dg03a_0" => [1.0, -0.25, 0.48, 0.24],
        "w_lsw_ls01a_0" | "w_lsw_ls03a_0" | "w_lsw_ls04a_0" | "w_lsw_ls05a_0" | "w_lsw_ls06a_0"
        | "w_gsw_gs02a_0" | "w_gsw_gs03a_0" | "w_gsw_gs04a_0" | "w_gsw_gs05a_0"
        | "w_gsw_gs06a_0" | "w_dgr_dg02a_0" | "w_dgr_dg04a_0" | "w_dgr_dg05a_0"
        | "w_dgr_dg06a_0" => [1.0, 0.0, 0.62, 0.25],
        "w_axe_ax01a_0" | "w_axe_ax02a_0" | "w_axe_ax03a_0" | "w_axe_ax04a_0" | "w_axe_ax05a_0"
        | "w_axe_ax06a_0" | "w_gax_ga01a_0" | "w_gax_ga02a_0" | "w_gax_ga03a_0"
        | "w_gax_ga04a_0" | "w_gax_ga05a_0" | "w_gax_ga06a_0" => [1.0, 0.0, 0.36, 0.30],
        // These two plate atlases carry steel, straps and cloth on the same mesh.
        // Their duller authored masks need a lower threshold than weapons.
        "pf_arm_hvya_0" | "pm_arm_hvya_0" | "pf_arm_hvyb_0" | "pm_arm_hvyb_0" => {
            [1.0, 0.0, 0.27, 0.18]
        }
        "prp_ironblack_" => [0.0, 1.0, 0.30, 0.0],
        "p_chest_iron_01" => [0.0, 1.0, 0.24, 0.16],
        _ => [0.0; 4],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matched_metal_atlases_use_their_uv_axis_at_every_lod() {
        let u = profile("W_LSW_LS01A_0D.dds", "w_lsw_ls01a_0s");
        assert_eq!(&u[..2], &[1.0, 0.0]);
        let diagonal = profile("w_lsw_ls02a_0d", "w_lsw_ls02a_0s");
        assert_eq!(&diagonal[..2], &[1.0, 1.0]);
        let v = profile("w_gsw_gs01a_0d", "w_gsw_gs01a_0s");
        assert_eq!(&v[..2], &[0.0, 1.0]);
        assert_eq!(
            profile("pm_arm_hvya_0dl3", "pm_arm_hvya_0sl3"),
            profile("pm_arm_hvya_0d", "pm_arm_hvya_0s")
        );
        assert_eq!(
            profile("pm_arm_hvya_0d*steel", "pm_arm_hvya_0s*steel"),
            profile("pm_arm_hvya_0d", "pm_arm_hvya_0s")
        );
        assert!(profile("prp_ironblack_d", "prp_ironblack_s")[2] > 0.0);
    }

    #[test]
    fn falls_back_for_unknown_materials_and_unpaired_masks() {
        for (diffuse, specular) in [
            ("w_dgr_dg02a_0d", "default_specularmask"),
            ("w_dgr_dg02a_0d", "w_dgr_dg01a_0s"),
            ("w_lbw_lb01a_0d", "w_lbw_lb01a_0s"),
            ("pm_arm_lgta_0d", "pm_arm_lgta_0s"),
            ("pf_cth_coma_0d", "pf_cth_coma_0s"),
            ("plc_ironbark1_d", "plc_ironbark1_s"),
        ] {
            assert_eq!(profile(diffuse, specular), [0.0; 4]);
        }
    }
}
