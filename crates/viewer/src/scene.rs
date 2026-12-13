//! CPU-side scene: decoded textures, draw items with world transforms, and bounds.
//!
//! Nothing here touches the GPU. The GPU side is in `gpu.rs`.

use std::borrow::Cow;
use std::sync::Arc;

use glam::{Mat4, Quat, Vec3};
use render::anim_dragonage::{skin_palette_planned, AnimData, Skeleton, SkinPlan};
use render::model_dragonage::{Emitter, ModelNode};

/// Index of the magenta 1x1 texture. A material whose diffuse is not in the install draws grey
/// ([`GREY_TEXTURE`]) in play; magenta is kept for debugging (`ORIGINS_MAGENTA_MISSING=1`).
pub const MISSING_TEXTURE: usize = 0;
/// Index of the mid-grey 1x1 texture, the diffuse of a material whose texture is not in the install.
pub const GREY_TEXTURE: usize = 4;
/// Index of the white 1x1 texture, bound where a draw has no lightmap.
pub const WHITE_TEXTURE: usize = 1;
/// Index of the black 1x1 texture, drawn for a material with no texture slots at all (such as
/// the `Black` material), as opposed to a material whose texture is missing, which is magenta.
pub const BLACK_TEXTURE: usize = 2;
/// Index of the 1x1 water blue, the diffuse of a water surface. Water is drawn opaque, since the
/// viewer has no translucent pass, and its material has only a normal map.
pub const WATER_TEXTURE: usize = 3;

/// An axis-aligned box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    /// A box that contains nothing. Including any point makes it a point box.
    pub const EMPTY: Aabb = Aabb {
        min: Vec3::splat(f32::INFINITY),
        max: Vec3::splat(f32::NEG_INFINITY),
    };

    pub fn include(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Half the length of the diagonal, a bounding sphere radius around `center`.
    pub fn radius(&self) -> f32 {
        (self.max - self.min).length() * 0.5
    }
}

/// One vertex as the GPU sees it. The layout matches `shader.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv0: [f32; 2],
    /// Lightmap coordinates, already remapped into the atlas by the parser.
    pub uv1: [f32; 2],
    /// The tangent, with its handedness in w (the binormal is cross(normal, tangent) * w). Zero
    /// when the mesh has none, which turns the normal map off for it.
    pub tangent: [f32; 4],
}

/// The skin of one vertex: up to four bones and their weights. The weights sum to one. Joints
/// index the scene's palette. The layout matches the second vertex buffer in `shader.wgsl`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Influence {
    pub joints: [u32; 4],
    pub weights: [f32; 4],
}

/// A decoded 8-bit RGBA texture, mip level 0 only.
#[derive(Debug, Clone, PartialEq)]
pub struct Texture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// RGBA8 of mip level 0. Empty for a texture kept compressed (see `compressed`), and after
    /// its pixels are released. [`Texture::pixels`] gives the pixels either way.
    pub rgba: Vec<u8>,
    /// The block-compressed mip chain as the file stores it, when the file has a complete one.
    /// It is uploaded as it is, so the GPU holds the texture compressed.
    pub compressed: Option<Compressed>,
}

/// A block-compressed mip chain: BC1, BC2 or BC3 blocks, level 0 first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compressed {
    pub format: render::dds::PixelFormat,
    pub mips: Vec<Vec<u8>>,
}

impl Texture {
    /// The RGBA8 pixels of mip level 0: borrowed when kept as RGBA, decoded from the blocks when
    /// kept compressed, and empty once released.
    pub fn pixels(&self) -> Cow<'_, [u8]> {
        if !self.rgba.is_empty() {
            return Cow::Borrowed(&self.rgba);
        }
        match self
            .compressed
            .as_ref()
            .and_then(|c| c.mips.first().map(|m| (c.format, m)))
        {
            Some((format, data)) => Cow::Owned(render::dds::decode_block_mip(
                format,
                self.width,
                self.height,
                data,
            )),
            None => Cow::Borrowed(&[]),
        }
    }

    /// Drop the pixels and the blocks. For a texture that is in the GPU already.
    pub fn release(&mut self) {
        self.rgba = Vec::new();
        self.compressed = None;
    }
}

/// One mesh placed in the world.
#[derive(Debug, Clone, PartialEq)]
pub struct Draw {
    /// Model-to-world transform.
    pub transform: Mat4,
    pub vertices: Vec<Vertex>,
    /// Triangle list. Every index is below `vertices.len()`.
    pub indices: Vec<u16>,
    /// Index into `Scene::textures`.
    pub diffuse: usize,
    /// Index into `Scene::textures` of the lightmap atlas, if the mesh has one.
    pub lightmap: Option<usize>,
    /// The normal map of the draw (a DXT5nm texture, see `shader.wgsl` `mapped_normal`), when the
    /// material has one (not a water or terrain surface; a lightmapped room draw has one too).
    pub normal: Option<usize>,
    /// The material's specular mask, including lightmapped room materials.
    pub specular: Option<usize>,
    /// The relief (height) map of a `LOD1Relief` draw and its aspect (`mml_tReliefMap`,
    /// `mml_fReliefAspect`), which the shader marches a ray through (`shader.wgsl` `relief_uv`).
    pub relief: Option<(usize, f32)>,
    /// The emissive mask (`mml_tEmissiveMask`), added to the lit colour (`ch1emnotnt.psh`: `s4`).
    pub emissive: Option<usize>,
    /// Whether to apply simple directional shading from the normals.
    pub lit: bool,
    /// Material name, for diagnostics.
    pub material: String,
    /// Skin of each vertex, parallel to `vertices`, if the mesh is skinned. A skinned draw uses
    /// `Scene::palette` instead of its node transform. `transform` is then the model transform
    /// applied after skinning.
    pub influences: Option<Vec<Influence>>,
    /// Alpha-tested: fragments whose diffuse alpha is below one half are discarded.
    pub cutout: bool,
    /// Dithered out near the camera, from 5 to 14 metres in front of it (see `shader.wgsl`).
    /// For the alpha-tested cards of trees, which must not fill the view when the camera is in
    /// them. Only used with `cutout`.
    pub fade: bool,
    /// With `fade`: the draw still sways but is not dithered near the camera. The real geometry of a tree
    /// (pass 792: the dither speckled a fern the cutscene camera stood next to; the original has no such fade).
    pub keep_near: bool,
    /// Root height relative to the draw, inverse plant height, peak sway and phase.
    /// Nonzero only on exposed authored plant geometry.
    pub plant_wind: [f32; 4],
    /// A terrain piece (`terrain.mat`): lit by the lightmap, the sun and the ambient only, not by
    /// point lights (`terrain1.psh` has no light loop).
    pub terrain: bool,
    /// The masks and constants of a terrain piece whose palette blend runs on the GPU (see
    /// `shader.wgsl`, `terrain_blend`). `diffuse` is then the palette atlas and `normal` the
    /// palette of normal maps.
    pub terrain_blend: Option<TerrainBlend>,
    /// How the draw is blended and shaded. Anything but [`Surface::Opaque`] is drawn after the
    /// opaque draws, back to front, without writing depth.
    pub surface: Surface,
    /// The water constants of a [`Surface::Water`] draw, from its MAO (see [`WaterParams`]). Zero
    /// for other draws.
    pub water: WaterParams,
    /// The eye constants of an eye (`Eye.mat`, `mml_vEyeSpecularParameters`): x the cornea's
    /// exponent, y its intensity, z the iris's exponent, w the iris's intensity. Zero for other
    /// draws. The highlight is [`eye_highlight`].
    pub eye: [f32; 4],
    /// The character falloff constants (`mml_vFalloffParams` of the material): the vertex stage of
    /// `char1.vsh` scales the specular term by `w * smoothstep(sat(1 - N.V / z))` (`z` the third
    /// component, `w` the fourth). Read only by a character's specular (`shader.wgsl`).
    pub falloff: [f32; 4],
    /// Reflection constants: x the gain on the specular mask's colour (the baked
    /// specular texture of a tinted armour holds `colour / gain`, so a steel's `SpecularR` of 3 to 5
    /// survives the byte), y `mml_fSpecularReflectionMult`, which scales the probe's cube map
    /// (`ch1.psh`: `texldl smpCubemap0 * c27.x`). See [`reflection_term`].
    pub reflection: [f32; 2],
    /// The mesh's CastRuntimeShadow flag (MMH field 6176): drawn into the sun's shadow maps when it
    /// is opaque (see `shadow::caster`). Draws that are not from a mesh node cast.
    pub cast_shadow: bool,
    /// The mesh's ReceiveRuntimeShadow flag (MMH field 6304): the sun's visibility is taken as lit
    /// when it is off, so the draw is not shadowed (see `shader.wgsl`, `sun_visibility`). Draws that
    /// are not from a mesh node receive.
    pub receive_shadow: bool,
}

