//! The sky: the constants of the engine's physical sky and a CPU mirror of its pixel shader.
//!
//! `sky.psh` (`shaders.erf`, disassembled with `scripts/shader_ref/sm3.py`) is a Rayleigh and Mie scattering
//! sky. Its constants are not in the install: `FUN_0055bfa0` of `DAOrigins.exe` (0x55bfa0) derives
//! them from the area's `AtmoData` (ARL label 22500) and the sibling struct 22600, which the loader
//! `FUN_005d00b0` (0x5d00b0) reads into the sky object (`NOTES.md`, "Pass 253"). [`SkyParams::new`]
//! is that derivation; [`sky_colour`] is the pixel shader, instruction by instruction, with the
//! engine's polynomial `acos`. `shader.wgsl` has the same formula (`sky`, `clouds`), and a GPU test
//! compares it with this function.
//!
//! The object's fields, named by their hex index in the engine (`param_1[i]`):
//!
//! | idx | label | meaning | default |
//! |---|---|---|---|
//! | 0..2 | 22529 | fog colour | 1 |
//! | 3 | 22530 | fog intensity | 0 |
//! | 4 | 22531 | fog cap | 1 |
//! | 5 | 22532 | horizon haze angle in degrees | 0 |
//! | 7, 8, 9 | 22533..22535 | (fog blend and the like) | 0, 1, 0.2 |
//! | 0xa..0xc | 22519 | sun colour | 1 |
//! | 0xd | 22520 | sun intensity | 2 |
//! | 0xe | 22521 | turbidity | 1 |
//! | 0xf | 22522 | `c0.z`, unused by the shaders | 1 |
//! | 0x10 | 22523 | Mie scale | 1 |
//! | 0x11 | 22524 | Rayleigh scale | 1 |
//! | 0x12 | 22526 | `c0.w`, unused by the shaders | 1 |
//! | 0x13 | 22528 | `c9.y`, unused by the sky shaders | 1 |
//! | 0x14 | none | the Mie asymmetry g (nothing in the exe loads it) | -0.5 |
//! | 0x15..0x19 | 22620..22624 | `mml_vCloudParams` (threshold, base, height, tiling A, tiling B) | 1, 0.2, -120, 2, 2 |
//! | 0x1a..0x1c | 22625 | cloud tint | 1 |
//! | 0x1d | 22700 | size of the sun or moon disc | 10 |
//! | 0x1e | 22701 | brightness of the disc: `c4.x` of `sky.psh` | 0 |
//! | 0x20 | 22702 | `c4.y`, unused by the shaders | 0 |
//!
//! `mml_vSkyParams` is nine vec4 in memory: `c0` to `c3` (+0x90 to +0xc0 of the object), `c4` =
//! (22701, 22702, 22533^2, 1 - 22534) (+0x110), and the disc's matrix (+0x120, four vec4, which is `c5`
//! to `c8` of `sky.vsh`). `FUN_00538fa0` copies them to the render state.

use glam::{Vec3, Vec4};

/// The Rayleigh coefficients at 680, 550 and 450 nm (`FUN_0055bfa0`, floats at 0xaf91c8, c4, c0).
const RAYLEIGH: [f32; 3] = [6.95e-6, 1.18e-5, 2.44e-5];
/// 1 / wavelength in metres at 650, 570 and 475 nm (doubles at 0xaf9198, 0xaf9190, 0xaf9188).
const INV_WAVELENGTH: [f64; 3] = [1_538_461.5, 1_754_386.0, 2_105_263.25];
/// The Junge constant of the Mie coefficient (float at 0xaf9184).
const MIE_K: f32 = 0.67;
/// The shaders' `log2(e)` (`c16.w` of `sky.psh`): five digits, not `LOG2_E`, which the bytecode does not use.
#[allow(clippy::approx_constant)]
const LOG2_E_5: f32 = 1.4427;
/// `2 / pi` to five digits (`c19.x` of `sky.psh`, the haze test), not `FRAC_2_PI`.
#[allow(clippy::approx_constant)]
const TWO_OVER_PI_5: f32 = 0.63662;