/// `mml_vFalloffParams` of `Character.mat` when a material does not set it.
pub const DEFAULT_FALLOFF: [f32; 4] = [0.65, 10.0, 1.5, 1.5];

/// [`Draw::reflection`] of a material that sets neither: gain 1, `mml_fSpecularReflectionMult` 1
/// (`Character.mat`'s default).
pub const DEFAULT_REFLECTION: [f32; 2] = [1.0, 1.0];

/// `mml_fSpecularReflectionMult` of a material, or `Character.mat`'s default (1) when it sets none.
pub fn reflection_mult(floats: &std::collections::BTreeMap<String, f32>) -> f32 {
    floats
        .get("mml_fSpecularReflectionMult")
        .copied()
        .unwrap_or(DEFAULT_REFLECTION[1])
}

/// The mip level the character shaders read the probe's cube map at (`ch1.psh`: `r0.x = 1 - p / 255`
/// with `p = 1 + 255 a` the specular exponent of the mask's alpha `a`, `texldl` at `9 r0.x`): a
/// glossy texel reads the sharp level, a dull one a blurred level. The cube of the install has nine
/// levels (256 down to 1).
pub fn reflection_lod(mask_alpha: f32) -> f32 {
    let exponent = 1.0 + 255.0 * mask_alpha;
    ((1.0 - exponent / 255.0) * 9.0).max(0.0)
}

/// The reflected direction the cube map is read in (`ch1.psh`: `I - 2 (I.N) N` with `I` the direction
/// from the eye to the surface, `N` the shading normal), both unit vectors, world space.
pub fn reflected_direction(to_eye: Vec3, normal: Vec3) -> Vec3 {
    let incident = -to_eye;
    incident - 2.0 * incident.dot(normal) * normal
}

/// The specular term of a character, the lights' and the probe's cube reflection together
/// (`ch1.psh`: `specular colour * falloff * (3 lights + cube * mult)`); a CPU mirror of the shader's
/// `character_specular`, whose cube part is `cube` here, already multiplied by `mml_fSpecularReflectionMult`.
pub fn character_specular_sum(colour: Vec3, falloff: f32, lights: Vec3, cube: Vec3) -> Vec3 {
    colour * (3.0 * lights + cube) * falloff
}

/// The probe an object at `at` reads (its irradiance and its cube map): the nearest of the area's
/// probes (`NewLightProbe` nodes, `positions`), or None where the area has none. The engine's own
/// rule was not found in the exe (pass 296 NOTES); the probes sit one to four to a room model, and
/// the nearest is the one whose view of the room the object stands in.
pub fn nearest_probe(positions: &[Vec3], at: Vec3) -> Option<usize> {
    positions
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| a.distance_squared(at).total_cmp(&b.distance_squared(at)))
        .map(|(i, _)| i)
}

/// Compactly supported inverse-square weights. The support is twice the distance to
/// the nearest probe; contributions vanish smoothly at the boundary, including at
/// junctions where three or more probes are equally distant.
pub fn blended_probes(positions: &[Vec3], at: Vec3) -> [f32; MAX_PROBES] {
    let mut weights = [0.0; MAX_PROBES];
    let min_distance = positions
        .iter()
        .take(MAX_PROBES)
        .map(|p| p.distance_squared(at))
        .filter(|d| d.is_finite())
        .fold(f32::INFINITY, f32::min);
    if !min_distance.is_finite() {
        return weights;
    }
    let support = 4.0 * min_distance.max(1e-8);
    let mut sum = 0.0;
    for (weight, position) in weights.iter_mut().zip(positions) {
        let distance = position.distance_squared(at);
        if distance.is_finite() && distance < support {
            let fade = 1.0 - distance / support;
            *weight = fade * fade / distance.max(1e-8);
            sum += *weight;
        }
    }
    if sum > 0.0 {
        for weight in &mut weights {
            *weight /= sum;
        }
    }
    weights
}

/// A light probe of an area (`NewLightProbe` node of its `_ll` model): where it sits, the order-2
/// irradiance a dynamic object's ambient comes from, and the cube map its reflections read.
#[derive(Debug, Clone, PartialEq)]
pub struct LightProbeSource {
    pub position: Vec3,
    /// The red, green and blue quadratic forms, as `Lighting::probe` has them.
    pub sh: [Mat4; 3],
    /// The cube map (`<layout>_probe_<id>.dds`), if it read.
    pub cube: Option<ProbeCube>,
    /// Interior enclosure used to project the probe's environment at finite distance.
    pub room: Option<Aabb>,
}

/// A probe's cube map, as RGBA8: `faces[face][mip]` (faces in the DDS order +X, -X, +Y, -Y, +Z, -Z,
/// the world's Z up as the game's captures are), each level `size >> mip` square.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeCube {
    pub name: String,
    pub size: u32,
    pub faces: Vec<Vec<Vec<u8>>>,
}

/// How many probes of an area the GPU keeps (the nearest-probe choice runs over these).
pub const MAX_PROBES: usize = 24;

/// The factor `char1.vsh` puts on a character's specular (`o7.w`): `w * smoothstep(sat((z - N.V) / z))`
/// with `z` and `w` the third and fourth components of `mml_vFalloffParams` (read from the
/// bytecode: `1 - c231.z` and `1 - c231.x` are formed, the first is the one used, the second is
/// dead), zero for `z = 0`. `n_dot_v` is the geometric normal's cosine to the eye. The mirror of
/// `shader.wgsl` `character_specular`.
pub fn character_falloff(n_dot_v: f32, params: [f32; 4]) -> f32 {
    let z = params[2];
    if z <= 1e-4 {
        return 0.0;
    }
    let x = ((z - n_dot_v) / z).clamp(0.0, 1.0);
    params[3] * x * x * (3.0 - 2.0 * x)
}

/// `mml_vFalloffParams` of a material, or `Character.mat`'s default when it sets none.
pub fn falloff_params(vectors: &std::collections::BTreeMap<String, [f32; 4]>) -> [f32; 4] {
    vectors
        .get("mml_vFalloffParams")
        .copied()
        .unwrap_or(DEFAULT_FALLOFF)
}