/// The fields of the sky object (see the module table). `Default` is the engine's constructor
/// (`FUN_0055c910`), which an area with no `AtmoData` keeps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyInputs {
    pub fog_color: [f32; 3],
    pub fog_intensity: f32,
    pub fog_cap: f32,
    pub haze_degrees: f32,
    pub fog_blend: f32,
    pub sun_color: [f32; 3],
    pub sun_intensity: f32,
    pub turbidity: f32,
    pub p0f: f32,
    pub mie_scale: f32,
    pub rayleigh_scale: f32,
    pub p12: f32,
    pub p13: f32,
    pub mie_g: f32,
    /// `mml_vCloudParams[0]`: 22620 to 22623 (threshold, base, height, tiling A).
    pub cloud: [f32; 4],
    /// 22624: the second texture's tiling.
    pub cloud_tiling_b: f32,
    /// 22625: the cloud tint.
    pub cloud_tint: [f32; 3],
    /// 22700: the size of the sun or moon disc.
    pub body_size: f32,
    /// 22701: the brightness of the disc (`c4.x` of `sky.psh`).
    pub body_intensity: f32,
    /// 22702 (`c4.y`), and 22533 and 22534 (`c4.z` is the first squared, `c4.w` is one minus the second).
    pub p20: f32,
    pub p7: f32,
    pub p8: f32,
}

impl Default for SkyInputs {
    fn default() -> Self {
        SkyInputs {
            fog_color: [1.0; 3],
            fog_intensity: 0.0,
            fog_cap: 1.0,
            haze_degrees: 0.0,
            fog_blend: 0.2,
            sun_color: [1.0; 3],
            sun_intensity: 2.0,
            turbidity: 1.0,
            p0f: 1.0,
            mie_scale: 1.0,
            rayleigh_scale: 1.0,
            p12: 1.0,
            p13: 1.0,
            mie_g: -0.5,
            cloud: [1.0, 0.2, -120.0, 2.0],
            cloud_tiling_b: 2.0,
            cloud_tint: [1.0; 3],
            body_size: 10.0,
            body_intensity: 0.0,
            p20: 0.0,
            p7: 0.0,
            p8: 1.0,
        }
    }
}

/// One `SetAtmosphere` or `SetAtmosphereRGB` call of a script: it writes a field of the area's sky object (`COMMAND_SETATMOSPHERE`
/// `0x664a10`, `COMMAND_SETATMOSPHERE_RGB` `0x664d60`: a switch on the kind that stores the float, or the three, at an offset of the
/// object and sets its dirty byte at +0x1a4; verified in the decompile). `ResetAtmosphere` (`0x664e80`) reloads the area's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AtmoEdit {
    Value { kind: i32, amount: f32 },
    Rgb { kind: i32, rgb: [f32; 3] },
}

impl SkyInputs {
    /// Write the field an edit names. The kinds are the switch of the handlers, read by the offset each writes (the object's
    /// offset minus 0x120 is the index of the module table): scalar kinds 0 to 2 sun colour, 3 sun intensity, 4 turbidity, 5
    /// (0x15c), 6 Mie scale, 7 Rayleigh scale, 9 (0x168), 10 the Mie asymmetry, 0xb to 0xd the cloud tint, 0xe to 0x11 the cloud
    /// parameters, 0x12 the second tiling, 0x16 (0x16c), 0x18 fog intensity, 0x19 fog cap, 0x1a haze angle, 0x1b disc size, 0x1c
    /// disc brightness; colour kinds 0x14 sun colour, 0x15 cloud tint, 0x17 fog colour. Kind 8, 0x13 to 0x15 scalar, 0x1d and any
    /// other: the handler stores nothing in a field this model has (0x1d writes +0x19c) or fails (8, 0x13, 0x1e up). Returns
    /// whether a field was written.
    pub fn apply(&mut self, edit: AtmoEdit) -> bool {
        match edit {
            AtmoEdit::Value { kind, amount: v } => {
                match kind {
                    0..=2 => self.sun_color[kind as usize] = v,
                    3 => self.sun_intensity = v,
                    4 => self.turbidity = v,
                    5 => self.p0f = v,
                    6 => self.mie_scale = v,
                    7 => self.rayleigh_scale = v,
                    9 => self.p12 = v,
                    10 => self.mie_g = v,
                    11..=13 => self.cloud_tint[(kind - 11) as usize] = v,
                    14..=17 => self.cloud[(kind - 14) as usize] = v,
                    18 => self.cloud_tiling_b = v,
                    22 => self.p13 = v,
                    24 => self.fog_intensity = v,
                    25 => self.fog_cap = v,
                    26 => self.haze_degrees = v,
                    27 => self.body_size = v,
                    28 => self.body_intensity = v,
                    _ => return false,
                }
                true
            }
            AtmoEdit::Rgb { kind, rgb } => {
                match kind {
                    0x14 => self.sun_color = rgb,
                    0x15 => self.cloud_tint = rgb,
                    0x17 => self.fog_color = rgb,
                    _ => return false,
                }
                true
            }
        }
    }
}

/// The constants of the sky and cloud shaders, as the engine hands them over.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyParams {
    /// `mml_vSkyParams` c0 to c4 of `sky.psh`. c0: (g^2 + 1, 2 g, ., .). c1: the extinction
    /// (Rayleigh + Mie) in xyz and the sun colour times its intensity, red, in w. c2: the Mie
    /// phase factor `beta_m (1 - g^2) / 4 pi`, with green in w. c3: the Rayleigh factor
    /// `3 beta_r / 16 pi`, with blue in w. c4: (22701, 22702, 22533^2, 1 - 22534), whose x scales
    /// the disc.
    pub c: [[f32; 4]; 5],
    /// `mml_vFogParams`: (fog colour, density^2) and (1 - cap, ., haze angle in radians, .).
    pub fog: [[f32; 4]; 2],
    /// `mml_vCloudParams`: (22620..22623) and (22625, 22624). The tilings are `w` of each.
    pub cloud: [[f32; 4]; 2],
    /// The unit direction to the sun.
    pub to_sun: Vec3,
    /// The disc's axes (`FUN_0055bfa0`, the matrix at +0x48): right is `normalize(up x to_sun)`,
    /// up is `to_sun x right`.
    pub right: Vec3,
    pub up: Vec3,
    /// 22700: the size of the disc in model units of the dome.
    pub body_size: f32,
}

impl Default for SkyParams {
    fn default() -> Self {
        SkyParams::new(&SkyInputs::default(), Vec3::Z, 1.0)
    }
}