/// The specular highlight of an eye: the main term of `eye0.psh`, which the shader adds to the lit
/// colour. `params` are the eye's constants ([`Draw::eye`]), `alpha` the diffuse's alpha (the
/// cornea's gloss mask), `cornea` and `iris` the dot products of each normal with the direction to
/// the eye (the install's cornea map is flat, so the cornea's normal is the vertex normal), and
/// `distance` the distance to the eye. The result is
/// `fade * (alpha * y * cornea^x + (1 - alpha) * w * iris^z)`, with `fade = 1 - min(d / 4, 1)^4`
/// (the vertex shader's `texcoord0.z`). Zero for a draw with no eye constants.
pub fn eye_highlight(params: [f32; 4], alpha: f32, cornea: f32, iris: f32, distance: f32) -> f32 {
    let t = (distance * 0.25).min(1.0);
    let fade = 1.0 - t.powi(4);
    let cornea_term = alpha * params[1] * cornea.max(0.0).powf(params[0]);
    let iris_term = (1.0 - alpha) * params[3] * iris.max(0.0).powf(params[2]);
    fade * (cornea_term + iris_term)
}

/// The constants of a terrain piece's palette blend, as the shader reads them: rows 0 and 1 are
/// `mml_mUVScaleValues` (the tile repeat of the eight palette tiles), rows 2 to 9 the eight
/// `mml_vSpecularColor` entries (rgb: colour, a: glossiness).
pub type TerrainParams = [[f32; 4]; 10];

/// The textures and constants of a terrain piece's palette blend (`terrain1.psh`).
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainBlend {
    /// Index into `Scene::textures` of the tile codes (`MaskV`), which are sampled unfiltered.
    pub mask_v: usize,
    /// Index of the weights of tiles 0 to 3 (`MaskA`) and of tiles 4 to 7 (`MaskA2`).
    pub mask_a: usize,
    pub mask_a2: usize,
    pub params: TerrainParams,
}

/// The water constants of a water material: `mat_vVSHWaterParams` (three layers: the x and y
/// scroll speed, then the tiling, per layer) in rows 0 to 2, then `mat_vPSHWaterParams` (the
/// layer weights, then the fresnel exponent, reflection strength, specular power and vertex alpha
/// exponent) in rows 3 and 4. A `FlowingWater` surface adds `mml_vVSHWaterDiffuseParams` (two foam
/// layers) in rows 5 and 6 and `mml_vVSHWaterAlphaMaskParams` in row 7. The shader reads them as in
/// the game's `water0` and `waterflowing0` shaders.
pub type WaterParams = [[f32; 4]; 8];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaMode {
    Mask,
    DepthBlend,
    Blend,
    Add,
}

/// The kind of a surface, from its material (see `assets.rs`). It picks the blend state of the
/// draw and the shading of its fragments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Surface {
    /// Opaque, or alpha-tested with `Draw::cutout`.
    #[default]
    Opaque,
    /// Opaque face skin with the optional close-up lighting approximation.
    Skin,
    /// Face skin with optional deformation-driven detail.
    Wrinkle,
    /// Face skin with both optional close-up effects.
    SkinWrinkle,
    /// Eyelashes: alpha blended with depth writes and a low alpha threshold.
    Eyelash,
    AuthoredAlpha {
        mode: AlphaMode,
        reference: u8,
        strict: bool,
        two_sided: bool,
        /// Optional glass shading; the authored alpha and pipeline stay unchanged.
        glass: bool,
    },
    /// Four-pass hair: opaque core and two blended, oppositely culled fringe passes.
    Hair,
    /// Opaque HairAlpha LOD2/LOD3 using the lower-detail hair shader.
    HairLod,
    /// Alpha-blended (`SrcAlpha`, `OneMinusSrcAlpha`): decals, glass and cloth cards.
    Translucent,
    /// Optional tinted bottle glass; opaque label and cork pixels remain opaque.
    TintedGlass,
    /// Optional red vial bodies in the shared alchemy-vial texture atlas.
    VialGlass,
    /// Added to the frame (`One`, `One`): fire, light flares and foam.
    Additive,
    /// A water surface. Its diffuse slot holds the normal map (`mat_tNormalMap`), and the shader
    /// draws reflection, fresnel and translucency.
    Water,
    /// The sky dome. Opaque, and not fogged.
    Sky,
    /// A dome of the `Sky.mat` material (`sky.psh`): opaque, not fogged, shaded by the physical sky
    /// of the area's atmosphere (see `sky.rs`) instead of by a texture.
    SkyShader,
    /// The cloud layer of a sky dome (`Clouds.mat`, `clouds.psh`): alpha blended, not fogged, drawn
    /// before the other translucent surfaces.
    Clouds,
}

impl Surface {
    /// Whether the draw is blended, and so belongs to the translucent pass.
    pub fn is_translucent(self) -> bool {
        matches!(
            self,
            Surface::Hair
                | Surface::Translucent
                | Surface::TintedGlass
                | Surface::VialGlass
                | Surface::Additive
                | Surface::Water
                | Surface::Clouds
                | Surface::AuthoredAlpha {
                    mode: AlphaMode::Blend | AlphaMode::Add | AlphaMode::DepthBlend,
                    ..
                }
        )
    }

    pub fn is_additive(self) -> bool {
        matches!(
            self,
            Self::Additive
                | Self::AuthoredAlpha {
                    mode: AlphaMode::Add,
                    ..
                }
        )
    }

    /// The code the object uniform carries for the fragment shader (`ids.y` in `shader.wgsl`).
    pub fn code(self) -> u32 {
        match self {
            Surface::AuthoredAlpha {
                mode,
                reference,
                strict,
                glass,
                ..
            } => {
                let shader = match mode {
                    AlphaMode::Mask => 0,
                    AlphaMode::DepthBlend | AlphaMode::Blend => 4,
                    AlphaMode::Add => 3,
                };
                shader
                    | (1 << 8)
                    | (u32::from(reference) << 9)
                    | (u32::from(strict) << 17)
                    | (u32::from(glass) << 18)
            }
            Surface::Opaque => 0,
            Surface::Eyelash => 10,
            Surface::Hair => 11,
            Surface::HairLod => 12,
            Surface::Skin => 7,
            Surface::Wrinkle => 8,
            Surface::SkinWrinkle => 9,
            Surface::Water => 1,
            Surface::Sky => 2,
            Surface::Additive => 3,
            Surface::Translucent => 4,
            Surface::TintedGlass => 13,
            Surface::VialGlass => 14,
            Surface::Clouds => 5,
            Surface::SkyShader => 6,
        }
    }
}