impl SkyParams {
    /// The engine's derivation (`FUN_0055bfa0`) from the fields, the unit direction to the sun and the
    /// camera factor `t` of the fog density (1 here, see `NOTES.md`).
    pub fn new(i: &SkyInputs, to_sun: Vec3, t: f32) -> SkyParams {
        let pi = std::f64::consts::PI;
        // Mie: 4 pi^3 * 0.434 * c(T) with c = (0.6544 T - 0.651) 1e-16, times (1/lambda)^2 and the
        // Junge constant, per channel (doubles in the exe, rounded to float at the stores).
        let mie_c = (f64::from(i.turbidity) * 6.544 - 6.51) * 1e-17;
        let mie_c = f64::from(mie_c as f32) * 0.434 * 4.0;
        let mie_c = (mie_c * f64::from((pi * pi * pi) as f32)) as f32;
        let mut beta_m = [0.0f32; 3];
        let mut beta_r = [0.0f32; 3];
        for k in 0..3 {
            let a = (INV_WAVELENGTH[k] * INV_WAVELENGTH[k]) as f32;
            beta_m[k] = a * MIE_K * mie_c * i.mie_scale;
            beta_r[k] = RAYLEIGH[k] * i.rayleigh_scale;
        }
        let g = i.mie_g;
        let sixteen_pi = 50.265_484_f32;
        let four_pi = 12.566_371_f32;
        let sun = [
            i.sun_color[0] * i.sun_intensity,
            i.sun_color[1] * i.sun_intensity,
            i.sun_color[2] * i.sun_intensity,
        ];
        let mut c = [[0.0f32; 4]; 5];
        c[0] = [g * g + 1.0, 2.0 * g, i.p0f, i.p12];
        for k in 0..3 {
            c[1][k] = beta_r[k] + beta_m[k];
            c[2][k] = beta_m[k] * (1.0 - g * g) / four_pi;
            c[3][k] = beta_r[k] * 3.0 / sixteen_pi;
        }
        c[1][3] = sun[0];
        c[2][3] = sun[1];
        c[3][3] = sun[2];
        c[4] = [i.body_intensity, i.p20, i.p7 * i.p7, 1.0 - i.p8];
        let density = i.fog_intensity * (i.fog_blend + t * (1.0 - i.fog_blend));
        // The angle is a double constant (pi / 180) times the float field.
        let haze = (f64::from(i.haze_degrees) * 0.017_453_279_346_227_646) as f32;
        let fog = [
            [
                i.fog_color[0],
                i.fog_color[1],
                i.fog_color[2],
                density * density,
            ],
            [1.0 - i.fog_cap, i.p13, haze, 1.0],
        ];
        let cloud = [
            i.cloud,
            [
                i.cloud_tint[0],
                i.cloud_tint[1],
                i.cloud_tint[2],
                i.cloud_tiling_b,
            ],
        ];
        // up x to_sun, or the x axis where they are parallel (`FUN_00451a30`'s fallback).
        let to_sun = to_sun.normalize_or_zero();
        let side = Vec3::Z.cross(to_sun);
        let right = if side.length_squared() < 1e-12 {
            Vec3::X
        } else {
            side.normalize()
        };
        let up = to_sun.cross(right).normalize_or_zero();
        SkyParams {
            c,
            fog,
            cloud,
            to_sun,
            right,
            up,
            body_size: i.body_size,
        }
    }
}

/// The engine's `acos` (`sky.psh`): a four-term polynomial in `|x|` with the sign folded in.
fn acos_poly(x: f32) -> f32 {
    let a = x.abs();
    let r = ((-0.018_729_3 * a + 0.074_261) * a - 0.212_114) * a + 1.570_73;
    let r = r * (1.0 - a).max(0.0).sqrt();
    if x < 0.0 {
        std::f32::consts::PI - r
    } else {
        r
    }
}