/// How lightmapped surfaces are lit. See `shader.wgsl` and NOTES.md for where the model comes from.
///
/// A lightmapped surface's irradiance is `lightmap.rgb * lightmap_scale + ambient + sun_color *
/// (lightmap.a * max(N . to_sun, 0))`. The atlas RGB is the baked sky and ambient part, and its
/// alpha is a sun-visibility mask (it is 0 or 255 in the Dragon Age atlases).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lighting {
    /// Unit direction from a surface towards the sun, in the Z-up world. Zero means no sun.
    pub sun_to: Vec3,
    /// Colour of the sun, with any intensity already applied.
    pub sun_color: Vec3,
    /// Multiplier on the lightmap RGB.
    pub lightmap_scale: f32,
    /// Ambient irradiance added to every lightmapped surface.
    pub ambient: Vec3,
    /// Colour of the area's fog (`AtmoData.AtmoFogColor`).
    pub fog_color: Vec3,
    /// Density of the fog (`AtmoData.AtmoFogIntensity`). Zero is no fog. The fog factor is
    /// `exp(-(density * distance)^2)`, see `shader.wgsl`.
    pub fog_density: f32,
    /// Most of the fog a surface takes (`AtmoData.AtmoFogCap`), so distant surfaces keep
    /// `1 - cap` of their colour.
    pub fog_cap: f32,
    /// The sun colour of dynamic objects (`EnvAreaSunlightColorChar`), which differs from the one
    /// of the rooms. Zero where the area has no sun.
    pub char_sun_color: Vec3,
    /// The light probe the area's dynamic objects take their ambient from: the three symmetric
    /// quadratic forms (red, green, blue) of the order-2 irradiance expansion, as `.mtx` files
    /// store them. The ambient of a unit normal `n` is `(n, 1)^T M (n, 1)` per channel. None
    /// where the area has no probe.
    pub probe: Option<[Mat4; 3]>,
    /// The constants of the sky and cloud shaders (`AtmoData`, see `sky.rs`).
    pub sky: crate::sky::SkyParams,
    /// What `sky` was derived from and the direction to the sun, kept for [`Lighting::with_atmosphere`]. None where the
    /// area has no `AtmoData`.
    pub sky_inputs: Option<(crate::sky::SkyInputs, Vec3)>,
    /// The area's bloom (`da_bloom` in its frame buffer effect list), None where it has none.
    pub bloom: Option<crate::bloom::BloomParams>,
    /// The area's colour grade (`da_hsvmatrix` in its frame buffer effect list), None where it has none or the identity.
    pub grade: Option<crate::gamma::ColourMatrix>,
    pub(crate) fade_strength: Option<f32>,
}

impl Default for Lighting {
    fn default() -> Self {
        Lighting {
            sun_to: Vec3::ZERO,
            sun_color: Vec3::ZERO,
            lightmap_scale: 1.0,
            ambient: Vec3::ZERO,
            fog_color: Vec3::ZERO,
            fog_density: 0.0,
            fog_cap: 0.0,
            char_sun_color: Vec3::ZERO,
            probe: None,
            sky: crate::sky::SkyParams::default(),
            sky_inputs: None,
            bloom: None,
            grade: None,
            fade_strength: None,
        }
    }
}

impl Lighting {
    /// The lighting with a script's `SetAtmosphere` calls applied over the area's own atmosphere: the sky and cloud constants
    /// are derived again from the edited fields, and the fog follows the fields the edits touch (colour, intensity, cap). The
    /// sun of the rooms and the characters (`EnvAreaSunlightColor`) is not part of the atmosphere object and stays.
    pub fn with_atmosphere(&self, edits: &[crate::sky::AtmoEdit]) -> Lighting {
        if edits.is_empty() {
            return *self;
        }
        let (base, to_sun) = self
            .sky_inputs
            .unwrap_or((crate::sky::SkyInputs::default(), Vec3::Z));
        let mut now = base;
        for &edit in edits {
            now.apply(edit);
        }
        let mut out = *self;
        out.sky = crate::sky::SkyParams::new(&now, to_sun, 1.0);
        if now.fog_color != base.fog_color {
            out.fog_color = Vec3::from(now.fog_color);
        }
        if now.fog_intensity != base.fog_intensity {
            out.fog_density = now.fog_intensity;
        }
        if now.fog_cap != base.fog_cap {
            out.fog_cap = now.fog_cap;
        }
        out
    }
}

/// A point light placed in the world: a model's `NodePointLight`, at the node's origin. The lit
/// draws without a lightmap take it (see `shader.wgsl`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointLightSource {
    pub position: Vec3,
    /// Colour, RGB.
    pub color: Vec3,
    /// Metres, where the light falls to nothing.
    pub radius: f32,
    /// A light of the character rig (`NodeLightAffectDomain` 1: the `char_N` fill lights of a
    /// room model, with radii of tens to hundreds of metres). The engine files it with the draws
    /// of the "character" category and with no others (`FUN_00464e30`, `FUN_004654e0`); the other
    /// lights (domain 2, torches and fires, a few metres, and domain 0) light every other draw
    /// and no character.
    pub characters_only: bool,
    /// `NodePointLightIsStatic`. The engine gives a draw at most one non-static light and three
    /// static ones (`FUN_0046b260`); an effect's lights are not static, the area's are.
    pub is_static: bool,
    /// The tag of the only object the light lights (an effect's light belongs to the creature the
    /// effect is on, `FUN_0053d210`), or 0 for a light that lights every object it reaches.
    pub owner: u32,
    /// Field 6345, the ranking's priority byte: of two lights of one kind the larger comes first,
    /// whatever their reach (`FUN_00461eb0`).
    pub priority: u8,
}

impl PointLightSource {
    /// The bits the shader reads (`light_applies`): 1 for the character rig, 2 for a static light.
    pub fn bits(&self) -> u32 {
        u32::from(self.characters_only) | (u32::from(self.is_static) << 1)
    }
}

/// Authored point-light flicker parameters (MMH fields 6249–6251).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LightFlickerParams {
    pub amplitude: f32,
    pub period: f32,
    pub period_delta: f32,
}

impl From<&render::model_dragonage::PointLight> for LightFlickerParams {
    fn from(light: &render::model_dragonage::PointLight) -> Self {
        Self {
            amplitude: light.intensity_variation,
            period: light.intensity_period,
            period_delta: light.intensity_period_delta,
        }
    }
}

/// Shared modulator for placed and dynamically spawned lights. The source's amplitude, period,
/// and smooth interpolation follow the original; the random sequence and startup phase are guesses.
#[derive(Debug, Clone)]
pub struct LightFlicker {
    rng: u32,
    from: f32,
    to: f32,
    elapsed: f32,
    duration: f32,
}

impl LightFlicker {
    pub fn new(seed: u32) -> Self {
        Self {
            rng: seed.max(1),
            from: 1.0,
            to: 1.0,
            elapsed: 0.0,
            duration: 0.0,
        }
    }

    fn signed(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 17;
        self.rng ^= self.rng << 5;
        (self.rng as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    pub fn update(&mut self, dt: f32, params: LightFlickerParams) -> f32 {
        if !params.amplitude.is_finite() || params.amplitude <= 0.0 {
            return 1.0;
        }
        let mut remaining = if dt.is_finite() {
            dt.clamp(0.0, 0.25)
        } else {
            0.0
        };
        loop {
            if self.duration <= 0.0 {
                self.from = self.to;
                self.to = 1.0 + params.amplitude * self.signed();
                let interval = params.period + params.period_delta * self.signed();
                self.duration = if interval.is_finite() {
                    interval.max(0.001)
                } else {
                    0.001
                };
                self.elapsed = 0.0;
            }
            let step = remaining.min(self.duration - self.elapsed);
            self.elapsed += step;
            remaining -= step;
            if self.elapsed >= self.duration {
                self.duration = 0.0;
                if remaining > 0.0 {
                    continue;
                }
                return self.to;
            }
            let t = self.elapsed / self.duration;
            let smooth = t * t * (3.0 - 2.0 * t);
            return self.from + (self.to - self.from) * smooth;
        }
    }
}

/// A particle emitter placed in the world: a model's `NodeEmit*` node with its world transform.
#[derive(Debug, Clone, PartialEq)]
pub struct EmitterSource {
    /// Emitter-to-world transform. Its origin is where particles are born.
    pub transform: Mat4,
    pub emitter: Emitter,
    /// Fraction of the outdoor air velocity carried by this placed emitter.
    pub wind_response: f32,
    /// Index into `Scene::textures` of the particles' diffuse (the white texture if the material has
    /// none).
    pub texture: usize,
    /// Whether the particles' material is added to the frame (`Addv`), not blended.
    pub blend: crate::particles::ParticleBlend,
}

#[derive(Debug, PartialEq)]
pub struct Scene {
    pub textures: Vec<Texture>,
    /// Authored RGBA mip levels after level zero, indexed by texture. Hair coverage
    /// uses these levels to sample the packed blue channel as the original does.
    pub(crate) texture_mips: std::collections::HashMap<usize, Vec<Vec<u8>>>,
    /// By resolved material name. The optional skin mask indexes this scene's textures.
    pub(crate) cloth_sheen: std::collections::HashMap<String, crate::cloth::Sheen>,
    /// Original ArmourSkinTint masks by material, indexed into this scene's textures.
    pub(crate) equipment_skin_masks: std::collections::HashMap<String, usize>,
    pub draws: Vec<Draw>,
    pub(crate) tree_lod: std::collections::HashMap<usize, crate::trees::TreeDrawLod>,
    /// Matched terrain draw ranges and the world-space bounds of the high-detail piece.
    pub(crate) terrain_lod: Vec<(std::ops::Range<usize>, std::ops::Range<usize>, Aabb)>,
    /// World-space bounds of all vertices in the bind pose. Empty if there are no draws.
    pub bounds: Aabb,
    /// Light for the lightmapped draws. Draws without a lightmap ignore it.
    pub lighting: Lighting,
    /// Area-authored postprocessing RGB transfer curve.
    pub colour_curve: Option<std::sync::Arc<[[f32; 4]; 256]>>,
    pub(crate) fade_masks: Option<[usize; 2]>,
    /// The point lights of the placed models (see [`PointLightSource`]).
    pub points: Vec<PointLightSource>,
    /// Flicker parameters in the same order as `points`.
    pub point_flicker: Vec<LightFlickerParams>,
    /// The light probes of the placed models (see [`LightProbeSource`]).
    pub probes: Vec<LightProbeSource>,
    /// The particle emitters of the placed models (see [`EmitterSource`]).
    pub emitters: Vec<EmitterSource>,
    /// The optional shared area wind and its exposed broadleaf source points.
    pub wind: Option<crate::wind::Wind>,
    pub wind_leaves: Option<crate::wind::Leaves>,
    /// Baked depth and exposure texture indices for enhanced water draws.
    pub(crate) water_depth: std::collections::HashMap<usize, usize>,
    /// Ripple wind can be enabled independently of ambient vegetation and particles.
    pub(crate) water_wind: Option<crate::wind::Wind>,
    /// The overhead surface at each sampled footprint, for outdoor rain shelter.
    pub(crate) wet_roof: Option<std::sync::Arc<crate::wetness::RoofMap>>,
    /// Steady precipitation from environment effects placed with the scene.
    pub ambient_rain: f32,
    /// Bind-pose triangles of placed refraction meshes. Their texture indices address `textures`.
    pub distortion_meshes: Vec<crate::particles::ParticleBatch>,
    /// Skin palette: one matrix per bone of every skinned model, `world_anim(bone) *
    /// inverse_bind(bone)`. Each model's bones are a slice of it, starting at [`Pose::base`].
    /// Empty if no draw is skinned. Replaced per frame for the poses.
    pub palette: Vec<Mat4>,
    /// Animated models. A model without a pose keeps its bind-pose slice of `palette`.
    pub poses: Vec<Pose>,
    /// Set by [`Scene::release_geometry`]: the draws' vertices are gone, and `released_bounds` holds
    /// their bounds instead.
    released: bool,
    /// Each draw's world bounds, once released (None for a draw without vertices).
    released_bounds: Vec<Option<Aabb>>,
}

/// One skinned model posed by an animation, and where its bones sit in the scene palette.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    /// Index of the model's first bone in `Scene::palette`.
    pub base: usize,
    pub animation: Arc<Animation>,
    /// A radius that holds the model's skinned vertices in any pose, about the origin of the
    /// model (its transform's origin, before the scale). Used to cull the model.
    pub radius: f32,
}

/// Scenes alive, counted up in [`Scene::new`] and down on drop (see [`crate::mem`]). Clones count
/// too.
pub static LIVE_SCENES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Clone for Scene {
    fn clone(&self) -> Scene {
        LIVE_SCENES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Scene {
            textures: self.textures.clone(),
            texture_mips: self.texture_mips.clone(),
            cloth_sheen: self.cloth_sheen.clone(),
            equipment_skin_masks: self.equipment_skin_masks.clone(),
            draws: self.draws.clone(),
            tree_lod: self.tree_lod.clone(),
            terrain_lod: self.terrain_lod.clone(),
            bounds: self.bounds,
            lighting: self.lighting,
            colour_curve: self.colour_curve.clone(),
            fade_masks: self.fade_masks,
            points: self.points.clone(),
            point_flicker: self.point_flicker.clone(),
            probes: self.probes.clone(),
            emitters: self.emitters.clone(),
            wind: self.wind,
            wind_leaves: self.wind_leaves.clone(),
            water_depth: self.water_depth.clone(),
            water_wind: self.water_wind,
            wet_roof: self.wet_roof.clone(),
            ambient_rain: self.ambient_rain,
            distortion_meshes: self.distortion_meshes.clone(),
            palette: self.palette.clone(),
            poses: self.poses.clone(),
            released: self.released,
            released_bounds: self.released_bounds.clone(),
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        LIVE_SCENES.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Scene {
    /// The same shelter geometry the wetness shader reads, retained by the area's rain emitters.
    pub fn rain_shelter(&self) -> Option<std::sync::Arc<crate::wetness::RoofMap>> {
        self.wet_roof.clone()
    }

    /// Drop the pixels of every texture, and the geometry of every draw: for a scene that is in
    /// the GPU already, which reads them from there. See [`Texture::release`] and
    /// [`Scene::release_geometry`].
    pub fn release_cpu_copies(&mut self) {
        for texture in &mut self.textures {
            texture.release();
        }
        self.texture_mips.clear();
        for probe in &mut self.probes {
            probe.cube = None;
        }
        self.wet_roof = None;
        self.release_geometry();
    }

    pub fn new(textures: Vec<Texture>, draws: Vec<Draw>) -> Scene {
        LIVE_SCENES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let bounds = bounds_of(draws.iter());
        Scene {
            textures,
            texture_mips: Default::default(),
            cloth_sheen: Default::default(),
            equipment_skin_masks: Default::default(),
            draws,
            tree_lod: Default::default(),
            terrain_lod: Vec::new(),
            bounds,
            lighting: Lighting::default(),
            colour_curve: None,
            fade_masks: None,
            points: Vec::new(),
            point_flicker: Vec::new(),
            probes: Vec::new(),
            emitters: Vec::new(),
            wind: None,
            wind_leaves: None,
            water_depth: std::collections::HashMap::new(),
            water_wind: None,
            wet_roof: None,
            ambient_rain: 0.0,
            distortion_meshes: Vec::new(),
            palette: Vec::new(),
            poses: Vec::new(),
            released: false,
            released_bounds: Vec::new(),
        }
    }

    /// The world bounds of draw `index`: of its vertices, as they are placed by its transform.
    /// None for a draw without vertices.
    pub fn draw_bounds(&self, index: usize) -> Option<Aabb> {
        if self.released {
            return self.released_bounds.get(index).copied().flatten();
        }
        let draw = &self.draws[index];
        let mut aabb = Aabb::EMPTY;
        for v in &draw.vertices {
            aabb.include(draw.transform.transform_point3(Vec3::from(v.position)));
        }
        (!draw.vertices.is_empty()).then_some(aabb)
    }

    /// Drop the vertices, indices and influences of the draws, once the GPU has them: the scene
    /// keeps each draw's bounds (see [`Scene::draw_bounds`]) and nothing else of its geometry.
    pub fn release_geometry(&mut self) {
        if self.released {
            return;
        }
        self.released_bounds = (0..self.draws.len()).map(|i| self.draw_bounds(i)).collect();
        for draw in &mut self.draws {
            draw.vertices = Vec::new();
            draw.indices = Vec::new();
            draw.influences = None;
        }
        self.released = true;
    }

    /// The full scene palette at time `t`: the bind pose, with each pose's bones replaced by
    /// its animation at `t`.
    pub fn pose_palette(&self, t: f32) -> Vec<Mat4> {
        let mut palette = self.palette.clone();
        for pose in &self.poses {
            let bones = pose.animation.palette(t);
            palette[pose.base..pose.base + bones.len()].copy_from_slice(&bones);
        }
        palette
    }
}

/// The bounds of the vertices of `draws`, in world space.
pub fn bounds_of<'a>(draws: impl Iterator<Item = &'a Draw>) -> Aabb {
    let mut bounds = Aabb::EMPTY;
    for draw in draws {
        for v in &draw.vertices {
            bounds.include(draw.transform.transform_point3(Vec3::from(v.position)));
        }
    }
    bounds
}

/// A skeleton and an animation of it, for posing a skinned model over time.
#[derive(Debug, Clone, PartialEq)]
pub struct Animation {
    pub skeleton: Skeleton,
    pub clip: AnimData,
    /// The track lookups of the pair, made once.
    plan: SkinPlan,
}

impl Animation {
    pub fn new(skeleton: Skeleton, clip: AnimData) -> Animation {
        let plan = SkinPlan::for_playback(&skeleton, &clip);
        Animation {
            skeleton,
            clip,
            plan,
        }
    }

    /// The track plan of this skeleton with its own clip (see [`SkinPlan`]).
    pub fn plan(&self) -> &SkinPlan {
        &self.plan
    }

    /// The skin matrices at time `t` seconds, one per bone, written into `out`. `world` is
    /// scratch space that the caller keeps between calls. The clip loops, so `t` wraps at its
    /// duration.
    pub fn palette_into(
        &self,
        t: f32,
        world: &mut Vec<render::anim_dragonage::Mat4>,
        out: &mut [render::anim_dragonage::Mat4],
    ) {
        let t = if self.clip.duration > 0.0 {
            t.rem_euclid(self.clip.duration)
        } else {
            0.0
        };
        skin_palette_planned(&self.skeleton, &self.plan, &self.clip, t, world, out);
    }

    /// How many of the skeleton's bones have a track in the clip, and how many bones there are.
    pub fn coverage(&self) -> (usize, usize) {
        let bones = self.skeleton.bone_count();
        let tracked = self
            .skeleton
            .bone_nodes
            .iter()
            .filter(|&&n| self.clip.track(&self.skeleton.nodes[n].name).is_some())
            .count();
        (tracked, bones)
    }

    /// The skin palette at time `t` seconds. The clip loops, so `t` wraps at its duration.
    pub fn palette(&self, t: f32) -> Vec<Mat4> {
        let mut world = Vec::new();
        let mut out = vec![render::anim_dragonage::MAT4_IDENTITY; self.skeleton.bone_count()];
        self.palette_into(t, &mut world, &mut out);
        // The anim crate's matrices are column-major `[f32; 16]`, as glam's are.
        out.iter().map(Mat4::from_cols_array).collect()
    }
}

/// A quaternion from its stored (x, y, z, w) form. Falls back to identity if it is degenerate.
pub fn quat(xyzw: [f32; 4]) -> Quat {
    let q = Quat::from_array(xyzw);
    if q.length_squared() < 1e-12 || !q.is_finite() {
        Quat::IDENTITY
    } else {
        q.normalize()
    }
}

/// The local transform of a node: translation after rotation, `T * R`.
pub fn node_local(position: [f32; 3], rotation: [f32; 4]) -> Mat4 {
    Mat4::from_rotation_translation(quat(rotation), Vec3::from(position))
}

/// Every node of a hierarchy with its world transform, parents first. `base` is the transform above
/// the roots.
pub fn placed_nodes(roots: &[ModelNode], base: Mat4) -> Vec<(Mat4, &ModelNode)> {
    fn visit<'a>(node: &'a ModelNode, parent: Mat4, out: &mut Vec<(Mat4, &'a ModelNode)>) {
        let world = parent * node_local(node.position, node.rotation);
        out.push((world, node));
        for child in &node.children {
            visit(child, world, out);
        }
    }

    let mut out = Vec::new();
    for root in roots {
        visit(root, base, &mut out);
    }
    out
}

/// Mesh indices of a hierarchy, each with its world transform. Child transforms compose with
/// their parent's: `world = parent_world * local`. `base` is the transform above the roots.
pub fn placed_meshes(roots: &[ModelNode], base: Mat4) -> Vec<(usize, Mat4)> {
    fn visit(node: &ModelNode, parent: Mat4, out: &mut Vec<(usize, Mat4)>) {
        let world = parent * node_local(node.position, node.rotation);
        if let Some(mesh) = node.mesh {
            out.push((mesh, world));
        }
        for child in &node.children {
            visit(child, world, out);
        }
    }

    let mut out = Vec::new();
    for root in roots {
        visit(root, base, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use render::model_dragonage::NodeKind;

    // The eye constants of `pn_eye_nrma.mao` (`Eye.mat`, `mml_vEyeSpecularParameters`).
    const EYE: [f32; 4] = [500.0, 0.6, 1.0, 0.0];

    /// Pass 295: the character falloff of `char1.vsh` with the armour's `mml_vFalloffParams` (0.6, 11,
    /// 1.5, 1.5): 1.5 where the surface turns away (N.V = 0), 0.39 where it faces the eye (N.V = 1:
    /// `1.5 * smoothstep(1 / 3)`), never zero. The first component (0.6) is not the divisor: with it
    /// the factor would be zero for N.V of 0.6 and more. A material with z = 0 shines nowhere.
    #[test]
    fn the_character_falloff_uses_the_third_and_fourth_constants() {
        let armour = [0.6, 11.0, 1.5, 1.5];
        assert!((character_falloff(0.0, armour) - 1.5).abs() < 1e-6);
        let third = 1.0 / 3.0f32;
        let facing = 1.5 * third * third * (3.0 - 2.0 * third);
        assert!((character_falloff(1.0, armour) - facing).abs() < 1e-6);
        assert!(
            character_falloff(0.8, armour) > 0.2,
            "not zero near the facing"
        );
        assert_eq!(character_falloff(0.5, [0.8, 10.0, 0.0, 1.5]), 0.0);
        let mut vectors = std::collections::BTreeMap::new();
        assert_eq!(falloff_params(&vectors), DEFAULT_FALLOFF);
        vectors.insert("mml_vFalloffParams".to_owned(), armour);
        assert_eq!(falloff_params(&vectors), armour);
    }

    /// At the cornea's centre (N.V = 1), in the pupil (alpha 1), 1 m away: the fade is 1 - (1/4)^4.
    #[test]
    fn an_eye_highlight_is_the_cornea_term_at_the_centre_of_the_eye() {
        let fade = 1.0 - 0.25f32.powi(4);
        assert!((eye_highlight(EYE, 1.0, 1.0, 1.0, 1.0) - 0.6 * fade).abs() < 1e-6);
    }

    /// The cornea term is sharp: 5 degrees off the view is about a seventh of the centre, and 10
    /// degrees off is gone (the exponent is 500).
    #[test]
    fn an_eye_highlight_falls_off_sharply_with_the_angle() {
        let centre = eye_highlight(EYE, 1.0, 1.0, 0.0, 1.0);
        let five = eye_highlight(EYE, 1.0, 5f32.to_radians().cos(), 0.0, 1.0);
        let ten = eye_highlight(EYE, 1.0, 10f32.to_radians().cos(), 0.0, 1.0);
        assert!(
            five > 0.0 && five < centre * 0.2,
            "five {five} centre {centre}"
        );
        assert!(ten < centre * 0.001, "ten {ten}");
    }

    /// The sclera (alpha 0) has no cornea highlight; the iris term is zero with the MAO's iris
    /// intensity (0).
    #[test]
    fn an_eye_highlight_needs_the_diffuse_alpha() {
        assert_eq!(eye_highlight(EYE, 0.0, 1.0, 1.0, 1.0), 0.0);
        assert_eq!(
            eye_highlight(EYE, 0.5, 1.0, 1.0, 1.0),
            0.5 * 0.6 * (1.0 - 0.25f32.powi(4))
        );
    }

    /// With an iris intensity the iris term counts where the diffuse alpha is low, with its own
    /// exponent.
    #[test]
    fn an_eye_highlight_takes_the_iris_term_where_the_alpha_is_low() {
        let params = [500.0, 0.6, 2.0, 0.5];
        let fade = 1.0 - 0.25f32.powi(4);
        let out = eye_highlight(params, 0.0, 0.0, 0.5f32.sqrt(), 1.0);
        assert!((out - 0.5 * 0.5 * fade).abs() < 1e-6, "out {out}");
    }

    /// The fade is zero from 4 m on (the vertex shader's `texcoord0.z`), and a draw with no eye
    /// constants is never highlighted.
    #[test]
    fn an_eye_highlight_fades_out_by_four_metres_and_is_off_without_constants() {
        assert_eq!(eye_highlight(EYE, 1.0, 1.0, 1.0, 4.0), 0.0);
        assert_eq!(eye_highlight(EYE, 1.0, 1.0, 1.0, 9.0), 0.0);
        assert_eq!(eye_highlight([0.0; 4], 1.0, 1.0, 1.0, 1.0), 0.0);
    }

    /// A block-compressed texture keeps no RGBA; `pixels` decodes its first mip, so the GUI can upload it
    /// (an atlas is BC1; its icons drew as blanks while the GUI rejected it for its size).
    #[test]
    fn a_compressed_texture_gives_its_pixels_for_the_gui() {
        let texture = Texture {
            name: "atlas".into(),
            width: 4,
            height: 4,
            rgba: Vec::new(),
            compressed: Some(Compressed {
                format: render::dds::PixelFormat::Bc1,
                // One 4x4 block: two white end colours, all texels the first one
                mips: vec![vec![0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0]],
            }),
        };
        let pixels = texture.pixels();
        assert_eq!(pixels.len(), 4 * 4 * 4);
        assert_eq!(&pixels[0..4], &[255, 255, 255, 255]);
    }

    fn node(
        position: [f32; 3],
        rotation: [f32; 4],
        mesh: Option<usize>,
        children: Vec<ModelNode>,
    ) -> ModelNode {
        ModelNode {
            name: String::new(),
            kind: if mesh.is_some() {
                NodeKind::Mesh
            } else {
                NodeKind::Node
            },
            position,
            rotation,
            bone: None,
            crust_part: None,
            mesh,
            light: None,
            emitter: None,
            probe: None,
            trail: None,
            sound_material: 0,
            children,
        }
    }

    const IDENTITY_Q: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

    fn assert_close(a: Vec3, b: Vec3) {
        assert!((a - b).length() < 1e-4, "{a:?} != {b:?}");
    }

    #[test]
    fn quaternion_order_is_xyzw() {
        // 90 degrees around Z: (0, 0, sin 45, cos 45).
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let m = node_local([0.0; 3], [0.0, 0.0, h, h]);
        assert_close(m.transform_vector3(Vec3::X), Vec3::Y);
    }

    #[test]
    fn degenerate_quaternion_is_identity() {
        assert_eq!(quat([0.0; 4]), Quat::IDENTITY);
        assert_eq!(quat([f32::NAN, 0.0, 0.0, 1.0]), Quat::IDENTITY);
        // Non-unit input is normalized.
        let q = quat([0.0, 0.0, 0.0, 4.0]);
        assert!((q.length() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn child_transform_composes_with_parent() {
        // Parent: translate by (1, 0, 0) and rotate 90 degrees about Z.
        // Child: translate by (2, 0, 0) in the parent's frame.
        // The child's origin is parent * (2, 0, 0), which is (1, 2, 0) in the world.
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let child = node([2.0, 0.0, 0.0], IDENTITY_Q, Some(7), vec![]);
        let parent = node([1.0, 0.0, 0.0], [0.0, 0.0, h, h], None, vec![child]);
        let placed = placed_meshes(&[parent], Mat4::IDENTITY);
        assert_eq!(placed.len(), 1);
        let (mesh, world) = placed[0];
        assert_eq!(mesh, 7);
        assert_close(world.transform_point3(Vec3::ZERO), Vec3::new(1.0, 2.0, 0.0));
    }

    #[test]
    fn base_transform_applies_above_roots() {
        let root = node([0.0, 0.0, 1.0], IDENTITY_Q, Some(0), vec![]);
        let base = Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0));
        let placed = placed_meshes(&[root], base);
        assert_close(
            placed[0].1.transform_point3(Vec3::ZERO),
            Vec3::new(10.0, 0.0, 1.0),
        );
    }

    #[test]
    fn only_mesh_nodes_are_placed() {
        let leaf = node([0.0; 3], IDENTITY_Q, Some(3), vec![]);
        let mid = node([0.0; 3], IDENTITY_Q, None, vec![leaf]);
        let root = node(
            [0.0; 3],
            IDENTITY_Q,
            None,
            vec![mid, node([0.0; 3], IDENTITY_Q, Some(4), vec![])],
        );
        let meshes: Vec<usize> = placed_meshes(&[root], Mat4::IDENTITY)
            .iter()
            .map(|p| p.0)
            .collect();
        assert_eq!(meshes, vec![3, 4]);
    }

    /// `ch1.psh` reads the cube map at the level `9 (1 - p / 255)` with `p = 1 + 255 a` the mask's
    /// exponent: a glossy texel (a = 1) the sharp level, a dull one (a = 0) the blurred one.
    #[test]
    fn the_cube_map_is_read_blurrier_for_a_duller_mask() {
        assert_eq!(reflection_lod(1.0), 0.0);
        assert!((reflection_lod(0.0) - 9.0 * (1.0 - 1.0 / 255.0)).abs() < 1e-5);
        assert!(reflection_lod(0.25) > reflection_lod(0.5));
    }

    /// The reflection is `I - 2 (I.N) N` of the incident direction (the eye to the surface).
    #[test]
    fn the_reflection_is_the_incident_direction_mirrored_in_the_normal() {
        let up = Vec3::Z;
        // looking down at 45 degrees onto a floor: the reflection leaves up and away
        let to_eye = Vec3::new(1.0, 0.0, 1.0).normalize();
        let r = reflected_direction(to_eye, up);
        assert_close(r, Vec3::new(-1.0, 0.0, 1.0).normalize());
        // a surface facing the eye reflects back to the eye
        let back = reflected_direction(Vec3::X, Vec3::X);
        assert_close(back, Vec3::X);
    }

    /// The specular term is `colour * falloff * (3 lights + cube)`: the cube is not tripled.
    #[test]
    fn the_specular_adds_the_cube_to_the_tripled_lights() {
        let s = character_specular_sum(Vec3::splat(0.5), 0.4, Vec3::splat(0.1), Vec3::splat(0.2));
        assert_close(s, Vec3::splat(0.5 * 0.4 * (0.3 + 0.2)));
        // no colour, no shine
        assert_close(
            character_specular_sum(Vec3::ZERO, 1.0, Vec3::ONE, Vec3::ONE),
            Vec3::ZERO,
        );
    }

    #[test]
    fn probe_weights_are_continuous_at_triple_junctions_and_support_edges() {
        let p = [
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 3.0_f32.sqrt(), 0.0),
        ];
        let center = Vec3::new(0.0, 1.0 / 3.0_f32.sqrt(), 0.0);
        let a = blended_probes(&p, center - Vec3::X * 0.0001);
        let b = blended_probes(&p, center + Vec3::X * 0.0001);
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 0.001, "{a:?} {b:?}");
        }
        assert!((a.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        assert_eq!(blended_probes(&[], center), [0.0; MAX_PROBES]);
        assert_eq!(blended_probes(&[Vec3::ZERO], Vec3::ZERO)[0], 1.0);
        let a = blended_probes(&[Vec3::ZERO, Vec3::X * 3.0], Vec3::X * 0.9999);
        let b = blended_probes(&[Vec3::ZERO, Vec3::X * 3.0], Vec3::X * 1.0001);
        assert!((a[1] - b[1]).abs() < 0.001);
    }

    #[test]
    #[ignore = "manual CPU timing"]
    fn measure_probe_selection_cpu_cost() {
        use std::{hint::black_box, time::Instant};
        let probes: Vec<_> = (0..24)
            .map(|i| Vec3::new((i % 6) as f32 * 5.0, (i / 6) as f32 * 5.0, 0.0))
            .collect();
        let n = 1_000_000;
        let start = Instant::now();
        for i in 0..n {
            black_box(nearest_probe(
                black_box(&probes),
                black_box(Vec3::new((i % 100) as f32 * 0.1, 4.0, 1.0)),
            ));
        }
        let nearest = start.elapsed();
        let start = Instant::now();
        for i in 0..n {
            black_box(blended_probes(
                black_box(&probes),
                black_box(Vec3::new((i % 100) as f32 * 0.1, 4.0, 1.0)),
            ));
        }
        eprintln!(
            "24 probes, {n} selections: nearest {nearest:?}, blended {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn an_object_reads_the_nearest_probe() {
        let probes = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
        ];
        assert_eq!(nearest_probe(&probes, Vec3::new(1.0, 1.0, 0.0)), Some(0));
        assert_eq!(nearest_probe(&probes, Vec3::new(9.0, 2.0, 1.0)), Some(1));
        assert_eq!(nearest_probe(&probes, Vec3::new(9.0, 8.0, 1.0)), Some(2));
        assert_eq!(nearest_probe(&[], Vec3::ZERO), None);
    }

    #[test]
    fn the_reflection_multiplier_defaults_to_one() {
        let mut floats = std::collections::BTreeMap::new();
        assert_eq!(reflection_mult(&floats), 1.0);
        floats.insert("mml_fSpecularReflectionMult".to_owned(), 0.25);
        assert_eq!(reflection_mult(&floats), 0.25);
    }

    #[test]
    fn placed_nodes_include_every_node_with_its_world_transform() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let child = node([2.0, 0.0, 0.0], IDENTITY_Q, None, vec![]);
        let roots = [node([1.0, 0.0, 0.0], [0.0, 0.0, h, h], None, vec![child])];
        let placed = placed_nodes(&roots, Mat4::IDENTITY);
        assert_eq!(placed.len(), 2);
        assert_close(
            placed[1].0.transform_point3(Vec3::ZERO),
            Vec3::new(1.0, 2.0, 0.0),
        );
    }

    #[test]
    fn scene_bounds_use_world_transforms() {
        let vertex = |x: f32| Vertex {
            position: [x, 0.0, 0.0],
            tangent: [0.0; 4],
            ..Vertex::default()
        };
        let draw = Draw {
            transform: Mat4::from_translation(Vec3::new(0.0, 5.0, 0.0)),
            vertices: vec![vertex(-1.0), vertex(1.0)],
            indices: vec![0, 1, 0],
            diffuse: MISSING_TEXTURE,
            lightmap: None,
            lit: false,
            material: String::new(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: DEFAULT_FALLOFF,
            reflection: DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        };
        let scene = Scene::new(Vec::new(), vec![draw]);
        assert_close(scene.bounds.min, Vec3::new(-1.0, 5.0, 0.0));
        assert_close(scene.bounds.max, Vec3::new(1.0, 5.0, 0.0));
        assert!(Scene::new(Vec::new(), Vec::new()).bounds.min.x > f32::MAX);
    }

    /// Releasing the geometry keeps every draw's bounds as they were, and drops the vertices.
    #[test]
    fn released_draws_keep_their_bounds() {
        let vertex = |x: f32, y: f32| Vertex {
            position: [x, y, 1.0],
            tangent: [0.0; 4],
            ..Vertex::default()
        };
        let draw = |transform: Mat4, vertices: Vec<Vertex>| Draw {
            transform,
            vertices,
            indices: vec![0, 0, 0],
            diffuse: 0,
            lightmap: None,
            lit: false,
            material: String::new(),
            influences: None,
            cutout: false,
            fade: false,
            keep_near: false,
            plant_wind: [0.0; 4],
            terrain: false,
            terrain_blend: None,
            surface: Surface::Opaque,
            water: WaterParams::default(),
            eye: [0.0; 4],
            falloff: DEFAULT_FALLOFF,
            reflection: DEFAULT_REFLECTION,
            cast_shadow: true,
            receive_shadow: true,
            normal: None,
            specular: None,
            relief: None,
            emissive: None,
        };
        let mut scene = Scene::new(
            Vec::new(),
            vec![
                draw(
                    Mat4::from_translation(Vec3::new(10.0, 0.0, 0.0)),
                    vec![vertex(0.0, 0.0), vertex(2.0, 3.0)],
                ),
                draw(Mat4::IDENTITY, Vec::new()),
            ],
        );
        let before: Vec<Option<Aabb>> = (0..2).map(|i| scene.draw_bounds(i)).collect();
        assert_eq!(before[1], None, "a draw without vertices has no bounds");
        let first = before[0].expect("the first draw has bounds");
        assert_eq!(first.min, Vec3::new(10.0, 0.0, 1.0));
        assert_eq!(first.max, Vec3::new(12.0, 3.0, 1.0));

        scene.release_geometry();
        let after: Vec<Option<Aabb>> = (0..2).map(|i| scene.draw_bounds(i)).collect();
        assert_eq!(before, after);
        assert!(scene
            .draws
            .iter()
            .all(|d| d.vertices.is_empty() && d.indices.is_empty()));
    }
}