/// `sky.psh`: the colour of the sky in the direction `dir` (a unit vector in the dome's model
/// space, Z up) with the sun disc's texel `body` (premultiplied by its alpha in the shader). The
/// result is clamped to 0..1 as `mad_sat oC0.xyz` does.
pub fn sky_colour(p: &SkyParams, dir: Vec3, body: Vec4) -> Vec3 {
    let (c0, c1, c2, c3, c4) = (p.c[0], p.c[1], p.c[2], p.c[3], p.c[4]);
    let ext = Vec3::new(c1[0], c1[1], c1[2]);
    let sun = Vec3::new(c1[3], c2[3], c3[3]);
    // The elevation term: cos(2 atan(tan^4 e)), which the shader folds into the air mass.
    let rho2 = (dir.x * dir.x + dir.y * dir.y).max(1e-30);
    let t = dir.z * dir.z / rho2;
    let theta = t.atan();
    let c = (2.0 * theta).cos();
    let cos_g = p.to_sun.dot(dir);
    let g = acos_poly(cos_g);
    let g2 = g * g;
    let glow = 1.0 - 25.0 * g2 / (25.0 * g2 + 1.0);
    let mass = (c * 0.09 + glow + 0.39) * 170_000.0;
    let mass2 = mass * mass;
    // 1 - exp(-(mass beta)^2), as exp2(x 1.4427).
    let f = Vec3::new(
        1.0 - (-mass2 * ext.x * ext.x * LOG2_E_5).exp2(),
        1.0 - (-mass2 * ext.y * ext.y * LOG2_E_5).exp2(),
        1.0 - (-mass2 * ext.z * ext.z * LOG2_E_5).exp2(),
    );
    let cs = cos_g.clamp(0.0, 1.0);
    let den = (c0[0] - c0[1] * cs).max(0.0).powf(1.5);
    let mie = Vec3::new(c2[0], c2[1], c2[2]) / den;
    let ray = Vec3::new(c3[0], c3[1], c3[2]) * (cs * cs * 0.5 + 2.0);
    let scatter = (ray + mie) / ext * sun;
    let lit = f * scatter;
    let (fog, cap_term, haze) = (
        Vec3::new(p.fog[0][0], p.fog[0][1], p.fog[0][2]),
        p.fog[1][0],
        p.fog[1][2],
    );
    let col = if haze * -TWO_OVER_PI_5 + 0.001 >= 0.0 {
        lit
    } else {
        let z3 = dir.z * dir.z * dir.z;
        let h = (-z3 / (haze * 0.063_662) * LOG2_E_5).exp2().clamp(0.0, 1.0);
        lit + h * (1.0 - cap_term) * (fog - lit)
    };
    (body.truncate() * body.w * c4[0] + col).clamp(Vec3::ZERO, Vec3::ONE)
}

/// `clouds.psh`: the colour and alpha of the cloud layer at the dome-space position `local`, with the
/// red channels of the three textures (`tex`: the two cloud layers at their scrolled coordinates and
/// the noise). The scattering is the sky's, taken towards the cloud's own direction pushed down by
/// `c7.z^2` times the density, the extinction runs over that vector's length, and the colour fades
/// to the fog towards the horizon.
pub fn cloud_colour(p: &SkyParams, local: Vec3, tex: [f32; 3]) -> Vec4 {
    let (c0, c1, c2, c3) = (p.c[0], p.c[1], p.c[2], p.c[3]);
    let (c7, c8) = (p.cloud[0], p.cloud[1]);
    let low = ((local.z / local.length().max(1e-6) - 0.3) * -3.333_33).clamp(0.0, 1.0);
    let density = (tex[0] + tex[1] + tex[2] - c7[0] - 0.5 * low).max(0.0);
    let base = (c7[1] + low * (1.2 - c7[1])).max(1e-6);
    let alpha = 1.0 - base.powf(density);
    let q = Vec3::new(local.x, local.y, local.z - c7[2] * c7[2] * density);
    let len2 = q.length_squared();
    let dir = q / len2.max(1e-12).sqrt();
    let cos_g = p.to_sun.dot(dir);
    let den = (c0[0] - c0[1] * cos_g).max(1e-6).powf(1.5);
    let mie = Vec3::new(c2[0], c2[1], c2[2]) / den;
    let ray = Vec3::new(c3[0], c3[1], c3[2]) * (cos_g * cos_g * 0.5 + 2.0);
    let ext = Vec3::new(c1[0], c1[1], c1[2]);
    let scatter = (ray + mie) / ext * Vec3::new(c1[3], c2[3], c3[3]);
    let fext = Vec3::new(
        (-len2 * ext.x * ext.x * LOG2_E_5).exp2(),
        (-len2 * ext.y * ext.y * LOG2_E_5).exp2(),
        (-len2 * ext.z * ext.z * LOG2_E_5).exp2(),
    );
    let lit = scatter + (Vec3::ONE - scatter) * fext;
    let fog = Vec3::new(p.fog[0][0], p.fog[0][1], p.fog[0][2]);
    let elevation = (local.z * local.z / (local.x * local.x + local.y * local.y).max(1e-30)).atan();
    let w = (elevation / p.fog[1][2].max(1e-6)).clamp(0.0, 1.0);
    let smooth = w * w * (3.0 - 2.0 * w);
    let tint = Vec3::new(c8[0], c8[1], c8[2]);
    let colour = fog + smooth.max(p.fog[1][0]) * (lit * tint - fog);
    colour.extend(alpha)
}

/// The brc000d atmosphere, for the tests here and in `gpu.rs`.
#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) fn brc000d() -> super::SkyParams {
        super::tests::brc000d().0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script's `SetAtmosphere` calls reach the draw: the fog fields they touch follow, the sky constants are derived again,
    /// and no calls leave the lighting as it was.
    #[test]
    fn lighting_takes_the_scripts_atmosphere_edits() {
        let inputs = SkyInputs::default();
        let base = crate::scene::Lighting {
            fog_density: 0.01,
            fog_cap: 0.5,
            sky: SkyParams::new(&inputs, Vec3::Z, 1.0),
            sky_inputs: Some((inputs, Vec3::Z)),
            ..Default::default()
        };
        assert_eq!(base.with_atmosphere(&[]), base);
        let edited = base.with_atmosphere(&[
            AtmoEdit::Value {
                kind: 24,
                amount: 0.2,
            },
            AtmoEdit::Rgb {
                kind: 0x17,
                rgb: [0.4, 0.5, 0.6],
            },
            AtmoEdit::Value {
                kind: 3,
                amount: 0.5,
            },
        ]);
        assert_eq!(edited.fog_density, 0.2);
        assert_eq!(edited.fog_color, Vec3::new(0.4, 0.5, 0.6));
        assert_eq!(edited.fog_cap, 0.5, "untouched");
        assert_ne!(
            edited.sky, base.sky,
            "the sky constants follow the sun intensity"
        );
    }

    #[test]
    fn atmosphere_edits_write_the_fields_the_handlers_name() {
        let mut i = SkyInputs::default();
        assert!(i.apply(AtmoEdit::Value {
            kind: 24,
            amount: 0.05
        }));
        assert!(i.apply(AtmoEdit::Value {
            kind: 1,
            amount: 0.25
        }));
        assert!(i.apply(AtmoEdit::Rgb {
            kind: 0x17,
            rgb: [0.1, 0.2, 0.3]
        }));
        assert!(
            !i.apply(AtmoEdit::Value {
                kind: 8,
                amount: 9.0
            }),
            "kind 8 has no case"
        );
        assert_eq!(i.fog_intensity, 0.05);
        assert_eq!(i.sun_color, [1.0, 0.25, 1.0]);
        assert_eq!(i.fog_color, [0.1, 0.2, 0.3]);
    }

    /// Pass 797: the three Awakening scripts that call `SetAtmosphere` (`vgk100ar_exterior`, `vgk400ar_siege_ext_a`,
    /// `rxa230ar_shore_salvage`: 68 sites, one preset writer) use the scalar kinds below and the colour kinds 20, 21, 23,
    /// disassembled from the install. Every one lands in a field.
    #[test]
    fn every_kind_the_awakening_scripts_use_writes_a_field() {
        let mut i = SkyInputs::default();
        for kind in [3, 4, 5, 6, 7, 9, 14, 15, 16, 17, 18, 22, 24, 25, 26, 27, 28] {
            assert!(
                i.apply(AtmoEdit::Value { kind, amount: 0.5 }),
                "kind {kind}"
            );
        }
        for kind in [20, 21, 23] {
            assert!(
                i.apply(AtmoEdit::Rgb {
                    kind,
                    rgb: [0.1; 3]
                }),
                "rgb {kind}"
            );
        }
    }

    /// brc000d (the Dalish camp): the AtmoData of the ARL and the sibling struct 22600.
    pub(super) fn brc000d() -> (SkyParams, SkyInputs) {
        let inputs = SkyInputs {
            fog_color: [0.83, 0.7, 0.33],
            fog_intensity: 0.01,
            fog_cap: 0.6,
            haze_degrees: 30.2,
            fog_blend: 0.8,
            sun_color: [0.82, 0.37, 0.18],
            sun_intensity: 17.7828,
            turbidity: 1.049712,
            p0f: 0.0,
            mie_scale: 0.014388,
            rayleigh_scale: 0.669885,
            p12: 1.02,
            p13: 0.02,
            cloud: [0.5166, 0.579162, -1.0, 1.3],
            cloud_tiling_b: 3.15,
            cloud_tint: [1.0, 0.93, 0.73],
            body_size: 7.0,
            body_intensity: 1.0,
            p7: 0.01,
            p8: 0.6,
            ..SkyInputs::default()
        };
        // ARL field 3150 is the direction the light travels.
        let travel = Vec3::new(-0.625_546_04, 0.258_595_2, -0.736_084_76);
        (SkyParams::new(&inputs, -travel, 1.0), inputs)
    }

    #[test]
    fn the_constants_follow_fun_0055bfa0() {
        let (p, _) = brc000d();
        // Hand computation: beta_r = (6.95e-6, 1.18e-5, 2.44e-5) * 0.669885, and the Mie
        // coefficient 4 pi^3 0.434 (6.544 T - 6.51) 1e-17 / lambda^2 * 0.67 * 0.014388.
        let beta_r = [4.655_70e-6_f32, 7.904_64e-6, 1.634_52e-5];
        let mie = 31.006_277_f64 * 0.434 * 4.0 * (6.544 * 1.049712 - 6.51) * 1e-17;
        let beta_m: Vec<f32> = INV_WAVELENGTH
            .iter()
            .map(|w| (w * w * 0.67 * mie * 0.014388) as f32)
            .collect();
        for k in 0..3 {
            let want = beta_r[k] + beta_m[k];
            assert!(
                (p.c[1][k] / want - 1.0).abs() < 2e-4,
                "extinction {k}: {} against {want}",
                p.c[1][k]
            );
        }
        assert_eq!(p.c[0][0], 1.25);
        assert_eq!(p.c[0][1], -1.0);
        assert!((p.c[1][3] - 0.82 * 17.7828).abs() < 1e-3);
        assert!((p.c[2][3] - 0.37 * 17.7828).abs() < 1e-3);
        assert!((p.c[3][3] - 0.18 * 17.7828).abs() < 1e-3);
        // Rayleigh phase factor 3 beta_r / 16 pi.
        assert!((p.c[3][0] / (beta_r[0] * 3.0 / 50.265_484) - 1.0).abs() < 1e-5);
        // Mie phase factor beta_m (1 - g^2) / 4 pi with g = -0.5.
        assert!((p.c[2][1] / (beta_m[1] * 0.75 / 12.566_371) - 1.0).abs() < 1e-5);
        assert!((p.fog[1][0] - 0.4).abs() < 1e-6);
        assert!((p.fog[1][2] - 30.2_f32.to_radians()).abs() < 1e-5);
        assert_eq!(p.cloud[0], [0.5166, 0.579162, -1.0, 1.3]);
        for (got, want) in p.c[4].iter().zip([1.0, 0.0, 0.01 * 0.01, 0.4]) {
            assert!((got - want).abs() < 1e-6, "c4: {:?}", p.c[4]);
        }
        // The disc's axes: right is horizontal, up completes the frame.
        assert!(p.right.z.abs() < 1e-6);
        assert!(p.right.dot(p.up).abs() < 1e-5 && p.up.dot(p.to_sun).abs() < 1e-5);
        assert!((p.right.cross(p.up) - p.to_sun).length() < 1e-5);
    }

    /// The shader's value at the zenith and at 18 degrees of elevation towards the sun's side, for
    /// brc000d, as the ps_3_0 bytecode of `sky.psh` gives it when interpreted instruction by
    /// instruction (`scripts/shader_ref/sm3run.py` with `skyref.py`, the same constants). Taken at three
    /// directions with the sun disc off.
    #[test]
    fn the_pixel_formula_matches_the_interpreted_bytecode() {
        let (p, _) = brc000d();
        let dir = |az: f32, el: f32| {
            let (az, el) = (az.to_radians(), el.to_radians());
            Vec3::new(el.cos() * az.cos(), el.cos() * az.sin(), el.sin())
        };
        let got = |d: Vec3| sky_colour(&p, d, Vec4::ZERO) * 255.0;
        // (azimuth, elevation, the interpreter's 8-bit colour)
        let cases = [
            (0.0, 0.0, [184.0, 152.0, 81.0]),
            (90.0, 18.0, [153.0, 125.0, 78.0]),
            (270.0, 89.0, [82.0, 76.0, 72.0]),
        ];
        for (az, el, want) in cases {
            let c = got(dir(az, el));
            for k in 0..3 {
                assert!(
                    (c[k] - want[k]).abs() < 1.5,
                    "az {az} el {el}: {c:?} against {want:?}"
                );
            }
        }
    }

    /// The cloud shader's value for three positions, as `clouds.psh` gives it when interpreted
    /// (`scripts/shader_ref/cloudref.py`, the same constants and texel values).
    #[test]
    fn the_cloud_formula_matches_the_interpreted_bytecode() {
        let (p, _) = brc000d();
        let cases = [
            (
                Vec3::new(10.0, 5.0, 12.0),
                [0.4, 0.3, 0.2],
                [1.0, 0.93, 0.73, 0.18893],
            ),
            (
                Vec3::new(-20.0, 8.0, 3.0),
                [0.6, 0.5, 0.5],
                [0.898, 0.792, 0.49, 0.07008],
            ),
            (
                Vec3::new(3.0, -15.0, 20.0),
                [0.9, 0.8, 0.7],
                [1.0, 0.93, 0.73, 0.64252],
            ),
        ];
        for (local, tex, want) in cases {
            let got = cloud_colour(&p, local, tex);
            for k in 0..4 {
                assert!(
                    (got[k] - want[k]).abs() < 2e-3,
                    "{local:?}: {got:?} against {want:?}"
                );
            }
        }
    }

    #[test]
    fn the_polynomial_acos_is_the_engines() {
        for x in [-1.0f32, -0.7, -0.2, 0.0, 0.3, 0.9, 1.0] {
            assert!((acos_poly(x) - x.acos()).abs() < 1e-4, "acos {x}");
        }
    }

    #[test]
    fn an_area_with_no_haze_angle_keeps_the_unfogged_sky() {
        let mut inputs = SkyInputs {
            haze_degrees: 0.0,
            fog_color: [0.5, 0.0, 0.0],
            ..SkyInputs::default()
        };
        let p = SkyParams::new(&inputs, Vec3::new(0.0, 0.6, 0.8), 1.0);
        let a = sky_colour(&p, Vec3::new(1.0, 0.0, 0.0), Vec4::ZERO);
        inputs.fog_color = [0.0, 0.5, 0.0];
        let q = SkyParams::new(&inputs, Vec3::new(0.0, 0.6, 0.8), 1.0);
        let b = sky_colour(&q, Vec3::new(1.0, 0.0, 0.0), Vec4::ZERO);
        assert_eq!(
            a, b,
            "the fog colour does not touch a sky with no haze angle"
        );
    }
}
