// Forward pipeline for the model viewer.
//
// The diffuse texture is the material's mml_tDiffuse. A lightmapped surface (mml_tLightmap, from
// a room's atlas) is lit by the irradiance in `fs_main`: the atlas RGB, the sun gated by the atlas
// alpha, and the scene's ambient. Meshes without a lightmap get simple directional shading from
// their normals.
//
// Point lights (`camera.point_*`, the placed models' lights and the effects' near the eye) add their
// colour to the directional shading of the draws without a lightmap, see `point_lights`. Particles
// are a separate pipeline (`particles.rs`), drawn after the translucent draws.
//
// Skinned meshes use `vs_skinned`, a second pipeline with the same fragment stage. Its vertices
// come from two buffers: the vertex attributes at locations 0 to 3, and the influences at 4 and
// 5. The palette is one matrix per bone, `world_anim(bone) * inverse_bind(bone)`, so a bone
// matrix maps a bind-pose vertex to its animated position. The skin matrix is the weighted sum
// of the four bones, and the model transform applies after it.
//
// Surfaces (`object.ids.y`, see `Surface::code`):
// - opaque (0): written with depth, alpha 1 (alpha-tested with `object.flags.z`). A card with
//   `flags.z` 2 (a tree card, see `trees.rs`) is also dithered out when it is near the camera; 3 (real tree
//   geometry) sways like a card and is not dithered.
// - water (1): the diffuse slot is the normal map. Three scrolled normal layers in world space, a
//   fresnel mix of a reflected sky and the water body (see `water`), and the water's alpha.
// - sky (2): a textured dome, not fogged.
// - sky shader (6): a dome of `Sky.mat`: the physical sky of the area's atmosphere (`sky_dome`, see `sky.rs`),
//   with the sun or moon disc, not fogged.
// - clouds (5): the cloud layer of a dome (`clouds`), alpha blended before everything else that is.
// - additive (3): added to the frame, so the fog fades it towards black.
// - translucent (4): alpha blended with the diffuse alpha.
//
// Fog (`camera.fog`) is the area's atmosphere (`static1.vsh/psh`, `ch1.psh`, decoded in pass 246): the
// fragment keeps the transmittance `max(exp(-(density * d)^2), 1 - cap)` of its colour and takes the
// rest from the fog colour (`AtmoFogColor`). `d` is the distance from the eye to the point, not the
// depth in front of the camera.
//
// Colour: the textures and the lighting are used as stored, the way the Dragon Age shaders use
// them (they do no gamma conversion). With `ORIGINS_SRGB=1` (`camera.fog_params.z`) the textures
// and lightmaps are decoded from sRGB, the lighting is done in linear light, and the output is
// encoded back to sRGB.

struct Camera {
    view_proj: mat4x4<f32>,
    // xyz: unit direction towards the sun.
    sun_to: vec4<f32>,
    // rgb: sun colour.
    sun_color: vec4<f32>,
    // rgb: ambient irradiance. w: optional hair and beard shading.
    ambient: vec4<f32>,
    // x: lightmap RGB multiplier. y: directional baked detail. z: highlight shoulder. w: display-space exposure gain.
    lightmap: vec4<f32>,
    // rgb: fog colour. w: fog density.
    fog: vec4<f32>,
    // x: fog cap. y: time in seconds. z: 1 for sRGB decode and encode.
    fog_params: vec4<f32>,
    // xyz: unit direction from the scene towards the camera.
    view_dir: vec4<f32>,
    // The sun's view-projection of the near (0) and far (1) partition (see `shadow.rs`).
    shadow_vp: array<mat4x4<f32>, 2>,
    // A point is in the far partition where dot(split.xyz, p) + split.w > 0.
    split: vec4<f32>,
    // x: 1 when the sun's shadows are on. y: how much the shadow darkens the lightmap RGB.
    shadow_params: vec4<f32>,
    interior_shadow_light: vec4<f32>,
    local_shadow_info: vec4<f32>,
    // x: emitter radius in metres, y: select the higher sample count.
    local_shadow_soft: vec4<f32>,
    // xyz: the position of each point light, w: its radius. The lights are the scene's placed ones
    // and the effects' that the frame's draws picked (see `frame_lights` in `gpu.rs`).
    point_pos: array<vec4<f32>, 256>,
    // rgb: the colour of each point light. w: the light's bits, 1 for a domain 1 light (the character
    // rig), 2 for a static one (see `light_applies`).
    point_color: array<vec4<f32>, 256>,
    // x: point-light count. y: diagnostic suppression of character diffuse probe and ambient.
    // z: optional close-up skin indirect-shadow approximation. w: skin scatter (2 for dialogue, 1 for optional cinematic).
    point_count: vec4<f32>,
    // rgb: the sun colour of dynamic objects. w: 1 when the area has a light probe.
    char_sun: vec4<f32>,
    // The light probe's quadratic forms (red, green, blue).
    probe: array<mat4x4<f32>, 3>,
    // xyz: camera position. w: optional cinematic eye catchlight enabled.
    eye: vec4<f32>,
    // The sky shaders' constants (`sky.rs`): `sky.psh`'s c0 to c4, the fog rows (c8, c9 of `sky.psh`,
    // c9 and c10 of `clouds.psh`), the cloud parameters (c7, c8 of `clouds.psh`), the direction to the
    // sun (w: the size of its disc) and the disc's axes.
    sky_c: array<vec4<f32>, 5>,
    sky_fog: array<vec4<f32>, 2>,
    sky_cloud: array<vec4<f32>, 2>,
    sky_sun: vec4<f32>,
    sky_right: vec4<f32>,
    sky_up: vec4<f32>,
    // x: the object tag a point light is restricted to (0: it lights every object it reaches).
    point_owner: array<vec4<f32>, 256>,
    // The irradiance matrices (red, green, blue) of each light probe of the scene, in order.
    probe_sh: array<mat4x4<f32>, 72>,
    actor_contacts: array<vec4<f32>, 16>,
    // XY projection per metre of height, floor Z, and the exact picking ID.
    actor_shadow_projection: array<vec4<f32>, 16>,
    probe_rooms: array<array<vec4<f32>, 3>, 24>,
    wind: vec4<f32>,
    wind_space: vec4<f32>,
    water_wind: vec4<f32>,
    water_reflection_vp: mat4x4<f32>,
    water_reflection: vec4<f32>,
    ground_wetness: vec4<f32>,
    activity: vec4<f32>,
    finish_flags: vec4<f32>,
    brushes: array<vec4<f32>,4>,
    ripples: array<vec4<f32>,8>,
}

// The point lights' light on a directional-lit surface is scaled by this (a guess: the game's
// lights are not measured against the sun, so 1 takes their colour as stored).
const POINT_LIGHT_GAIN: f32 = 1.0;
// How many point lights light one surface, per kind (see `point_lights`): the engine hands a draw
// one dynamic light and three static ones (`FUN_0046a4e0` sets the counts 2 and 3, and the pixel
// shaders `static1.psh`, `ch1.psh`, `prop1.psh` and `weapon1.psh` read one of the two dynamic slots, c9
// and c11, and the three static ones, c0, c5 and c7).
const MAX_STATIC_LIGHTS: u32 = 3u;

struct Object {
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
    // x: directional shading on. y: lightmap multiply on. z: alpha-tested (1), or alpha-tested and
    // faded near the camera (2). w: highlighted.
    flags: vec4<f32>,
    // x: the object id the picking pass writes. y: the surface code.
    ids: vec4<u32>,
    // The water constants of a water draw, from its material (`WaterParams` in scene.rs): rows 0 to
    // 2 are the layers' (scroll x, scroll y, tiling), row 3 the layer weights, and row 4 the
    // fresnel exponent, reflection strength, specular power and vertex alpha exponent. A flowing
    // river (`ids.z` 1 on a water draw) has two more rows of foam layers (scroll xy, tiling zw)
    // and the water mask's row (rows 5 to 7, `mml_vVSHWaterDiffuseParams`, `...AlphaMaskParams`).
    water: array<vec4<f32>, 8>,
    // x: 1 for a terrain piece blended from its palette (`terrain_blend`). y: the object tag of the
    // draw (0 for none; an owned point light lights only the draws with its tag). z: 1 for a draw of
    // the "character" category (see `light_applies`). w: unused.
    tflags: vec4<f32>,
    // The terrain blend's constants: rows 0 and 1 are `mml_mUVScaleValues` (the tile repeat of the
    // eight palette tiles), rows 2 to 9 the eight `mml_vSpecularColor` entries (rgb, glossiness).
    terrain: array<vec4<f32>, 10>,
    // The remote material of the draw (`mml_vRMPSettings`, see `remote_weight`): row 0 is the
    // decal's tint (rgb) and the tint's alpha, row 1 the opacity, the fresnel falloff, the invert
    // flag and 1 when the draw has a decal.
    remote: array<vec4<f32>, 2>,
    // The eye constants of an eye (`Draw::eye`): x the cornea's exponent, y its intensity, z the iris's
    // exponent, w its intensity. Zero for other draws.
    eye: vec4<f32>,
    // The character falloff constants (`mml_vFalloffParams`): z and w scale the specular term (see
    // `character_specular`).
    falloff: vec4<f32>,
    // x: the light probe the draw reads, one more than its index (0: the area's average, `camera.probe`).
    // y: the gain on the specular mask's colour (the baked texture holds colour / gain). z:
    // `mml_fSpecularReflectionMult`, the scale of the probe's cube map. w: 1 for a draw that does not
    // sample the sun's shadow maps (ReceiveRuntimeShadow 0, see `sun_visibility`).
    probe: vec4<f32>,
    // The point lights the draw takes, one more than their index (0: none), or all 0xffffffff for
    // every light of the frame (see `light_at`).
    lights: vec4<u32>,
    // Second probe (one-based) and its contribution to character lighting.
    probe_blend: array<vec4<f32>, 6>,
    probe_blended_sh: array<mat4x4<f32>, 3>,
    // Metal: xy is the cross-grain UV axis, z the strength, w the mixed-atlas reflectance floor.
    metal: vec4<f32>,
    // Microfiber sheen: strength, inverse roughness, authored skin-mask presence.
    cloth_sheen: vec4<f32>,
    // Authored plant root relative to the draw, inverse height, peak sway and phase.
    plant_wind: vec4<f32>,
}

const SURFACE_EYELASH: u32 = 10u;
const SURFACE_SKIN: u32 = 7u;
const SURFACE_WRINKLE: u32 = 8u;
const SURFACE_SKIN_WRINKLE: u32 = 9u;
const SURFACE_WATER: u32 = 1u;
const SURFACE_SKY: u32 = 2u;
const SURFACE_ADDITIVE: u32 = 3u;
const SURFACE_CLOUDS: u32 = 5u;
const SURFACE_SKY_SHADER: u32 = 6u;

// The colour of the water body, before the light is added. A guess: the game's body is the
// vertex colour times a sky in-scatter, whose constants are not in the install (see NOTES). Lit by
// a fixed level and the sun, not by the scene's ambient, which is dark indoors and would make the
// water black.
const WATER_BODY: vec3<f32> = vec3<f32>(0.10, 0.36, 0.42);

// The alpha of the vertex colour in a water surface. The game multiplies it into the alpha and the
// bump, but the village lake's stored values are not opacities (see NOTES), and the C++ overwrites
// them with 1. So the water is opaque where the alpha term is 1.

// The largest reflection the water shows, per channel. The game reflects a cube map that is not in
// the install, so the reflection is a sky gradient, and this cap keeps it from whitening the surface
// at grazing angles, where the fresnel term is near one. A guess.
const WATER_REFLECTION_CAP: f32 = 0.45;

// A tree card (`flags.z` 2) is dithered out between these depths in metres, from none at the far
// one to all at the near one, so a card in the camera's way does not fill the view.
const CARD_FADE_NEAR: f32 = 5.0;
const CARD_FADE_FAR: f32 = 14.0;

@group(0) @binding(0) var<uniform> camera: Camera;
// The sun's depth maps, one layer per partition, and the comparison sampler for them. Only the main
// pass binds these; the shadow pass renders into the maps with the camera group without them.
@group(0) @binding(1) var shadow_maps: texture_depth_2d_array;
@group(0) @binding(2) var shadow_sampler: sampler_comparison;
@group(0) @binding(3) var local_shadow_maps: texture_depth_2d_array;
@group(0) @binding(4) var water_reflection_tex: texture_2d<f32>;

@group(1) @binding(0) var<uniform> object: Object;
@group(1) @binding(1) var diffuse_tex: texture_2d<f32>;
@group(1) @binding(2) var lightmap_tex: texture_2d<f32>;
@group(1) @binding(3) var tex_sampler: sampler;
// The normal map of a draw (its diffuse when it has none; `object.ids.z` says whether to read it).
@group(1) @binding(4) var normal_tex: texture_2d<f32>;
// The specular mask of a draw (its diffuse when it has none; `object.ids.w` says whether to read it).
@group(1) @binding(5) var specular_tex: texture_2d<f32>;

// The terrain blend's masks (`terrain1.psh`: smpMaskV, smpMaskA, smpMaskA2). For a terrain draw the
// diffuse slot is the palette atlas and the normal slot the palette of normal maps.
@group(1) @binding(6) var mask_v_tex: texture_2d<f32>;
@group(1) @binding(7) var mask_a_tex: texture_2d<f32>;
@group(1) @binding(8) var mask_a2_tex: texture_2d<f32>;

// The decal of the draw's remote material (`smpRemoteMaterialDecal`): an effect texture, bound for
// every draw (a white texel when the draw has none, `object.remote[1].w` 0).
@group(3) @binding(0) var decal_tex: texture_2d<f32>;
@group(3) @binding(1) var decal_sampler: sampler;

@group(2) @binding(0) var<storage, read> palette: array<mat4x4<f32>>;
// The cube maps of the scene's light probes, six layers each (`smpCubemap0`, the engine's
// `EnvironmentMap`), and their sampler.
@group(2) @binding(1) var probe_cubes: texture_cube_array<f32>;
@group(2) @binding(2) var probe_sampler: sampler;
@group(2) @binding(3) var rain_shelter: texture_2d<f32>;

struct VertexIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv0: vec2<f32>,
    @location(3) uv1: vec2<f32>,
    @location(6) tangent: vec4<f32>,
}

struct SkinIn {
    @location(4) joints: vec4<u32>,
    @location(5) weights: vec4<f32>,
}

struct VertexOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv0: vec2<f32>,
    @location(2) uv1: vec2<f32>,
    @location(3) world: vec3<f32>,
    // The distance in front of the camera, for the fog.
    @location(4) depth: f32,
    // The tangent in world space, with its handedness in w.
    @location(5) tangent: vec4<f32>,
    // A terrain piece's point lights, evaluated per vertex as `Terrain2.vsh` does and interpolated:
    // the static light's term (colour 1) and the dynamic light's (colour 2). Zero for other draws.
    @location(6) vertex_static: vec3<f32>,
    @location(7) vertex_dynamic: vec3<f32>,
    @location(8) bind_world: vec3<f32>,
    // static1.vsh computes the room specular falloff at each vertex.
    @location(9) room_falloff: f32,
    @location(10) terrain_local0: vec3<f32>,
    @location(11) terrain_local1: vec3<f32>,
    // Water uses the otherwise unused tangent input for authored colour.
    @location(12) water_color: vec4<f32>,
}

fn room_vertex_falloff(world: vec3<f32>, normal: vec3<f32>) -> f32 {
    let to_eye = camera.eye.xyz - world;
    if (object.falloff.z <= 1e-4 || dot(to_eye, to_eye) < 1e-12) {
        return 0.0;
    }
    let x = clamp((object.falloff.z - dot(normal, normalize(to_eye))) / object.falloff.z, 0.0, 1.0);
    return object.falloff.w * x * x * (3.0 - 2.0 * x);
}

// Keep the world-space gust bands matched to Wind::gust_at for outdoor particles.
fn gust_at(position: vec2<f32>) -> f32 {
    if (camera.wind_space.w < 0.5) {
        return 1.0;
    }
    let direction = camera.wind_space.xy;
    let across = vec2<f32>(-direction.y, direction.x);
    let phase = dot(position, direction * 0.24 + across * 0.072)
        - camera.wind.w * 0.9 + camera.wind_space.z;
    let wave = 0.5 + 0.5 * cos(phase);
    let squared = wave * wave;
    return 0.52 + 1.65 * squared * squared;
}

fn static_vertex(v: VertexIn) -> VertexOut {
    var out: VertexOut;
    var world = object.model * vec4<f32>(v.position, 1.0);
    // SpeedTree and procedural ground cover store their motion in uv1. Ordinary
    // plant meshes keep their lightmap coordinates and derive sway from height.
    let plant = object.plant_wind.z > 0.0;
    if (object.flags.z > 1.5 || plant) {
        var sway = vec2<f32>(0.0);
        var weight = v.uv1.x;
        if (camera.wind.z != 0.0 && any(camera.wind.xy != vec2<f32>(0.0))) {
            let phase = select(v.uv1.y, object.plant_wind.w, plant);
            if (plant) {
                let root = object.model[3].z + object.plant_wind.x;
                let height = clamp((world.z - root) * object.plant_wind.y, 0.0, 1.0);
                weight = object.plant_wind.z * height * height;
            }
            let flow = camera.wind.xy * gust_at(world.xy);
            let bend = 0.68 + 0.22 * sin(2.0 * camera.wind.w + phase);
            let flutter = 0.12 * sin(4.1 * camera.wind.w + phase * 3.0 + world.x + world.y);
            sway = flow * bend + vec2<f32>(-flow.y, flow.x) * flutter;
        } else if (camera.wind.z == 0.0 && object.flags.z < 4.5 && !plant) {
            // Preserve the legacy SpeedTree sway when shared outdoor wind is disabled.
            let t = camera.fog_params.y;
            let gust = 0.7 * sin(t * 1.3 + v.uv1.y) + 0.3 * sin(t * 0.47 + v.uv1.y * 0.6) + 0.3;
            let flutter = 0.25 * sin(t * 4.1 + v.uv1.y * 3.0 + world.x + world.y);
            sway = gust * vec2<f32>(0.9, 0.44) + flutter * vec2<f32>(-0.44, 0.9);
        }
        world = vec4<f32>(world.xy + weight * sway, world.z, 1.0);
        if (camera.activity.x > 0.0 && (plant || object.flags.z > 4.5)) {
            var push = vec2<f32>(0.0);
            for (var i=0u; i<u32(camera.activity.x); i++) {
                let d = world.xyz - camera.brushes[i].xyz;
                let dist = length(d.xy);
                let falloff = (1.0-smoothstep(0.1,0.65,dist)) * smoothstep(0.01,0.16,d.z) * (1.0-smoothstep(0.7,1.3,d.z));
                push += d.xy / max(0.065, dist) * falloff;
            }
            let rooted = select(clamp(weight*14.0,0.0,1.0), clamp((world.z-object.model[3].z-object.plant_wind.x)*object.plant_wind.y,0.0,1.0),plant);
            world = vec4<f32>(world.xy + push * (0.18*rooted/max(1.0,length(push))), world.z, 1.0);
        }
    }
    out.clip = project_world(world);
    out.normal = (object.normal_matrix * vec4<f32>(v.normal, 0.0)).xyz;
    out.tangent = vec4<f32>((object.normal_matrix * vec4<f32>(v.tangent.xyz, 0.0)).xyz, v.tangent.w);
    out.water_color = v.tangent;
    out.uv0 = v.uv0;
    out.uv1 = v.uv1;
    out.world = world.xyz;
    out.bind_world = (object.model * vec4<f32>(v.position, 1.0)).xyz;
    out.depth = out.clip.w;
    out.vertex_static = vec3<f32>(0.0);
    out.vertex_dynamic = vec3<f32>(0.0);
    out.room_falloff = 0.0;
    out.terrain_local0 = vec3<f32>(0.0);
    out.terrain_local1 = vec3<f32>(0.0);
    if (object.flags.y > 0.5 && object.flags.y < 1.5 && (object.ids.w & 1u) != 0u) {
        out.room_falloff = room_vertex_falloff(world.xyz, out.normal);
    }
    // A terrain piece (flags.y 2) takes its point lights in the vertex stage (`Terrain2.vsh`: one
    // static light, c0 and c1, and the dynamic one, c9 and c11, `cos^2` falloff times N.L of the
    // vertex normal), so a light smaller than the mesh's triangles reaches the vertices near it only.
    if (object.flags.y > 1.5 && camera.shadow_params.z < 0.5 && dot(out.normal, out.normal) > 1e-12) {
        let lights = point_lights_split(world.xyz, normalize(out.normal), false, 1u);
        out.vertex_static = lights.stat;
        out.vertex_dynamic = lights.dynamic_light;
        out.terrain_local0 = terrain_local_light(world.xyz, normalize(out.normal), camera.local_shadow_info.x, camera.local_shadow_info.z);
        out.terrain_local1 = terrain_local_light(world.xyz, normalize(out.normal), camera.local_shadow_info.y, camera.local_shadow_info.w);
    }
    return out;
}

@vertex
fn vs_main(v: VertexIn) -> VertexOut {
    return static_vertex(v);
}

@vertex
fn vs_sky(v: VertexIn) -> VertexOut {
    var out = static_vertex(v);
    // sky.vsh writes z = w, so the dome is behind world geometry at any distance.
    out.clip.z = out.clip.w;
    return out;
}

fn skinned_vertex(v: VertexIn, s: SkinIn) -> VertexOut {
    let skin = s.weights.x * palette[s.joints.x]
        + s.weights.y * palette[s.joints.y]
        + s.weights.z * palette[s.joints.z]
        + s.weights.w * palette[s.joints.w];
    var out: VertexOut;
    let world = object.model * (skin * vec4<f32>(v.position, 1.0));
    out.clip = project_world(world);
    out.normal = (object.normal_matrix * (skin * vec4<f32>(v.normal, 0.0))).xyz;
    out.tangent = vec4<f32>((object.normal_matrix * (skin * vec4<f32>(v.tangent.xyz, 0.0))).xyz, v.tangent.w);
    out.water_color = v.tangent;
    out.uv0 = v.uv0;
    out.uv1 = v.uv1;
    out.world = world.xyz;
    out.bind_world = (object.model * vec4<f32>(v.position, 1.0)).xyz;
    out.depth = out.clip.w;
    out.vertex_static = vec3<f32>(0.0);
    out.vertex_dynamic = vec3<f32>(0.0);
    out.room_falloff = 0.0;
    out.terrain_local0 = vec3<f32>(0.0);
    out.terrain_local1 = vec3<f32>(0.0);
    return out;
}

@vertex
fn vs_skinned(v: VertexIn, s: SkinIn) -> VertexOut {
    return skinned_vertex(v, s);
}

@vertex
fn vs_actor_shadow(v: VertexIn, s: SkinIn) -> VertexOut {
    var out = skinned_vertex(v, s);
    for (var i = 0u; i < 16u; i++) {
        let projection = camera.actor_shadow_projection[i];
        if (projection.w <= 0.0) { break; }
        if (object.ids.x == u32(projection.w)) {
            let height = clamp(out.world.z - projection.z, 0.0, 3.0);
            let pos = out.world + vec3<f32>(height * projection.xy, 0.0);
            out.clip = project_world(vec4<f32>(pos, 1.0));
            return out;
        }
    }
    out.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    return out;
}

// A hovered object is tinted a little towards the highlight colour, and `fs_main` adds a flat-colour rim at its
// silhouette, so the player sees what a click would pick. GUESSED look: the exe's `charhighlight`
// pass (`charhighlight.psh`: `oC0 = g_vOccludedColor`, state `charhighlight.sta`: no depth test, stencil equal 0)
// is a flat-colour silhouette of the parts the scene hides, which needs a stencil pass the port does not run.
const HIGHLIGHT_COLOUR: vec3<f32> = vec3<f32>(0.35, 0.95, 1.0);
// `flags.w` carries two things: 2 when the object is highlighted, plus the room's fog of war (0 to 1, see
// `room_fog`). So it is highlighted from 1.5 up.
fn is_highlighted() -> bool {
    return object.flags.w >= 1.5;
}
// The fog of war of the room the draw belongs to: 0 in a room a party member is in, 0.7 in a room seen before, 1 in
// one never seen (the targets of the exe's room renderer `0x5d2150`, faded in over 0.7 s by the play view).
fn room_fog() -> f32 {
    return object.flags.w - select(0.0, 2.0, is_highlighted());
}
// How much of its light a fully fogged room keeps off. GUESSED: the exe's use of the fog value is unread; a
// darkening towards black is the visible effect of "unseen" in the game.
const FOG_OF_WAR_DARKEN: f32 = 0.75;
fn highlight(color: vec3<f32>) -> vec3<f32> {
    if (is_highlighted()) {
        return mix(color, HIGHLIGHT_COLOUR, 0.12);
    }
    return color;
}

// Texture colours into the space the lighting is done in.
fn decode(c: vec3<f32>) -> vec3<f32> {
    if (camera.fog_params.z > 0.5) {
        return pow(c, vec3<f32>(2.2));
    }
    return c;
}

// Lit colour out to the display, and the fog on top of it.
//
// `alpha` is the output alpha. The fog keeps `transmittance` of the colour and takes the rest
// from the fog colour, except that a sky is not fogged and an additive surface fades to black.
// Integrate only the scattering component of the area's existing fog. A single
// comparison per sample keeps this cheaper than the full surface shadow filter.
fn air_light(world: vec3<f32>) -> vec3<f32> {
    if (camera.finish_flags.y < 0.5 || camera.shadow_params.x != 1.0 ||
        camera.water_reflection.y < 0.0 || camera.fog.w<=0.0 || camera.fog_params.x<=0.0) {
        return vec3<f32>(0.0);
    }
    let ray=world-camera.eye.xyz;
    let d=max(length(ray),0.001);
    let step=ray*(min(1.0,42.0/d)/6.0);
    let g=max(dot(ray/d,normalize(camera.sun_to.xyz)),0.0);
    let phase=0.15+0.85*g*g*g*g;
    var sum=0.0;
    for (var i=0; i<6; i++) {
        let p=camera.eye.xyz+step*(f32(i)+0.5);
        let layer=select(0u,1u,dot(camera.split.xyz,p)+camera.split.w>0.0);
        let h=camera.shadow_vp[layer]*vec4<f32>(p,1.0);
        let q=h.xyz/h.w;
        if (max(abs(q.x),abs(q.y))<=1.0 && q.z>=0.0 && q.z<=1.0) {
            let uv=vec2<f32>(0.5)+q.xy*vec2<f32>(0.5,-0.5);
            sum+=textureSampleCompareLevel(shadow_maps,shadow_sampler,uv,layer,q.z);
        }
    }
    let density=camera.fog.w*min(d,42.0);
    let fog=min(1.0-exp(-density*density),camera.fog_params.x);
    return camera.sun_color.rgb*(0.055*fog*phase*sum);
}

fn finish(lit: vec3<f32>, surface: u32, dist: f32, alpha: f32) -> vec4<f32> {
    var color = lit;
    if (camera.fog_params.z > 0.5) {
        color = pow(max(lit, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
    }
    // Compress bright surface highlights before the normalized color target clips them.
    // Map the peak channel, then scale RGB together to retain coloured light and material hue.
    if (camera.lightmap.z > 0.5 && surface != SURFACE_ADDITIVE) {
        color *= camera.lightmap.w;
        let peak = max(color.r, max(color.g, color.b));
        let knee = 0.66;
        if (peak > knee && camera.finish_flags.x < 0.5) {
            let above = peak - knee;
            let mapped = knee + above / (1.0 + above / (1.0 - knee));
            color *= mapped / peak;
        }
    }
    if (surface == SURFACE_SKY) {
        return vec4<f32>(color, 1.0);
    }
    let x = camera.fog.w * dist;
    let transmittance = max(exp(-x * x), 1.0 - camera.fog_params.x);
    if (surface == SURFACE_ADDITIVE) {
        return vec4<f32>(color * transmittance * alpha, 1.0);
    }
    return vec4<f32>(mix(camera.fog.rgb, color, transmittance), alpha);
}

// A normal map's x and y, from a texel with x in alpha and y in green (DXT5nm).
fn normal_xy(texel: vec4<f32>) -> vec2<f32> {
    return vec2<f32>(texel.a, texel.g) * 2.0 - 1.0;
}

// The sky a water surface reflects, from the fog colour (the horizon) to a deeper blue overhead.
// Stands in for the game's cube map (see `WATER_REFLECTION_CAP`).
fn reflected_sky(r: vec3<f32>) -> vec3<f32> {
    let horizon = camera.fog.rgb;
    let zenith = vec3<f32>(0.10, 0.20, 0.36);
    return mix(horizon, zenith, sqrt(clamp(r.z, 0.0, 1.0)));
}

// A normal map texel as a tilt: the x and y offsets, and the z offset from the up vector (zero when
// the normal is up), as the game's `water0` shader forms them.
fn normal_offset(texel: vec4<f32>) -> vec3<f32> {
    let n = normal_xy(texel);
    return vec3<f32>(n, sqrt(max(1.0 - dot(n, n), 0.0)) - 1.0);
}

// Water, as the game's `water0` pixel shader (decoded from `water0.psh.fxo`, the constants from the
// village lake's material `lak100d_water_12`):
// - three normal-map layers, sampled at the world xy with each layer's tiling and scroll, are
//   weighted by the material's layer weights and added to the up vector. The normal is that sum,
//   normalised;
// - the fresnel is `0.98 (1 - N.V)^p + 0.02` with the material's exponent p, and 0 where N.V < 0;
// - the body is lit by the sun, and the reflection is the sky plus a specular sun glint (N.H)^n,
//   scaled by the material's reflection strength, and capped so it cannot whiten the surface;
// - the colour is the body mixed with the reflection by the fresnel, and the alpha is the vertex
//   alpha's power mixed towards one by the fresnel.
fn water(f: VertexOut) -> vec4<f32> {
    let t = camera.fog_params.y;
    // A flowing river (`waterflowing0`) scrolls its layers along the mesh's own uv, so the water runs
    // down the river's length; a still water scrolls in world xy.
    let flowing = object.ids.z != 0u;
    var base = f.world.xy;
    if (flowing) {
        base = f.uv0;
    }
    let layer0 = base * object.water[0].z + t * object.water[0].xy;
    let layer1 = base * object.water[1].z + t * object.water[1].xy;
    let layer2 = base * object.water[2].z + t * object.water[2].xy;
    let weights = object.water[3].xyz;
    var tilt = normal_offset(textureSample(diffuse_tex, tex_sampler, layer0)) * weights.x
        + normal_offset(textureSample(diffuse_tex, tex_sampler, layer1)) * weights.y
        + normal_offset(textureSample(diffuse_tex, tex_sampler, layer2)) * weights.z;
    var bed = vec3<f32>(1.0, 0.0, 0.0);
    var bed_weight = 0.0;
    let enhanced = object.tflags.w > 0.0;
    if (enhanced) {
        let size = vec2<f32>(textureDimensions(mask_v_tex));
        let inset = 0.5 / size;
        let sample = textureSampleLevel(mask_v_tex, tex_sampler, clamp(f.uv1, inset, 1.0 - inset), 0.0);
        bed = sample.rgb;
        let edge = min(f.uv1, 1.0 - f.uv1) * size;
        let coverage = smoothstep(0.0, 1.5, min(edge.x, edge.y));
        bed_weight = coverage * smoothstep(0.15, 0.90, bed.b);
        let speed = length(camera.water_wind.xy);
        let direction = camera.water_wind.xy / max(1e-4, speed);
        let across = vec2<f32>(-direction.y, direction.x);
        // Offset two crossing wave trains with a slower wave, so ripples form patches
        // rather than equally spaced lines. Keep the authored flow on rivers.
        let t_wind = camera.water_wind.w;
        let broad = sin(dot(f.world.xy, across * 0.84 + direction * 0.29) - t_wind * 0.56);
        let wave1 = (direction + across * 0.38) * 0.935;
        let wave2 = (direction - across * 0.66) * 0.835;
        let phase1 = dot(f.world.xy, wave1 * 13.4) - t_wind * 4.2 + broad * 1.7;
        let phase2 = dot(f.world.xy, wave2 * 9.1) - t_wind * 3.1 - broad * 1.1;
        let aa = 1.0 - smoothstep(vec2<f32>(0.75), vec2<f32>(3.14159), fwidth(vec2<f32>(phase1, phase2)));
        let exposure = mix(camera.water_wind.z, bed.g, coverage * sample.a);
        let breeze = exposure * speed * gust_at(f.world.xy);
        tilt += vec3<f32>(breeze * (wave1 * sin(phase1) * 0.078 * aa.x + wave2 * sin(phase2) * 0.052 * aa.y), 0.0);
    }
    for (var i=0u; i<u32(camera.activity.y); i++) {
        let ring = camera.ripples[i];
        let offset = f.world.xy-ring.xy;
        let r = length(offset);
        let age = ring.w;
        let crest = r - age*1.32;
        if (abs(f.world.z-ring.z)<0.12 && abs(crest)<0.36) {
            let wave = sin(crest*31.0) * (1.0-smoothstep(0.0,0.36,abs(crest)));
            tilt += vec3<f32>(offset/max(0.05,r)*wave*0.52*(1.0-age),0.0);
        }
    }
    // The game's sum is the up vector, counted three times, plus the tilt, normalised. It scales the
    // tilt by the square root of the validated vertex alpha (one when unavailable).
    let n = normalize(vec3<f32>(0.0, 0.0, 3.0) + tilt * sqrt(f.water_color.a));

    let view = normalize(select(camera.view_dir.xyz, camera.eye.xyz - f.world, enhanced));
    let sun = normalize(camera.sun_to.xyz);
    let ndv = dot(n, view);
    let wp = object.water[4];

    var fresnel = 0.98 * pow(1.0 - clamp(ndv, 0.0, 1.0), wp.x) + 0.02;
    if (ndv < 0.0) {
        fresnel = 0.0;
    }

    let reflected = reflect(-view, n);
    let half_vec = normalize(view + sun);
    let ndl = dot(n, sun);
    var spec = 0.0;
    if (ndl >= 0.0) {
        spec = pow(max(dot(n, half_vec), 0.0), wp.z);
    }
    // The reflected cube map of the nearest probe (`water0.psh`: `texld smpCubemap0` along the
    // reflection), else the sky gradient that stands in for it.
    var sky = vec3<f32>(0.0);
    var live_weight = 0.0;
    if (camera.water_reflection.y > 0.0 && abs(f.world.z - camera.water_reflection.x) < 0.07) {
        let p = camera.water_reflection_vp * vec4<f32>(f.world, 1.0);
        let projected = (p.xy / max(p.w, 1e-4)) * vec2<f32>(0.5, -0.5) + 0.5;
        let uv = projected + n.xy * vec2<f32>(0.075, -0.075);
        let edge = min(uv, 1.0 - uv);
        live_weight = smoothstep(0.0, 0.035, min(edge.x, edge.y)) * camera.water_reflection.y;
        if (live_weight > 0.0) {
            let viewport = camera.water_reflection.zw;
            let half_texel = 0.5 / vec2<f32>(textureDimensions(water_reflection_tex));
            let lookup = clamp(uv * viewport, half_texel, viewport - half_texel);
            sky = decode(textureSampleLevel(water_reflection_tex, probe_sampler, lookup, 0.0).rgb);
        }
    }
    if (live_weight < 1.0) {
        var baked = reflected_sky(reflected);
        let probe_index = u32(object.probe.x + 0.5);
        if (probe_index > 0u) {
            // Water spans multiple layouts, so read the probe in angular coordinates.
            let lod = select(0.0, 0.75, enhanced);
            baked = decode(textureSampleLevel(probe_cubes, probe_sampler, reflected, probe_index - 1u, lod).rgb);
        }
        sky = mix(baked, sky, live_weight);
    }
    let reflection = min(
        wp.y * (sky + camera.sun_color.rgb * spec),
        vec3<f32>(WATER_REFLECTION_CAP),
    );

    let lit = vec3<f32>(0.75) + camera.sun_color.rgb * (0.6 * max(ndl, 0.0));
    let body = WATER_BODY * lit * f.water_color.rgb;
    let color = mix(body, reflection, fresnel);
    let alpha = clamp(mix(pow(f.water_color.a, wp.w), 1.0, fresnel), 0.0, 1.0);
    var authored = vec4<f32>(color * alpha, alpha);
    var filtered = authored;
    if (bed_weight > 0.0) {
        // Keep the background contribution to the blend: near the bank most light comes
        // from the bed. A longer path through the water increases absorption.
        let optical_depth = 4.0 * bed.r / max(0.33, abs(ndv));
        let absorption = 1.0 - exp(-optical_depth * 1.42);
        let water_body = (1.0 - fresnel) * absorption;
        filtered = vec4<f32>(body * water_body + reflection * fresnel, water_body + fresnel);
    }
    if (flowing) {
        // `waterflowing0.psh`: two scrolled foam layers (`mml_tDecal`, kept in the normal slot) are
        // added where both are opaque, the sum is weighted by the water mask's alpha
        // (`mml_tWaterMask`, the specular slot) and the surface is as opaque as that weight, at least
        // the material's `mat_vPSHWaterParams` w.
        let foam_a = textureSample(normal_tex, tex_sampler, base * object.water[5].zw + t * object.water[5].xy);
        let foam_b = textureSample(normal_tex, tex_sampler, base * object.water[6].zw + t * object.water[6].xy);
        let foam_alpha = foam_a.a * foam_b.a;
        let mask = textureSample(specular_tex, tex_sampler, base * object.water[7].zw + t * object.water[7].xy).a;
        let lit_color = color + (foam_a.rgb + foam_b.rgb) * foam_alpha;
        let weight = clamp(0.5 * (1.0 + max(1.0, foam_alpha)) * mask, 0.0, 1.0);
        let river_alpha = max(object.water[3].w, weight);
        authored = vec4<f32>(lit_color * weight * river_alpha, river_alpha);
        if (bed_weight > 0.0) {
            let foam = clamp(foam_alpha * weight, 0.0, 1.0);
            let clarity = river_alpha * (1.0 - foam);
            filtered = vec4<f32>(filtered.rgb * clarity + (foam_a.rgb + foam_b.rgb) * 0.5 * foam,
                                 filtered.a * clarity + foam);
        }
    }
    let result = mix(authored, filtered, bed_weight);
    let water=finish(result.rgb / max(result.a, 1e-4), SURFACE_WATER, distance(f.world, camera.eye.xyz), result.a);
    return vec4<f32>(water.rgb+air_light(f.world),water.a);
}

// Whether a fading card is dithered out at this fragment. The card is kept where the threshold of
// a 4x4 ordered (Bayer) pattern on the screen is below the card's opacity at its depth, which is
// none at `CARD_FADE_NEAR` and all at `CARD_FADE_FAR`.
fn card_faded(f: VertexOut) -> bool {
    // Close bushes can cover the speaker and flicker across the focal plane
    // as they sway. Only cull foreground plant cutouts in dialogue shots.
    if (camera.activity.w > 0.0 && (object.flags.z > 2.5 || object.plant_wind.z > 0.0)
        && f.depth < camera.activity.w * 0.90) {
        return true;
    }
    if (object.flags.z < 1.5 || object.flags.z > 2.5) {
        return false;
    }
    var bayer = array<f32, 16>(0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    let p = vec2<u32>(f.clip.xy) & vec2<u32>(3u, 3u);
    let threshold = (bayer[p.y * 4u + p.x] + 0.5) / 16.0;
    return threshold >= smoothstep(CARD_FADE_NEAR, CARD_FADE_FAR, f.depth);
}

// The normal of a surface with its normal map applied. The map is DXT5nm (x in alpha, y in green, see
// `normal_xy`); the binormal is cross(n, t) times the tangent's handedness. A surface with no tangent
// keeps its normal. The handedness is by the convention of the tangent data (not checked against the
// engine: see NOTES).
fn mapped_normal(n: vec3<f32>, tangent: vec4<f32>, texel: vec4<f32>) -> vec3<f32> {
    return mapped_normal_xy(n, tangent, normal_xy(texel));
}

// The same for a tangent-space normal given by its x and y.
fn mapped_normal_xy(n: vec3<f32>, tangent: vec4<f32>, xy: vec2<f32>) -> vec3<f32> {
    let t = tangent.xyz - n * dot(n, tangent.xyz);
    if (dot(t, t) < 1e-12) {
        return n;
    }
    let tn = normalize(t);
    let bn = cross(n, tn) * tangent.w;
    let z = sqrt(max(1.0 - dot(xy, xy), 0.0));
    return normalize(tn * xy.x + bn * xy.y + n * z);
}

// The eye's highlight, the main term of `eye0.psh` (`scene::eye_highlight` is its CPU form). The
// cornea's normal is the vertex normal (the install's cornea map is flat), the iris's is the mapped
// one. The vertex stage's distance fade (1 - min(d / 4, 1)^4) scales both. Called only for an eye draw.
fn eye_highlight(f: VertexOut, alpha: f32) -> f32 {
    let to_eye = camera.eye.xyz - f.world;
    let view = normalize(to_eye);
    let cornea_n = normalize(f.normal);
    var iris_n = cornea_n;
    if (object.ids.z == 1u) {
        iris_n = mapped_normal(cornea_n, f.tangent, textureSample(normal_tex, tex_sampler, f.uv0));
    }
    let t = min(length(to_eye) * 0.25, 1.0);
    let fade = 1.0 - t * t * t * t;
    let cornea = alpha * object.eye.y * pow(max(dot(cornea_n, view), 0.0), object.eye.x);
    let iris = (1.0 - alpha) * object.eye.w * pow(max(dot(iris_n, view), 0.0), object.eye.z);
    // The optional close-up catchlight is lit by the same sun and selected point lights as the
    // scene. It fades with distance, and only runs in dialogue/cutscene views.
    var catchlight = 0.0;
    if (camera.eye.w > 0.5 && camera.fog_params.w > 0.5 && length(to_eye) < 3.0) {
        let sun = camera.sun_to.xyz;
        if (dot(sun, sun) > 1e-8) {
            let l = normalize(sun);
            let half_dir = l + view;
            if (dot(half_dir, half_dir) > 1e-8 && dot(cornea_n, l) > 0.0) {
                let brightness = max(max(camera.char_sun.r, camera.char_sun.g), camera.char_sun.b);
                catchlight = brightness * pow(max(dot(cornea_n, normalize(half_dir)), 0.0), 80.0);
            }
        }
        for (var k = 0u; k < light_slots(); k++) {
            let at = light_at(k);
            if (at < 0 || !light_applies(u32(at))) { continue; }
            let i = u32(at);
            let to_light = camera.point_pos[i].xyz - f.world;
            let d = length(to_light);
            let radius = camera.point_pos[i].w;
            if (d < 1e-3 || d >= radius) { continue; }
            let l = to_light / d;
            let half_dir = l + view;
            if (dot(half_dir, half_dir) < 1e-8 || dot(cornea_n, l) <= 0.0) { continue; }
            let color = camera.point_color[i].rgb;
            let brightness = max(max(color.r, color.g), color.b);
            let attenuation = cos(1.5707964 * d / radius);
            catchlight = max(catchlight, brightness * local_visibility(i, f.world) * attenuation * attenuation *
                pow(max(dot(cornea_n, normalize(half_dir)), 0.0), 80.0));
        }
        catchlight = 0.10 * alpha * min(catchlight, 1.0) * (1.0 - smoothstep(1.5, 3.0, length(to_eye)));
    }
    return fade * (cornea + iris) + catchlight;
}

// This constant is selected when the renderer creates the shader module.
const MATERIAL_REFLECTIONS = false;

struct SpecularLobe {
    exponent: f32,
    peak: f32,
    lod: f32,
}

@diagnostic(off, derivative_uniformity)
fn specular_lobe(mask: vec4<f32>, n: vec3<f32>, strength: f32) -> SpecularLobe {
    let authored = 1.0 + 255.0 * mask.a;
    if (!MATERIAL_REFLECTIONS) {
        return SpecularLobe(authored, 1.0, max((1.0 - authored / 255.0) * 9.0, 0.0));
    }

    // Preserve RGB reflectance and the ranking of authored gloss. Give weak reflectors a
    // wider lobe, and fold normal variation across the pixel into the same roughness.
    let dx = dpdx(n);
    let dy = dpdy(n);
    let variance = min(0.025, 0.25 * (dot(dx, dx) + dot(dy, dy)));
    let reflectance = max(max(mask.r, mask.g), mask.b) * strength;
    let matte = 1.0 - smoothstep(0.04, 0.40, reflectance);
    let roughness2 = min(1.0, 2.0 / (authored + 2.0) + variance + 0.014 * matte);
    let exponent = max(1.0, 2.0 / roughness2 - 2.0);
    // Scale the peak as the lobe widens, to keep a blurry highlight from gaining energy.
    let peak = (exponent + 2.0) / (authored + 2.0);
    let lod = max((1.0 - exponent / 255.0) * 9.0, 0.0);
    return SpecularLobe(exponent, peak, lod);
}

fn probe_ray(world: vec3<f32>, ray: vec3<f32>, probe: u32) -> vec3<f32> {
    if (MATERIAL_REFLECTIONS) {
        let room = camera.probe_rooms[probe];
        let lo = room[0].xyz;
        let hi = room[1].xyz;
        if (room[0].w != 0.0) {
            let bounded = clamp(world, lo, hi);
            let outside = abs(world - bounded);
            let weight = 1.0 - smoothstep(0.0, 0.35, max(outside.x, max(outside.y, outside.z)));
            if (weight > 0.0) {
                let far_wall = select(lo, hi, ray >= vec3<f32>(0.0));
                let nonzero = abs(ray) > vec3<f32>(1e-5);
                let distance = select(vec3<f32>(1e6), abs(far_wall - bounded) / max(abs(ray), vec3<f32>(1e-5)), nonzero);
                let exit = min(distance.x, min(distance.y, distance.z));
                let corrected = bounded + ray * exit - room[2].xyz;
                if (dot(corrected, corrected) > 1e-8) {
                    return mix(ray, normalize(corrected), weight);
                }
            }
        }
    }
    return ray;
}

fn sample_probe(world: vec3<f32>, ray: vec3<f32>, probe: u32, lod: f32) -> vec3<f32> {
    return decode(textureSampleLevel(probe_cubes, probe_sampler, probe_ray(world, ray, probe), probe, lod).rgb);
}

fn metal_grain(f: VertexOut, n: vec3<f32>, tangent: vec4<f32>, mask: vec4<f32>, albedo: vec3<f32>) -> vec4<f32> {
    if (object.metal.z <= 0.0 || abs(tangent.w) < 0.5) { return vec4<f32>(0.0); }
    var amount = object.metal.z;
    if (object.metal.w > 0.0) {
        // Mixed weapon and armour atlases contain leather, wood and gems. Only give
        // high-reflectance, glossy, metal-like pixels the directional lobe.
        let reflectance = max(max(mask.r, mask.g), mask.b);
        let spec_chroma = reflectance - min(min(mask.r, mask.g), mask.b);
        let albedo_max = max(max(albedo.r, albedo.g), albedo.b);
        let albedo_chroma = (albedo_max - min(min(albedo.r, albedo.g), albedo.b)) / max(albedo_max, 0.04);
        amount *= smoothstep(object.metal.w, object.metal.w + 0.16, reflectance)
            * smoothstep(0.10, 0.24, mask.a)
            * (1.0 - smoothstep(0.045, 0.20, spec_chroma))
            * (1.0 - smoothstep(0.14, 0.33, albedo_chroma));
    }
    // Fade tiny lobes before their extra probe taps alias at long distance.
    amount *= 1.0 - smoothstep(7.0, 15.0, f.depth);
    let gn = normalize(f.normal);
    let t = tangent.xyz - gn * dot(gn, tangent.xyz);
    if (amount <= 0.001 || dot(t, t) < 1e-12) { return vec4<f32>(0.0); }
    let u = normalize(t);
    let v = cross(gn, u) * sign(tangent.w);
    let axis = u * object.metal.x + v * object.metal.y;
    let projected = axis - n * dot(n, axis);
    if (dot(projected, projected) < 1e-12) { return vec4<f32>(0.0); }
    return vec4<f32>(normalize(projected), amount);
}

// An anisotropic Phong distribution compatible with the existing authored exponent.
// Reciprocal stretch keeps sqrt((nu + 1)(nv + 1)) unchanged. Masking removes
// the specular contribution as the light or view slips under the surface.
fn metal_glint(n: vec3<f32>, view: vec3<f32>, light: vec3<f32>, exponent: f32, grain: vec4<f32>) -> f32 {
    if (grain.w == 0.0) {
        return pow(max(dot(n, normalize(view + light)), 0.0), exponent);
    }
    let nl = dot(n, light);
    let nv = dot(n, view);
    let sum = view + light;
    if (min(nl, nv) <= 0.0 || dot(sum, sum) < 1e-12) { return 0.0; }
    let h = normalize(sum);
    let nh = clamp(dot(n, h), 0.0, 1.0);
    let u = dot(h, grain.xyz);
    let v = dot(h, cross(n, grain.xyz));
    let stretch = 1.0 + 1.7 * grain.w;
    let p = (exponent + 1.0) * ((u * u) / stretch + (v * v) * stretch)
        / max(u * u + v * v, 1e-12) - 1.0;
    let visibility = smoothstep(0.0, 0.23, nl) * smoothstep(0.0, 0.23, nv);
    return pow(nh, max(p, 0.01)) * visibility;
}

fn metal_probe(f: VertexOut, ray: vec3<f32>, probe: u32, n: vec3<f32>, lobe: SpecularLobe, grain: vec4<f32>) -> vec3<f32> {
    let centre = sample_probe(f.world, ray, probe, lobe.lod);
    if (grain.w == 0.0) { return centre; }
    // The source cubemap is filtered isotropically. Two additional samples
    // along the broad axis approximate an elliptical footprint.
    let spread = grain.w * 1.4 * inverseSqrt(lobe.exponent + 2.0);
    let offset = spread * grain.xyz;
    let a = normalize(ray + offset);
    let b = normalize(ray - offset);
    let above = smoothstep(0.0, 0.12, dot(n, ray));
    let wa = smoothstep(0.0, 0.12, dot(n, a)) * 0.25;
    let wb = smoothstep(0.0, 0.12, dot(n, b)) * 0.25;
    return above * (centre * (1.0 - wa - wb)
        + sample_probe(f.world, a, probe, lobe.lod) * wa
        + sample_probe(f.world, b, probe, lobe.lod) * wb);
}

// The specular term of a character, as `ch1notnt.psh` forms it (decoded from its bytecode, see NOTES).
// The mask's RGB is the intensity and its alpha the exponent, 1 + 255 A. The lights are the sun's colour
// and the point lights (`char_sun`, `point_pos`), each times (N.H)^p where N.L is positive, summed three
// times over (`mad r4, r4, 3, r7`). The vertex stage falloff scales the sum (see below; was read wrongly in pass 4): 1.5 smoothstep(0.4, 1,
// 1 - N.V) of the geometric normal (`char1.vsh`), so the grazing parts shine more. The reflection of
// `smpCubemap0` is not added (the MAO names no cube map).
fn character_specular(
    f: VertexOut, n: vec3<f32>, mask: vec4<f32>, grain: vec4<f32>, sun: vec3<f32>, sun_color: vec3<f32>,
) -> vec3<f32> {
    var view = normalize(camera.view_dir.xyz);
    var sun_visibility = 1.0;
    if (grain.w > 0.0) {
        view = normalize(camera.eye.xyz - f.world);
        sun_visibility = material_sun_visibility(f.world);
    }
    let lobe = specular_lobe(mask, n, object.probe.y);
    let exponent = lobe.exponent;
    var light = vec3<f32>(0.0);
    if (dot(n, sun) >= 0.0) {
        light += sun_color * sun_visibility * metal_glint(n, view, sun, exponent, grain);
    }
    for (var k = 0u; k < light_slots(); k++) {
        let at = light_at(k);
        if (at < 0 || !light_applies(u32(at))) {
            continue;
        }
        let i = u32(at);
        let to = camera.point_pos[i].xyz - f.world;
        let r = camera.point_pos[i].w;
        let d2 = dot(to, to);
        if (d2 >= r * r) {
            continue;
        }
        let d = sqrt(d2);
        let l = to / max(d, 1e-3);
        if (dot(n, l) < 0.0) {
            continue;
        }
        let c = cos(1.5707964 * d / r);
        let visibility = local_visibility(i, f.world);
        light += camera.point_color[i].rgb * (c * c) * visibility * metal_glint(n, view, l, exponent, grain);
    }
    // The probe's cube map, read along the reflection of the view in the shading normal at the level
    // the mask's alpha (the glossiness) picks, times `mml_fSpecularReflectionMult` (`ch1.psh`: `texldl
    // smpCubemap0`, `mul c27.x`, then added to the three-fold lights before the specular colour).
    var gn = n;
    if (dot(f.normal, f.normal) > 1e-12) {
        gn = normalize(f.normal);
    }
    // `char1.vsh`: `w * smoothstep(sat((z - N.V) / z))` with z and w the third and fourth
    // components of `mml_vFalloffParams` (1.5 and 1.5 for the armour of the install). Pass 295: the
    // port had used the first component (0.6) for z, which is zero for every surface facing the eye.
    var facing = 0.0;
    if (object.falloff.z > 1e-4) {
        facing = clamp((object.falloff.z - dot(gn, view)) / object.falloff.z, 0.0, 1.0);
    }
    let falloff = object.falloff.w * facing * facing * (3.0 - 2.0 * facing);
    // The cube map's term is multiplied by the mask, the probe's gain and the falloff below, so it is
    // read only where that product can be non-zero (a fetch for nothing otherwise).
    var cube = vec3<f32>(0.0);
    let probe_index = u32(object.probe.x + 0.5);
    if (probe_index > 0u && object.probe.y * falloff != 0.0 && any(mask.rgb != vec3<f32>(0.0))) {
        let to_eye = normalize(camera.eye.xyz - f.world);
        let r = reflect(-to_eye, n);
        let primary = probe_index - 1u;
        if (object.probe_blend[primary / 4u][primary % 4u] == 1.0) {
            cube = metal_probe(f, r, primary, n, lobe, grain);
        } else {
            for (var i = 0u; i < 24u; i++) {
                let weight = object.probe_blend[i / 4u][i % 4u];
                if (weight > 0.0) {
                    cube += metal_probe(f, r, i, n, lobe, grain) * weight;
                }
            }
        }
        cube *= object.probe.z;
    }
    return mask.rgb * object.probe.y * (3.0 * light * lobe.peak + cube) * falloff;
}

// The room evaluates diffuse and specular together, sharing the light direction and
// attenuation. Indexed draws already contain three static lights and one dynamic;
// the unbounded fallback retains the same diffuse-size ranking as point_lights_split.
struct RoomLights {
    diffuse: vec3<f32>,
    shine: vec3<f32>,
}

fn room_lights(f: VertexOut, n: vec3<f32>, mask: vec4<f32>, s: f32, lm_alpha: f32, grain: vec4<f32>) -> RoomLights {
    let eye = camera.eye.xyz - f.world;
    let has_spec = dot(eye, eye) >= 1e-12 && f.room_falloff != 0.0 && object.probe.y != 0.0
        && any(mask.rgb != vec3<f32>(0.0));
    var view = vec3<f32>(0.0);
    let lobe = specular_lobe(mask, n, object.probe.y);
    let exponent = lobe.exponent;
    var sun_glint = vec3<f32>(0.0);
    if (has_spec) {
        view = normalize(eye);
        if (any(camera.sun_color.rgb != vec3<f32>(0.0))) {
            let sun = normalize(camera.sun_to.xyz);
            if (dot(n, sun) >= 0.0) {
                sun_glint = camera.sun_color.rgb * metal_glint(n, view, sun, exponent, grain);
            }
        }
    }
    var best = array<vec3<f32>, MAX_STATIC_LIGHTS>();
    var best_glints = array<vec3<f32>, MAX_STATIC_LIGHTS>();
    var best_sizes = array<f32, MAX_STATIC_LIGHTS>();
    var stat = vec3<f32>(0.0);
    var stat_glint = vec3<f32>(0.0);
    var dynamic_light = vec3<f32>(0.0);
    var dynamic_glint = vec3<f32>(0.0);
    var dynamic_size = 0.0;
    let indexed = object.lights.x != 0xffffffffu;
    if (dot(n, n) >= 1e-12) {
        let nn = normalize(n);
        for (var k = 0u; k < light_slots(); k++) {
            let at = light_at(k);
            if (at < 0 || !light_applies(u32(at))) { continue; }
            let i = u32(at);
            let to = camera.point_pos[i].xyz - f.world;
            let radius = camera.point_pos[i].w;
            let d2 = dot(to, to);
            if (d2 >= radius * radius) { continue; }
            let d = sqrt(d2);
            let l = to / max(d, 0.001);
            let ndl = dot(nn, l);
            if (ndl <= 0.0) { continue; }
            let attenuation = cos(1.5707964 * d / radius);
            let light = camera.point_color[i].rgb * (ndl * attenuation * attenuation);
            let size = light.r + light.g + light.b;
            // A zero diffuse size was not retained by the previous ranking.
            if (size <= 0.0) { continue; }
            let visibility = local_visibility(i, f.world);
            var glint = vec3<f32>(0.0);
            if (has_spec) {
                var glint_vis = visibility;
                if (grain.w > 0.0 && object.probe.w > 0.5 && object.flags.x < 0.5) {
                    glint_vis = material_local_visibility(i, f.world);
                }
                if (glint_vis > 0.0) {
                    glint = camera.point_color[i].rgb * (POINT_LIGHT_GAIN * attenuation * attenuation)
                        * metal_glint(n, view, l, exponent, grain) * glint_vis;
                }
            }
            if ((u32(camera.point_color[i].w + 0.5) & 2u) != 0u) {
                if (indexed) {
                    stat += light * visibility;
                    stat_glint += glint;
                } else {
                    var weakest = 0u;
                    for (var j = 1u; j < MAX_STATIC_LIGHTS; j++) {
                        if (best_sizes[j] < best_sizes[weakest]) { weakest = j; }
                    }
                    if (size > best_sizes[weakest]) {
                        best_sizes[weakest] = size;
                        best[weakest] = light * visibility;
                        best_glints[weakest] = glint;
                    }
                }
            } else if (indexed || size > dynamic_size) {
                dynamic_size = size;
                dynamic_light = light * visibility;
                dynamic_glint = glint;
            }
        }
    }
    if (!indexed) {
        for (var j = 0u; j < MAX_STATIC_LIGHTS; j++) {
            stat += best[j];
            stat_glint += best_glints[j];
        }
    }
    let diffuse = stat * POINT_LIGHT_GAIN * (lm_alpha * s) + dynamic_light * POINT_LIGHT_GAIN;
    var shine = vec3<f32>(0.0);
    if (has_spec) {
        var cube = vec3<f32>(0.0);
        let probe_index = u32(object.probe.x + 0.5);
        if (probe_index > 0u && object.probe.z != 0.0) {
            cube = metal_probe(f, reflect(-view, n), probe_index - 1u, n, lobe, grain)
                * object.probe.z;
        }
        var masked_glint = (sun_glint + stat_glint) * s * max(lm_alpha, 0.2);
        if (grain.w > 0.0) {
            masked_glint = sun_glint * (min(s, material_sun_visibility(f.world)) * lm_alpha)
                + stat_glint * (s * max(lm_alpha, 0.2));
        }
        shine = mask.rgb * object.probe.y * f.room_falloff
            * (3.0 * (masked_glint + dynamic_glint) * lobe.peak + cube);
    }
    return RoomLights(diffuse, shine);
}

// The palette atlas is two columns by four rows of tiles, each 0.375 x 0.1875 of the atlas inside its
// cell of 0.5 x 0.25, offset by (0.0625, 0.03125): `mml_vPalette_parameters` and
// `mml_vPalette_dimensions`, which every terrain MAO of the install repeats.
// The eye distance beyond which a terrain piece skips its normal maps (the low-LOD variant).
const TERRAIN_LOW_LOD: f32 = 45.0;
const PALETTE_TILE: vec2<f32> = vec2<f32>(0.375, 0.1875);
const PALETTE_CELL: vec2<f32> = vec2<f32>(0.5, 0.25);
const PALETTE_ORIGIN: vec2<f32> = vec2<f32>(0.0625, 0.03125);

struct TerrainTexel {
    // rgb: the blended albedo. a: the specular mask (the palette's alpha, blended).
    albedo: vec4<f32>,
    // The blended tangent-space normal's x and y.
    normal_xy: vec2<f32>,
    // rgb: the specular colour of the tiles weighted by the masks, a: the glossiness.
    spec: vec4<f32>,
    cavity: f32,
}

// The weight of tile `k` in the masks A (tiles 0 to 3) and A2 (4 to 7).
fn terrain_weight(k: u32, a: vec4<f32>, a2: vec4<f32>) -> f32 {
    if (k < 4u) {
        return a[k];
    }
    return a2[k - 4u];
}

struct HeightField {
    base: vec2<f32>,
    scale: vec2<f32>,
    dx: vec2<f32>,
    dy: vec2<f32>,
    levels: vec2<f32>,
    tiled: bool,
}

fn relief_height(map: texture_2d<f32>, uv: vec2<f32>, field: HeightField) -> f32 {
    let coord = select(uv, fract(uv), field.tiled) * field.scale + field.base;
    let height = textureSampleGrad(map, tex_sampler, coord, field.dx, field.dy).r;
    return clamp((height - field.levels.x) * field.levels.y, 0.0, 1.0);
}

// Intersect the view ray with the authored height channel, interpolating the crossing.
fn trace_relief(
    map: texture_2d<f32>, uv: vec2<f32>, ray: vec2<f32>, field: HeightField,
) -> vec3<f32> {
    var surface = 1.0;
    var height = relief_height(map, uv + ray * 0.5, field);
    if (height >= 1.0 || dot(ray, ray) < 1e-10) {
        return vec3<f32>(uv + ray * (height - 0.5), height);
    }
    for (var i = 0; i < 4; i++) {
        let next_surface = surface - 0.25;
        let next_height = relief_height(map, uv + ray * (next_surface - 0.5), field);
        if (next_surface <= next_height) {
            let before = surface - height;
            let after = next_height - next_surface;
            let hit = mix(surface, next_surface, before / max(before + after, 1e-5));
            return vec3<f32>(uv + ray * (hit - 0.5), hit);
        }
        surface = next_surface;
        height = next_height;
    }
    return vec3<f32>(uv - ray * 0.5, height);
}

// The terrain's palette blend, as `terrain1.psh` forms it (decoded from the bytecode, see NOTES).
// The mask V holds three tile codes per texel, one per channel, a code being `2k / 15` for the tile
// `k` of the atlas (a 4-bit value `2k`; the shader takes it within 1/16 of that). The masks A and A2
// give the weight of each of the eight tiles; the weight of a texel's three tiles is the mask
// value of each, divided by their sum. Each tile repeats `mml_mUVScaleValues[k]` times over the
// piece, from the piece's first texture coordinates. The albedo, the normal map's x and y (DXT5nm)
// and the specular are blended with those weights. The code mask is read unfiltered: a filtered
// code is not a tile.
fn terrain_blend(f: VertexOut, dx: vec2<f32>, dy: vec2<f32>, detail: bool) -> TerrainTexel {
    let uv = f.uv0;
    let size = vec2<f32>(textureDimensions(mask_v_tex));
    let at = vec2<i32>(clamp(floor(uv * size), vec2<f32>(0.0), size - 1.0));
    let code = textureLoad(mask_v_tex, at, 0).rgb;
    let wa = textureSampleGrad(mask_a_tex, tex_sampler, uv, dx, dy);
    let wa2 = textureSampleGrad(mask_a2_tex, tex_sampler, uv, dx, dy);
    var tiles = array<u32, 3>();
    var weights = vec3<f32>(0.0);
    for (var i = 0; i < 3; i++) {
        let kf = clamp(round(code[i] * 7.5), 0.0, 7.0);
        let k = u32(kf);
        tiles[i] = k;
        if (abs(code[i] - kf * (2.0 / 15.0)) < 0.0625) {
            weights[i] = terrain_weight(k, wa, wa2);
        }
    }
    let total = weights.x + weights.y + weights.z;
    if (total > 1e-5) {
        weights = weights / total;
    } else {
        weights = vec3<f32>(1.0, 0.0, 0.0);
    }
    // Reweight only painted overlaps with measured relief. Never invent coverage
    // in a zero-weight layer. Fade toward the author's weights at distance.
    var reweighted = false;
    if (camera.finish_flags.z > 0.5 && object.water[7].x > 0.5 && f.depth < 30.0
        && max(weights.x,max(weights.y,weights.z)) < 0.998) {
        var height = vec3<f32>(0.5);
        for (var i=0; i<3; i++) {
            let k=tiles[i];
            let level=vec2<f32>(object.water[2u+k/4u][k%4u],object.water[4u+k/4u][k%4u]);
            if (weights[i]>0.0 && level.y>0.0 && object.water[k/4u][k%4u]>0.0) {
                let scale=object.terrain[k/4u][k%4u];
                let base=vec2<f32>(f32(k/4u),f32(k%4u))*PALETTE_CELL+PALETTE_ORIGIN;
                let field=HeightField(base,PALETTE_TILE,dx*(scale*PALETTE_TILE),dy*(scale*PALETTE_TILE),level,true);
                height[i]=relief_height(specular_tex,uv*scale,field);
                reweighted=true;
            }
        }
        if (reweighted) {
            let gain=1.0-smoothstep(14.0,30.0,f.depth);
            let adjusted=weights*exp2((height-vec3<f32>(0.5))*(gain*3.0));
            weights=adjusted/dot(adjusted,vec3<f32>(1.0));
        }
    }
    var albedo = vec4<f32>(0.0);
    var nxy = vec2<f32>(0.0);
    var cavity = 1.0;
    var view_ray = vec2<f32>(0.0);
    var near = 0.0;
    let mixed_relief = object.water[7].y > 0.5;
    if (object.water[7].x > 0.5 && f.depth < 20.0 && camera.water_reflection.y >= 0.0) {
        let n = normalize(f.normal);
        let tangent = f.tangent.xyz - n * dot(n, f.tangent.xyz);
        if (dot(tangent, tangent) > 1e-6) {
            let t = normalize(tangent);
            let b = cross(n, t) * f.tangent.w;
            let v = normalize(camera.eye.xyz - f.world);
            view_ray = vec2<f32>(dot(v, t), dot(v, b)) / max(dot(v, n), 0.20);
            near = 1.0 - smoothstep(10.0, 20.0, f.depth);
        }
    }
    for (var i = 0; i < 3; i++) {
        if (weights[i] <= 0.0) { continue; }
        let k = tiles[i];
        let scale = object.terrain[k / 4u][k % 4u];
        let cell = vec2<f32>(f32(k / 4u), f32(k % 4u));
        let base = cell * PALETTE_CELL + PALETTE_ORIGIN;
        var tile = uv * scale;
        let gx = dx * (scale * PALETTE_TILE);
        let gy = dy * (scale * PALETTE_TILE);
        if (near > 0.0 && weights[i] > select(0.50, 0.02, mixed_relief)) {
            let depth = object.water[k / 4u][k % 4u];
            let levels = vec2<f32>(object.water[2u + k / 4u][k % 4u], object.water[4u + k / 4u][k % 4u]);
            if (depth > 0.0 && levels.y > 0.0) {
                let strength = near * select(smoothstep(0.50, 0.85, weights[i]),
                    smoothstep(0.02, 0.40, weights[i]), mixed_relief);
                // Keep the authored amplitude. Normalising the height signal improves
                // the mortar contrast, but should not turn small rocks into deep steps.
                let ray = view_ray * (depth * scale / levels.y);
                let field = HeightField(base, PALETTE_TILE, gx, gy, levels, true);
                let out = trace_relief(specular_tex, tile,
                    strength * clamp(ray, vec2<f32>(-0.065), vec2<f32>(0.065)), field);
                tile = out.xy;
                // Recesses receive less diffuse light. The same mask tap keeps the mortar
                // shading in phase with the displaced colour and normal.
                let share = select(1.0, weights[i], mixed_relief);
                cavity -= share * 0.24 * strength * (1.0 - smoothstep(0.10, 0.58, out.z));
            }
        }
        let tile_uv = fract(tile) * PALETTE_TILE + base;
        albedo += weights[i] * textureSampleGrad(diffuse_tex, tex_sampler, tile_uv, gx, gy);
        if (detail && object.ids.z == 1u) {
            let n = textureSampleGrad(normal_tex, tex_sampler, tile_uv, gx, gy);
            nxy += weights[i] * vec2<f32>(n.a, n.g);
        }
    }
    var spec = vec4<f32>(0.0);
    for (var k = 0u; k < 8u; k++) {
        spec += terrain_weight(k, wa, wa2) * object.terrain[2u + k];
    }
    if (reweighted) {
        spec=weights.x*object.terrain[2u+tiles[0]]+weights.y*object.terrain[2u+tiles[1]]+weights.z*object.terrain[2u+tiles[2]];
    }
    var out: TerrainTexel;
    out.albedo = albedo;
    out.normal_xy = select(vec2<f32>(0.0), nxy * 2.0 - 1.0, detail && object.ids.z == 1u);
    out.spec = spec;
    out.cavity = cavity;
    return out;
}

// The engine's acos (`sky.psh`): a polynomial in |x| with the sign folded in.
fn acos_poly(x: f32) -> f32 {
    let a = abs(x);
    var r = ((-0.0187293 * a + 0.074261) * a - 0.212114) * a + 1.57073;
    r = r * sqrt(max(1.0 - a, 0.0));
    if (x < 0.0) {
        return 3.14159 - r;
    }
    return r;
}

// A fragment of a sky dome in the dome's own model space (the dome is centred on the eye and scaled
// uniformly, so this undoes the scale): `v0` of `sky.psh` and `clouds.psh`.
fn sky_local(f: VertexOut) -> vec3<f32> {
    let scale = max(length(object.model[0].xyz), 1e-6);
    return (f.world - camera.eye.xyz) / scale;
}

// atan(z^2 / (x^2 + y^2)): the elevation measure both sky shaders use for their haze and air mass.
fn sky_elevation(p: vec3<f32>) -> f32 {
    return atan(p.z * p.z / max(p.x * p.x + p.y * p.y, 1e-30));
}

// The scattering both sky shaders share: the sun's light scattered towards the eye by the air
// (Rayleigh with the phase `cos_phase`, Mie with the angle `cos_g`; `c0` to `c3`), before the
// extinction.
fn sky_scatter(cos_g: f32, cos_phase: f32) -> vec3<f32> {
    let c0 = camera.sky_c[0];
    let c1 = camera.sky_c[1];
    let c2 = camera.sky_c[2];
    let c3 = camera.sky_c[3];
    let den = pow(max(c0.x - c0.y * cos_g, 1e-6), 1.5);
    let mie = c2.xyz / den;
    let ray = c3.xyz * (cos_phase * cos_phase * 0.5 + 2.0);
    return (ray + mie) / c1.xyz * vec3<f32>(c1.w, c2.w, c3.w);
}

// The sky dome, as `sky.psh` (disassembled, see `sky.rs` for the constants and a CPU mirror): the
// sun's light scattered by the air (Rayleigh and Mie) with the extinction along an air mass that
// depends on the elevation and the angle to the sun, a haze towards the fog colour at the horizon
// (`AtmoFogColor`, `AtmoFogCap`, the angle 22532), and the sun or moon disc over it.
fn sky_dome(f: VertexOut) -> vec4<f32> {
    let local = sky_local(f);
    let dir = normalize(local);
    let c1 = camera.sky_c[1];
    let ext = c1.xyz;
    let c = cos(2.0 * sky_elevation(dir));
    let cos_g = dot(camera.sky_sun.xyz, dir);
    let gam = acos_poly(cos_g);
    let g2 = gam * gam;
    let glow = 1.0 - 25.0 * g2 / (25.0 * g2 + 1.0);
    let mass = (c * 0.09 + glow + 0.39) * 170000.0;
    let fext = vec3<f32>(1.0) - exp2(-(mass * mass) * ext * ext * 1.4427);
    let cs = clamp(cos_g, 0.0, 1.0);
    let lit = fext * sky_scatter(cs, cs);

    let fog = camera.sky_fog[0].xyz;
    let cap_term = camera.sky_fog[1].x;
    let haze = camera.sky_fog[1].z;
    var col = lit;
    if (haze * -0.63662 + 0.001 < 0.0) {
        let h = clamp(exp2(-(dir.z * dir.z * dir.z) / (haze * 0.063662) * 1.4427), 0.0, 1.0);
        col = lit + h * (1.0 - cap_term) * (fog - lit);
    }

    // The sun or moon disc: the texture at the dome's model-space position seen from the disc's axes,
    // with the border colour 0 outside (`Sky.sta`). Only the sun's side of the dome has it.
    let size = max(camera.sky_sun.w, 1e-3);
    let uv = vec2<f32>(
        dot(local, camera.sky_right.xyz) / size + 0.5,
        dot(local, camera.sky_up.xyz) / size + 0.5,
    );
    var body = vec3<f32>(0.0);
    let texel = textureSampleLevel(diffuse_tex, tex_sampler, uv, 0.0);
    if (all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0)) && cos_g > 0.0 && camera.sky_right.w != 2.0 && camera.sky_right.w != 3.0) {
        body = decode(texel.rgb) * texel.a * camera.sky_c[4].x;
    }
    let sky = body + col;
    return finish(select(clamp(sky, vec3<f32>(0.0), vec3<f32>(1.0)), sky, camera.lightmap.z > 0.5 || camera.finish_flags.x > 0.5), SURFACE_SKY, 0.0, 1.0);
}

// The cloud layer of a dome, as `clouds.psh`: two scrolled cloud textures and a noise, summed and
// thresholded (c7.x) into a density that gives the alpha `1 - base^density`, lit by the same
// scattering as the sky and tinted (c8.xyz), and faded to the fog colour towards the horizon.
fn clouds(f: VertexOut) -> vec4<f32> {
    let t = camera.fog_params.y;
    let c7 = camera.sky_cloud[0];
    let c8 = camera.sky_cloud[1];
    let uv = f.uv0;
    let a = textureSample(diffuse_tex, tex_sampler, uv * c7.w + vec2<f32>(0.0025 * t)).x;
    let b = textureSample(normal_tex, tex_sampler, uv * c8.w + vec2<f32>(0.004 * t)).x;
    let n = textureSample(specular_tex, tex_sampler, uv + vec2<f32>(0.001 * t)).x;
    let local = sky_local(f);
    let low = clamp((local.z / max(length(local), 1e-6) - 0.3) * -3.33333, 0.0, 1.0);
    let density = max(a + b + n - c7.x - 0.5 * low, 0.0);
    let base = max(c7.y + low * (1.2 - c7.y), 1e-6);
    let alpha = 1.0 - pow(base, density);

    // The colour is the sky's scattering towards the cloud's own direction, with the cloud's
    // density pushing it down by c7.z squared, and an extinction over the length of that vector.
    let p = vec3<f32>(local.xy, local.z - c7.z * c7.z * density);
    let len2 = dot(p, p);
    let dir = p * inverseSqrt(max(len2, 1e-12));
    let cos_g = dot(camera.sky_sun.xyz, dir);
    let scatter = sky_scatter(cos_g, cos_g);
    let ext = camera.sky_c[1].xyz;
    let fext = exp2(-len2 * ext * ext * 1.4427);
    let lit = scatter + (vec3<f32>(1.0) - scatter) * fext;

    let fog = camera.sky_fog[0].xyz;
    let fog_cap_term = camera.sky_fog[1].x;
    let haze = camera.sky_fog[1].z;
    let w = clamp(sky_elevation(local) / max(haze, 1e-6), 0.0, 1.0);
    let smooth_w = w * w * (3.0 - 2.0 * w);
    var color = fog + max(smooth_w, fog_cap_term) * (lit * c8.xyz - fog);
    if (camera.fog_params.z > 0.5) {
        color = pow(max(color, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
    }
    if (camera.sky_right.w == 1.0 || camera.sky_right.w == 3.0) {
        return vec4<f32>(color, 0.0);
    }
    return vec4<f32>(color, alpha);
}

// Whether the fragment stage alpha-tests (false for the opaque draws that are not alpha-tested).
override ALPHA_TEST: bool = true;
// Opaque lightmapped rooms (1) and palette terrain (2) can compile out
// character, water and transparency branches. Other pipelines keep runtime selection.
override BAKED: u32 = 0u;

// The texture coordinates of a relief-mapped surface (`static1_relief.psh`, `LOD1Relief`): a ray from
// the eye is marched through a height field (`mml_tReliefMap`, kept in the first mask slot) as deep as
// 0.05 uv at close range, fading to none between 2 and 9 m (`1 - smoothstep(2, 9, d)`). The shader's
// loop: six steps of a third of the ray's length from the top (height 1, half the offset
// forward) toward the base; a step that lands above the surface is taken, one that lands below is
// refused and the step halves. `object.tflags.w` is `mml_fReliefAspect` (0: no relief map). The
// diffuse, normal and specular maps are read at the result.
fn relief_uv(f: VertexOut) -> vec2<f32> {
    let generated = object.tflags.w == 1024.0;
    let aspect = select(object.tflags.w, 1.0, generated);
    if (aspect <= 0.0) {
        return f.uv0;
    }
    let fade = clamp((f.depth - 2.0) * 0.142857, 0.0, 1.0);
    let depth = 0.05 * select(1.0, 0.10, generated) * (1.0 - fade * fade * (3.0 - 2.0 * fade));
    let n = normalize(f.normal);
    let t = f.tangent.xyz - n * dot(n, f.tangent.xyz);
    if (depth <= 0.0 || dot(t, t) < 1e-12) {
        return f.uv0;
    }
    let tn = normalize(t);
    let bn = cross(n, tn) * f.tangent.w;
    let to_eye = normalize(camera.eye.xyz - f.world);
    let v = vec3<f32>(dot(to_eye, tn), dot(to_eye, bn), max(dot(to_eye, n), 0.05));
    let ray_depth = select(depth / v.z, min(depth / v.z, 0.015), generated);
    var r = vec2<f32>(v.x, v.y * aspect) * ray_depth;
    if (generated) {
        let bounds = object.water[7];
        let border = min(f.uv0 - bounds.xy, bounds.zw - f.uv0);
        // The maximum generated ray is 0.015 UV. Fade inside that distance so
        // no tap escapes the draw's rectangular UV island into an atlas neighbour.
        r *= clamp(min(border.x, border.y) / 0.015, 0.0, 1.0);
    }
    var uv = f.uv0 + r * 0.5;
    var step = vec3<f32>(r, 1.0) * (-1.0 / 3.0);
    var z = 1.0;
    for (var i = 0; i < 6; i = i + 1) {
        let p = vec3<f32>(uv + step.xy, z + step.z);
        let h = textureSampleLevel(mask_v_tex, tex_sampler, p.xy, 0.0).x;
        if (p.z >= h) {
            uv = p.xy;
            z = p.z;
        } else {
            step = step * 0.5;
        }
    }
    return uv;
}

// Some static vertex declarations omit a tangent. Reconstruct it from the UV and
// position gradients, including the handedness of mirrored charts.
fn relief_tangent(f: VertexOut, dx: vec2<f32>, dy: vec2<f32>) -> vec4<f32> {
    let world_dx = dpdx(f.world);
    let world_dy = dpdy(f.world);
    let n = normalize(f.normal);
    let tangent = f.tangent.xyz - n * dot(n, f.tangent.xyz);
    if (dot(tangent, tangent) > 1e-12 && abs(f.tangent.w) > 0.5) {
        return f.tangent;
    }
    let determinant = dx.x * dy.y - dx.y * dy.x;
    let u = (world_dx * dy.y - world_dy * dx.y) * sign(determinant);
    let v = (world_dy * dx.x - world_dx * dy.x) * sign(determinant);
    let t = u - n * dot(n, u);
    if (dot(t, t) <= 1e-20 || dot(v, v) <= 1e-20) {
        return vec4<f32>(0.0);
    }
    let tn = normalize(t);
    return vec4<f32>(tn, select(-1.0, 1.0, dot(cross(n, tn), v) >= 0.0));
}

fn material_surface_relief(f: VertexOut, tangent: vec4<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    if (f.depth >= 14.0 || camera.water_reflection.y < 0.0) {
        return vec3<f32>(f.uv0, 1.0);
    }
    let n = normalize(f.normal);
    let to_eye = normalize(camera.eye.xyz - f.world);
    let near = 1.0 - smoothstep(6.0, 14.0, f.depth);
    let levels = object.water[6].xy;
    var ray = vec2<f32>(0.0);
    if (abs(tangent.w) > 0.5) {
        let t = normalize(tangent.xyz - n * dot(n, tangent.xyz));
        let b = cross(n, t) * tangent.w;
        let view_ray = vec2<f32>(dot(to_eye, t), dot(to_eye, b) * object.tflags.w);
        ray = view_ray * (0.075 / (levels.y * max(dot(to_eye, n), 0.2)));
        ray = clamp(ray, vec2<f32>(-0.045), vec2<f32>(0.045)) * near;
        let bounds = object.water[7];
        let edge = max(min(f.uv0 - bounds.xy, bounds.zw - f.uv0), vec2<f32>(0.0));
        let fade = clamp(edge / max(abs(ray), vec2<f32>(1e-5)), vec2<f32>(0.0), vec2<f32>(1.0));
        ray *= min(fade.x, fade.y);
    }
    let field = HeightField(vec2<f32>(0.0), vec2<f32>(1.0), dx, dy, levels, false);
    let hit = trace_relief(mask_v_tex, f.uv0, ray, field);
    let contrast = smoothstep(1.0 / 255.0, 24.0 / 255.0, 1.0 / levels.y);
    let cavity = 1.0 - 0.24 * near * contrast * (1.0 - smoothstep(0.10, 0.58, hit.z));
    return vec3<f32>(hit.xy, cavity);
}

// A ray crossing can jump in UV space. Sample the same mip as the original
// surface footprint so the displaced material maps stay aligned.
fn sample_surface(
    map: texture_2d<f32>, uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>, relief: bool,
) -> vec4<f32> {
    if (relief) {
        return textureSampleGrad(map, tex_sampler, uv, dx, dy);
    }
    return textureSample(map, tex_sampler, uv);
}

// The fabric term interpolates toward a brighter fiber reflectance, so each
// light's reflected energy stays bounded by its incident irradiance.
fn fabric_reflectance(f: VertexOut, color: vec3<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    if (object.cloth_sheen.x <= 0.0 || f.depth >= 22.0) {
        return vec3<f32>(0.0);
    }
    let albedo = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0));
    var strength = object.cloth_sheen.x * (1.0 - smoothstep(12.0, 22.0, f.depth));
    if (object.cloth_sheen.z > 0.5) {
        let skin = textureSampleGrad(mask_a2_tex, tex_sampler, f.uv0, dx, dy).a;
        strength *= 1.0 - smoothstep(0.05, 0.78, skin);
    }
    return strength * (sqrt(albedo) - albedo);
}

// Charlie's sine distribution favors low half vectors. Use the bounded
// Ashikhmin visibility approximation in the legacy diffuse-light units.
// See Conty Estevez and Kulla, Production Friendly Microfacet Sheen BRDF (2017).
fn fabric_sun_weight(normal: vec3<f32>, view: vec3<f32>, light: vec3<f32>, nv: f32, nl: f32) -> f32 {
    let sum = light + view;
    if (nl <= 0.0 || dot(sum, sum) <= 1e-8) {
        return 0.0;
    }
    let nh = clamp(dot(normal, normalize(sum)), 0.0, 1.0);
    let inv_rough = object.cloth_sheen.y;
    let distribution = (2.0 + inv_rough) * 0.5 * pow(max(1.0 - nh * nh, 0.0), 0.5 * inv_rough);
    let visibility = 0.25 / max(nv + nl - nv * nl, 0.08);
    return min(distribution * visibility, 1.0);
}

fn fabric_lighting(
    f: VertexOut, n: vec3<f32>, reflectance: vec3<f32>, diffuse: vec3<f32>,
    sun: vec3<f32>, sun_direction: vec3<f32>,
) -> vec3<f32> {
    if (!any(reflectance > vec3<f32>(0.0)) || dot(f.normal, f.normal) < 1e-10) {
        return vec3<f32>(0.0);
    }
    // A mapped normal can perturb the lobe, but cannot light a surface from
    // behind or give a brightly lit rim on a back face.
    let geometric = normalize(f.normal);
    let normal = normalize(mix(geometric, n, 0.35));
    let eye = camera.eye.xyz - f.world;
    let view = eye * inverseSqrt(max(dot(eye, eye), 1e-8));
    let nv = clamp(dot(geometric, view), 0.0, 1.0);
    let grazing = (1.0 - nv) * (1.0 - nv) * smoothstep(0.0, 0.055, nv);
    var weighted = max(diffuse, vec3<f32>(0.0)) * (0.56 * grazing);
    if (dot(geometric, sun_direction) > 0.0 && any(sun > vec3<f32>(0.0))) {
        let nl = max(dot(normal, sun_direction), 0.0);
        let direct = fabric_sun_weight(normal, view, sun_direction, nv, nl);
        weighted += sun * (grazing * direct * material_sun_visibility(f.world));
    }
    return reflectance * weighted;
}

// All geometry passes interpret coverage with the same material reference.
fn coverage(alpha: f32, uv: vec2<f32>) -> f32 {
    // Hair0 and Hair0_Pass1 both sample the same packed DDS blue channel;
    // its authored mip chain must also be used for the depth and picking passes.
    if ((object.ids.y & 255u) == 11u || (object.ids.y & 255u) == 12u) {
        var packed_alpha = alpha;
        if ((object.ids.w & 1u) != 0u) {
            packed_alpha = textureSample(specular_tex, tex_sampler, uv).b;
        }
        return packed_alpha * object.water[7].w;
    }
    return alpha;
}

fn alpha_rejected(alpha: f32) -> bool {
    let code = object.ids.y;
    if ((code & 256u) != 0u) {
        let reference = f32((code >> 9u) & 255u) / 255.0;
        return select(alpha < reference, alpha <= reference, (code & 131072u) != 0u);
    }
    if (code == SURFACE_EYELASH) { return alpha <= 20.0 / 255.0; }
    if (code == 11u) { return alpha < 1.0; }
    return alpha < 0.5;
}

// Estimate the in-plane direction of baked light from its spatial brightness gradient.
// Reciprocal tangent vectors make the gradient independent of camera roll and foreshortening.
fn baked_normal_response(world: vec3<f32>, normal: vec3<f32>, baked: vec3<f32>) -> f32 {
    let brightness = dot(baked, vec3<f32>(0.2126, 0.7152, 0.0722));
    let dx = dpdx(world);
    let dy = dpdy(world);
    let area = cross(dx, dy);
    let area2 = dot(area, area);
    let gradient = (dpdx(brightness) * cross(dy, area) + dpdy(brightness) * cross(area, dx))
        / max(area2, 1e-20);
    // Relative contrast over one metre. Roll off in deep shadow and limit seam outliers.
    let direction = gradient / (0.06 + brightness + length(gradient));
    return 1.0 + 0.85 * dot(normal, direction);
}

// Project vertical precipitation past the highest solid surface. Reconstruct the roof plane
// inside the sampled cell so an exposed sloping surface does not shelter itself.
fn rain_exposure(world: vec3<f32>) -> f32 {
    let p = (world.xy - camera.ground_wetness.xy) * camera.ground_wetness.z;
    let cell = vec2<i32>(floor(p));
    let size = vec2<i32>(textureDimensions(rain_shelter));
    if (any(cell < vec2<i32>(0)) || any(cell >= size)) {
        return 0.0;
    }
    let roof = textureLoad(rain_shelter, cell, 0);
    let height = roof.x + dot(roof.yz, fract(p) - 0.5);
    return select(1.0 - smoothstep(0.10, 0.25, height - world.z), 1.0, roof.w == 0.0);
}

fn ground_water(f: VertexOut, surface: u32) -> f32 {
    if (camera.ground_wetness.w <= 0.002 || surface != 0u || object.tflags.z > 0.5
        || object.flags.z > 0.5 || f.normal.z <= 0.05) {
        return 0.0;
    }
    let upward = normalize(f.normal).z;
    return camera.ground_wetness.w * smoothstep(0.05, 0.70, upward) * rain_exposure(f.world);
}

fn water_fresnel(cosine: f32) -> f32 {
    // Air to water (IOR 1.333) gives a normal-incidence reflectance near two percent.
    return dielectric_fresnel(cosine, 0.0204);
}

// Isotropic GGX with correlated Smith visibility, multiplied by the light's incidence cosine.
fn dielectric_glint(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, roughness: f32, f0: f32) -> f32 {
    let nl = dot(n, l);
    let nv = dot(n, v);
    if (nl <= 0.0 || nv <= 0.0 || dot(v + l, v + l) <= 1e-8) {
        return 0.0;
    }
    let h = normalize(v + l);
    let nh = max(dot(n, h), 0.0);
    let alpha = roughness * roughness;
    let alpha2 = alpha * alpha;
    let d = nh * nh * (alpha2 - 1.0) + 1.0;
    let distribution = alpha2 / (3.14159265 * d * d);
    let gv = nl * sqrt(nv * nv * (1.0 - alpha2) + alpha2);
    let gl = nv * sqrt(nl * nl * (1.0 - alpha2) + alpha2);
    return distribution * (0.5 / max(gv + gl, 1e-5)) * dielectric_fresnel(dot(v, h), f0) * nl;
}

fn dielectric_fresnel(cosine: f32, f0: f32) -> f32 {
    let edge = 1.0 - clamp(cosine, 0.0, 1.0);
    let e2 = edge * edge;
    return f0 + (1.0 - f0) * e2 * e2 * edge;
}

fn wet_radiance(f: VertexOut, n: vec3<f32>, v: vec3<f32>, roughness: f32, sun_mask: f32) -> vec3<f32> {
    var shine = vec3<f32>(0.0);
    let sun = camera.sun_to.xyz;
    if (sun_mask > 0.0 && dot(sun, sun) > 1e-10 && any(camera.sun_color.rgb > vec3<f32>(0.0))) {
        let amount = dielectric_glint(n, v, normalize(sun), roughness, 0.0204);
        if (amount > 0.0) {
            shine += camera.sun_color.rgb * (amount * sun_mask * material_sun_visibility(f.world));
        }
    }
    // A bounded scenery draw is already assigned the lights that can reach it.
    if (object.lights.x != 0xffffffffu && !(object.flags.y > 1.5 && camera.shadow_params.z > 0.5)) {
        for (var k = 0u; k < 4u; k++) {
            let at = light_at(k);
            if (at < 0 || !light_applies(u32(at))) { continue; }
            let i = u32(at);
            let to = camera.point_pos[i].xyz - f.world;
            let radius = camera.point_pos[i].w;
            let d2 = dot(to, to);
            if (d2 >= radius * radius || d2 < 1e-6) { continue; }
            let distance = sqrt(d2);
            let amount = dielectric_glint(n, v, to / distance, roughness, 0.0204);
            if (amount > 0.0) {
                let falloff = cos(1.5707964 * distance / radius);
                shine += camera.point_color[i].rgb * (amount * falloff * falloff
                    * POINT_LIGHT_GAIN * material_local_visibility(i, f.world));
            }
        }
    }
    let probe = u32(object.probe.x + 0.5);
    if (probe > 0u && object.probe.z > 0.0) {
        // Indirect glossy reflection from the area's authored environment, distinct from direct glints.
        shine += sample_probe(f.world, reflect(-v, n), probe - 1u, 2.0 + 4.0 * roughness)
            * (object.probe.z * water_fresnel(dot(n, v)));
    }
    return shine;
}

fn wet_surface(f: VertexOut, n: vec3<f32>, diffuse: vec3<f32>, specular: vec3<f32>,
               water: f32, recess: f32, sun_mask: f32) -> vec3<f32> {
    if (water <= 0.002 || dot(n, n) < 1e-8) {
        return diffuse + specular;
    }
    let to_eye = camera.eye.xyz - f.world;
    if (dot(to_eye, to_eye) < 1e-8) {
        return diffuse + specular;
    }
    let v = normalize(to_eye);
    // Pores darken as they fill. Depressions already sampled by the relief pass retain more
    // coherent film while the exposed grain has a rougher, thinner water layer.
    let pooled = clamp((1.0 - recess) * 4.17, 0.0, 1.0);
    let film = water * (0.48 + 0.42 * pooled);
    let normal = normalize(mix(n, normalize(f.normal), 0.45 * film));
    let roughness = mix(0.43, 0.20, film);
    let transmitted = 1.0 - film * water_fresnel(dot(normal, v));
    let absorption = 1.0 - water * select(0.21, 0.34, object.flags.y > 1.5);
    return transmitted * (diffuse * absorption + specular * (1.0 - film * 0.65))
        + film * wet_radiance(f, normal, v, roughness, sun_mask);
}

fn character_ambient(n: vec3<f32>) -> vec3<f32> {
    let n4 = vec4<f32>(n, 1.0);
    var sh = array<mat4x4<f32>, 3>(camera.probe[0], camera.probe[1], camera.probe[2]);
    let probe_index = u32(object.probe.x + 0.5);
    if (probe_index > 0u) {
        let at = (probe_index - 1u) * 3u;
        sh = array<mat4x4<f32>, 3>(camera.probe_sh[at], camera.probe_sh[at + 1u], camera.probe_sh[at + 2u]);
        let primary = probe_index - 1u;
        if (object.probe_blend[primary / 4u][primary % 4u] != 1.0) {
            sh = object.probe_blended_sh;
        }
    }
    return vec3<f32>(dot(n4, sh[0] * n4), dot(n4, sh[1] * n4), dot(n4, sh[2] * n4));
}

fn skin_coverage(f: VertexOut, dx: vec2<f32>, dy: vec2<f32>) -> f32 {
    let mode = (object.ids.w >> 2u) & 3u;
    if (mode == 0u || f.depth >= 13.0 || dot(f.normal, f.normal) < 1e-10) {
        return 0.0;
    }
    let fade = 1.0 - smoothstep(6.0, 13.0, f.depth);
    if (mode == 2u) {
        let mask = textureSampleGrad(mask_a2_tex, tex_sampler, f.uv0, dx, dy).a;
        return fade * smoothstep(0.09, 0.76, mask);
    }
    return fade;
}

struct SkinLight {
    color: vec3<f32>,
    normal: vec3<f32>,
    geometric: vec3<f32>,
    view: vec3<f32>,
    roughness: f32,
    gloss: f32,
}

// A small, UV-locked pore field for close-ups. The footprint fade starts
// before the cavities get smaller than a pixel, so they do not shimmer.
fn skin_pores(uv: vec2<f32>, dx: vec2<f32>, dy: vec2<f32>) -> vec3<f32> {
    let scale = 150.0;
    let footprint = max(length(dx), length(dy)) * scale;
    if (footprint >= 0.32) { return vec3<f32>(0.0); }
    let p = uv * scale;
    let tile = floor(p);
    var seed = fract(vec3<f32>(tile.xyx) * vec3<f32>(0.1031, 0.1030, 0.0973));
    seed += dot(seed, seed.yzx + 33.33);
    let offset = fract((seed.xx + seed.yz) * seed.zy) * 0.42 + 0.29;
    let radial = fract(p) - offset;
    let radius = mix(0.105, 0.205, fract(seed.x * seed.y));
    let shape = clamp(1.0 - dot(radial, radial) / (radius * radius), 0.0, 1.0);
    let weight = 1.0 - smoothstep(0.08, 0.32, footprint);
    return weight * vec3<f32>(-0.085 * shape * radial / radius, shape * shape);
}

fn direct_skin(skin: SkinLight, l: vec3<f32>) -> vec3<f32> {
    let cosine = dot(skin.geometric, l);
    // Red wavelengths travel farther before being absorbed. The squared
    // normalizer keeps the integral of each wrapped cosine equal to Lambert.
    let wrap = vec3<f32>(0.53, 0.26, 0.12);
    let span = 1.0 + wrap;
    let scattered = max(cosine + wrap, vec3<f32>(0.0)) / (span * span);
    let lambert = max(dot(skin.normal, l), 0.0);
    let diffuse = mix(vec3<f32>(lambert), scattered, 0.58);
    let reflected = dielectric_fresnel(max(dot(skin.geometric, skin.view), 0.0), 0.028);
    var sheen = 0.0;
    if (cosine > 0.0 && dot(skin.geometric, skin.view) > 0.0) {
        sheen = skin.gloss * dielectric_glint(skin.normal, skin.view, l, skin.roughness, 0.028);
    }
    return skin.color * diffuse * (1.0 - skin.gloss * reflected) + vec3<f32>(sheen);
}

fn skin_lighting(f: VertexOut, n: vec3<f32>, color: vec3<f32>, mask: vec4<f32>, indirect: f32,
                 pores: vec3<f32>) -> vec3<f32> {
    let geom = normalize(f.normal);
    let eye = camera.eye.xyz - f.world;
    let view = eye * inverseSqrt(max(dot(eye, eye), 1e-8));
    let gloss = mix(0.23, 0.58, clamp(max(mask.r, max(mask.g, mask.b)), 0.0, 1.0));
    let roughness = mix(0.78, 0.58, mask.a) + 0.07 * pores.z;
    let skin = SkinLight(color * (1.0 - 0.10 * pores.z), n, geom, view, roughness, gloss);
    let has_probe = camera.char_sun.w > 0.5;
    var ambient = camera.ambient.rgb;
    if (has_probe) {
        ambient += character_ambient(normalize(mix(geom, n, 0.55)));
    }
    var sun_direction = camera.sun_to.xyz;
    var sun = select(camera.sun_color.rgb, camera.char_sun.rgb, has_probe);
    if (!has_probe && camera.point_count.x == 0.0
        && !any(sun > vec3<f32>(0.0)) && !any(ambient > vec3<f32>(0.0))) {
        // Standalone model previews use the same key and fill as the legacy preview.
        sun_direction = normalize(vec3<f32>(0.35, -0.45, 0.82));
        sun = vec3<f32>(0.6);
        ambient = vec3<f32>(0.4);
    }
    if (camera.point_count.y > 0.5 && object.tflags.z > 0.5) {
        ambient = vec3<f32>(0.0);
    }
    let reflected = dielectric_fresnel(max(dot(geom, view), 0.0), 0.028);
    var lit = skin.color * max(ambient, vec3<f32>(0.0)) * (indirect * (1.0 - gloss * reflected));
    if (any(sun > vec3<f32>(0.0)) && dot(sun_direction, sun_direction) > 1e-8) {
        // Match the base character path: probed characters use their authored
        // character sun without the environment shadow map. Preview lighting
        // uses the same receiver-aware shadow visibility as the base preview.
        var visibility = 1.0;
        if (!has_probe) { visibility = sun_visibility(f.world); }
        lit += sun * visibility * direct_skin(skin, normalize(sun_direction));
    }
    // The existing draw light slots bound this loop for gameplay characters.
    for (var k = 0u; k < light_slots(); k++) {
        let at = light_at(k);
        if (at < 0 || !light_applies(u32(at))) { continue; }
        let i = u32(at);
        let to = camera.point_pos[i].xyz - f.world;
        let radius = camera.point_pos[i].w;
        let d2 = dot(to, to);
        if (d2 >= radius * radius || d2 <= 1e-6) { continue; }
        let distance = sqrt(d2);
        let falloff = cos(1.5707964 * distance / radius);
        let incoming = direct_skin(skin, to / distance);
        if (any(incoming > vec3<f32>(0.0))) {
            lit += camera.point_color[i].rgb * (falloff * falloff * POINT_LIGHT_GAIN
                * local_visibility(i, f.world)) * incoming;
        }
    }
    return lit;
}

struct BakedActorShadows {
    reach: f32,
    contact: f32,
}

// Both approximations have bounded support on horizontal receivers. Reject other heights
// before evaluating either footprint, and share the walk over actors where both are in use.
fn baked_actor_shadows(f: VertexOut, projected: bool) -> BakedActorShadows {
    let casts = projected && f.normal.z > 0.7 && object.probe.w <= 0.5;
    let contacts = camera.local_shadow_soft.z > 0.5 && abs(f.normal.z) > 0.7
        && (object.probe.w < 0.5 || camera.local_shadow_soft.z < 1.5);
    var result = BakedActorShadows(0.0, 0.0);
    if (!casts && !contacts) { return result; }
    for (var i = 0u; i < 16u; i++) {
        let foot = camera.actor_contacts[i];
        if (foot.w <= 0.0) { break; }
        let height = abs(f.world.z - foot.z);
        if (height >= 0.18) { continue; }
        let offset = f.world.xy - foot.xy;
        if (casts) {
            let projected = 1.6 * camera.actor_shadow_projection[i].xy;
            let radius = max(1.0, foot.w * 2.5);
            let fraction = clamp(dot(offset, projected) / max(dot(projected, projected), 1e-4), 0.0, 1.0);
            let horizontal = length(offset - fraction * projected);
            let floor = 1.0 - smoothstep(0.04, 0.18, height);
            result.reach = max(result.reach, floor * (1.0 - smoothstep(radius * 0.65, radius, horizontal)));
        }
        if (contacts && height < 0.10) {
            let radial = length(offset);
            let shape = (1.0 - smoothstep(foot.w * 0.35, foot.w, radial))
                * (1.0 - smoothstep(0.025, 0.10, height));
            result.contact = max(result.contact, shape);
        }
    }
    return result;
}

@fragment
fn fs_main(f: VertexOut) -> @location(0) vec4<f32> {
    let surface = select(object.ids.y & 255u, 0u, BAKED != 0u);
    // Derivatives of the first texture coordinates, taken where every fragment reaches them.
    let duv_dx = dpdx(f.uv0);
    let duv_dy = dpdy(f.uv0);
    let is_terrain = select(object.tflags.x > 0.5, BAKED == 2u, BAKED != 0u);
    let authored_relief = !is_terrain && object.tflags.w > 0.0 && object.tflags.w != 1024.0
        && object.water[6].z < 0.0 && surface != 11u && surface != 12u && surface != SURFACE_WATER;
    var detail_tangent = f.tangent;
    if (authored_relief || object.metal.z > 0.0) {
        detail_tangent = relief_tangent(f, duv_dx, duv_dy);
    }
    let tangent = select(f.tangent, detail_tangent, authored_relief);
    // The CPU computes a smoothed one-ring concavity in inverse model metres, stored in the
    // unused lightmap coordinate of face meshes. Interpolation avoids triangle-edge discontinuities.
    var face_indirect = 1.0;
    if (camera.point_count.z > 0.5 && (surface == SURFACE_SKIN || surface == SURFACE_SKIN_WRINKLE)) {
        let geometric_normal = normalize(f.normal);
        let concavity = clamp(f.uv1.x * 0.018, 0.0, 0.3);
        let underside = max(-geometric_normal.z, 0.0) * 0.2;
        let near = 1.0 - smoothstep(1.5, 4.0, distance(f.world, camera.eye.xyz));
        face_indirect = 1.0 - near * clamp(concavity + underside, 0.0, 0.4);
    }
    // Compare triangle area in the animated mesh to its bind pose. Rigid translation and rotation
    // preserve the ratio; compression exposes detail where facial bones deform the surface.
    var compression = 0.0;
    if ((surface == SURFACE_WRINKLE || surface == SURFACE_SKIN_WRINKLE) && camera.fog_params.w > 0.5) {
        let bind_area = length(cross(dpdx(f.bind_world), dpdy(f.bind_world)));
        let posed_area = length(cross(dpdx(f.world), dpdy(f.world)));
        compression = clamp((1.0 - posed_area / max(bind_area, 1e-12) - 0.03) * 4.0, 0.0, 1.0);
    }
    if (surface == SURFACE_WATER) {
        return water(f);
    }
    // Preserve early depth rejection on the solid pipeline. Only ground-cover cards can fade here.
    if (ALPHA_TEST && object.flags.z == 5.0) {
        let distance = length(f.world - camera.eye.xyz);
        let off = smoothstep(23.0, 36.0, distance);
        // Use the same ordered coverage as vegetation cards, with a far fade for short grass.
        let p = vec2<u32>(f.clip.xy) % 4u;
        let bayer = array<f32, 16>(0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5);
        if (off > (bayer[p.y * 4u + p.x] + 0.5) / 16.0) {
            discard;
        }
    }
    if (surface == SURFACE_SKY_SHADER) {
        return sky_dome(f);
    }
    if (surface == SURFACE_CLOUDS) {
        return clouds(f);
    }

    var uv_main = f.uv0;
    var cavity = 1.0;
    if (authored_relief) {
        let relief = material_surface_relief(f, tangent, duv_dx, duv_dy);
        uv_main = relief.xy;
        cavity = relief.z;
    } else if (!is_terrain) {
        uv_main = relief_uv(f);
    }
    var terrain: TerrainTexel;
    var texel: vec4<f32>;
    if (is_terrain) {
        // The low-LOD terrain shader (the `sm2_terrain` variants without the normal map) takes over beyond
        // TERRAIN_LOW_LOD metres: the tiles' normal maps are not blended there (GUESSED switch distance)
        terrain = terrain_blend(f, duv_dx, duv_dy, f.depth < TERRAIN_LOW_LOD);
        texel = vec4<f32>(terrain.albedo.rgb, 1.0);
    } else {
        texel = sample_surface(diffuse_tex, uv_main, duv_dx, duv_dy, authored_relief);
        if (authored_relief && object.flags.z > 0.5) {
            texel.a = textureSampleGrad(diffuse_tex, tex_sampler, f.uv0, duv_dx, duv_dy).a;
        }
    }
    if (BAKED == 0u) { texel.a = coverage(texel.a, uv_main); }
    // z: alpha-tested cards (tree and grass cards, see trees.rs) and punch-through materials. Only the
    // pipelines of those draws have the test (`ALPHA_TEST`, see `gpu.rs`): a stage that can discard loses
    // the early hidden-surface removal.
    if (ALPHA_TEST) {
        if (object.flags.z > 0.5 && alpha_rejected(texel.a)) {
            discard;
        }
        if (card_faded(f)) {
            discard;
        }
    }
    var color = decode(texel.rgb) * cavity;
    let fabric = fabric_reflectance(f, color, duv_dx, duv_dy);
    if ((surface == 11u || surface == 12u) && (object.ids.w & 1u) != 0u) {
        // hair0.psh: the packed green channel interpolates DiffuseB and
        // DiffuseR; tiled tint noise adds DiffuseG. It does not use packed RGB
        // as a grayscale albedo.
        let hair_packed = textureSample(specular_tex, tex_sampler, uv_main);
        var hair_noise = 0.0;
        if (object.ids.z == 1u) {
            hair_noise = textureSample(normal_tex, tex_sampler, uv_main * object.water[0].w).r;
        }
        color = object.water[4].rgb * hair_packed.g + object.water[5].rgb * hair_noise
            + object.water[6].rgb * (1.0 - hair_packed.g);
    }
    var lit = highlight(color);
    let ground_rain = ground_water(f, surface);
    // The normal of a dynamically lit draw, for its remote material's fresnel (`remote_material`)
    var remote_normal = vec3<f32>(0.0);
    if (BAKED != 0u || object.flags.y > 0.5) {
        // Irradiance: the atlas RGB is the baked sky and ambient light, and its alpha masks the
        // sun, which is added with the normal's cosine. The diffuse multiplies the sum.
        let lm = textureSample(lightmap_tex, tex_sampler, f.uv1);
        // Restrict patina to rough, lightmapped ground and relief surfaces.
        // Baked shelter, slope, local recesses and weather guide accumulation.
        if (camera.finish_flags.w>0.5 && (is_terrain || authored_relief) && object.flags.z<0.5 && f.depth<34.0) {
            let up=clamp(f.normal.z,0.0,1.0);
            let pocket=clamp((1.0-select(cavity,terrain.cavity,is_terrain))*3.0,0.0,1.0);
            let damp=clamp(ground_rain+0.36*(1.0-lm.a),0.0,1.0);
            let variation=sin(dot(f.world,vec3<f32>(1.1,2.7,1.8))) * sin(dot(f.world,vec3<f32>(3.1,-1.8,2.3)));
            let breakup=smoothstep(-0.65,0.43,variation+texel.g-texel.r);
            let deposit=clamp(up*0.3 + pocket*0.65 + 0.2*(1.0-lm.a),0.0,1.0)
                *breakup*(1.0-smoothstep(16.0,34.0,f.depth));
            let moss=damp*smoothstep(0.1,0.6,up)*(1.0-smoothstep(0.55,0.91,texel.a));
            color *= mix(vec3<f32>(1.0),mix(vec3<f32>(0.88,0.83,0.76),vec3<f32>(0.56,0.81,0.44),moss),deposit);
        }
        // N.L is clamped at 0, as `static1.psh` and `terrain1.psh` do (`cmp`). Before pass 246 this
        // took abs(): the interiors' sunlit texels (mask 1) sit on faces with a negative cosine because
        // those areas have no sun at all (environment mode 2, see `assets::sun_in_use`).
        // The normal, with the room's normal map (`object.ids.z`) as `static1.psh` forms it.
        var n = vec3<f32>(0.0);
        if (dot(f.normal, f.normal) > 1e-12) {
            n = normalize(f.normal);
            if (is_terrain) {
                n = mapped_normal_xy(n, f.tangent, terrain.normal_xy);
            } else if (object.ids.z == 1u) {
                let normal = sample_surface(normal_tex, uv_main, duv_dx, duv_dy, authored_relief);
                n = mapped_normal(n, tangent, normal);
            }
        }
        // A terrain's normals face the sun consistently, and `terrain1.psh` clamps N.L.
        let ndl = max(dot(n, camera.sun_to.xyz), 0.0);
        // The shadow as the engine has it (static1.psh): the visibility, or 1 where the surface turns
        // from the sun (the terminator, 10 N.L), scales the sun term, and the baked RGB is darkened by
        // K of the shadow only. The baked mask already holds the sun's shade, so the shadow is not
        // applied to the ambient.
        let indoor = camera.shadow_params.x > 1.5;
        let projected = camera.shadow_params.x > 2.5;
        let actor = baked_actor_shadows(f, projected);
        let contact = actor.contact;
        var visibility = 1.0;
        var s = 1.0;
        var baked_visibility = 1.0;
        if (!indoor) {
            if (ndl > 0.0) {
                visibility = sun_visibility(f.world);
            }
            s = max(visibility, 1.0 - clamp(10.0 * ndl, 0.0, 1.0));
            baked_visibility = s;
        } else if (projected) {
            // Outside both footprints the shadow map cannot affect lighting.
            if (actor.reach > 0.0 || contact > 0.0) {
                visibility = sun_visibility(f.world);
                baked_visibility = mix(1.0, visibility, 0.8 * actor.reach);
            }
        } else {
            let distance_to_focus = distance(f.world, camera.interior_shadow_light.xyz);
            let reach = 1.0 - smoothstep(camera.interior_shadow_light.w * 0.6,
                                          camera.interior_shadow_light.w, distance_to_focus);
            if (reach > 0.0) {
                visibility = sun_visibility(f.world);
                baked_visibility = mix(1.0, visibility, 0.6 * reach);
            }
        }
        let w = 1.0 - camera.shadow_params.y * (1.0 - baked_visibility);
        // `terrain1.psh` multiplies the sun and static-light sum by the atlas alpha twice (pass 646: `mul r2.xyz, r2, r3.w`
        // on the sum, then `mad r2.xyz, r2, r0.w, r3` with r0.w = s * lm.a), so a terrain takes lm.a squared: the
        // fractional alpha of a baked shade's edge darkens twice as fast as a room's (`static1.psh` has one factor).
        let sun_mask = select(lm.a, lm.a * lm.a, is_terrain);
        let sun = camera.sun_color.rgb * (sun_mask * ndl * s);
        // The static point lights add like the sun does (`static1.psh`: each is multiplied by the shadow
        // term and the atlas alpha); the one dynamic light is added as it is.
        // A terrain piece (flags.y 2) has no light loop in `terrain1.psh`: no point lights.
        var dyn_light = vec3<f32>(0.0);
        var shine = vec3<f32>(0.0);
        if (select(object.flags.y < 1.5, BAKED == 1u, BAKED != 0u)) {
            // static1.psh gates every point light on nonnegative N.L, including the
            // unmasked dynamic light. A light behind the shading normal contributes nothing.
            if ((object.ids.w & 1u) != 0u) {
                let spec = sample_surface(specular_tex, uv_main, duv_dx, duv_dy, authored_relief);
                let grain = metal_grain(f, n, detail_tangent, spec, texel.rgb);
                let room = room_lights(f, n, spec, s, lm.a, grain);
                dyn_light = room.diffuse;
                shine = room.shine;
            } else {
                let lights = point_lights_shadowed_split(f.world, n, false, MAX_STATIC_LIGHTS);
                dyn_light = lights.stat * (lm.a * s) + lights.dynamic_light;
            }
        } else if (camera.shadow_params.z < 0.5 && dot(f.normal, f.normal) > 1e-12) {
            // A terrain piece (`terrain1.psh` with `Terrain2.vsh`) takes the point lights in its vertex
            // stage: one static light (c0 and c1, N.L clamped, the vertex normal) added to the sun's term
            // (so also times the shadow and the lightmap's alpha), and the dynamic one (c9 and c11, with
            // the ambient) added as it is. The pixel stage has no light loop: the terms come from the
            // vertex stage, interpolated (pass 324; before, they were evaluated per pixel).
            dyn_light = f.vertex_static * (sun_mask * s) + f.vertex_dynamic;
            // Keep terrain's authored per-vertex light interpolation; only remove the selected
            // light's interpolated share where its own point-light map finds a blocker.
            if (camera.local_shadow_info.x >= 0.0 && any(f.terrain_local0 != vec3<f32>(0.0))) {
                let i = u32(camera.local_shadow_info.x);
                let scale = select(1.0, sun_mask * s, (u32(camera.point_color[i].w + 0.5) & 2u) != 0u);
                if (scale != 0.0) {
                    dyn_light -= f.terrain_local0 * scale * (1.0 - local_visibility(i, f.world));
                }
            }
            if (camera.local_shadow_info.y >= 0.0 && any(f.terrain_local1 != vec3<f32>(0.0))) {
                let i = u32(camera.local_shadow_info.y);
                let scale = select(1.0, sun_mask * s, (u32(camera.point_color[i].w + 0.5) & 2u) != 0u);
                if (scale != 0.0) {
                    dyn_light -= f.terrain_local1 * scale * (1.0 - local_visibility(i, f.world));
                }
            }
        }
        let baked = decode(lm.rgb);
        var baked_response = 1.0;
        if (camera.lightmap.y > 0.5 && (is_terrain || object.ids.z == 1u)) {
            let tangent_detail = n - normalize(f.normal + vec3<f32>(0.0, 0.0, 1e-12));
            baked_response = clamp(baked_normal_response(f.world, tangent_detail, baked), 0.55, 1.45);
        }
        // The posed projection supplies the broad silhouette; keep the footprint only as
        // a small contact cue where the feet meet the floor.
        let contact_strength = select(0.2, 0.35, camera.local_shadow_soft.z > 1.5);
        let baked_contact = 1.0 - contact_strength * contact * w * select(1.0, visibility, camera.shadow_params.x > 2.5);
        let indirect_ambient = camera.ambient.rgb * select(1.0, w, camera.shadow_params.x > 2.5);
        // The baseline footprint is an approximation of the retail actor projector, whose
        // darkening remains visible over room lights. The optional contact enhancement keeps
        // its previous baked-only behavior.
        let direct_contact = select(1.0, 1.0 - 0.2 * contact, camera.local_shadow_soft.z > 0.5 && camera.local_shadow_soft.z < 1.5)
            * select(1.0, baked_visibility, camera.shadow_params.x > 2.5);
        let indirect_light = (baked * baked_response * camera.lightmap.x * w + indirect_ambient) * baked_contact;
        let irradiance = indirect_light + (sun + dyn_light) * direct_contact;
        if (is_terrain) {
            // The sun's specular, as `terrain1.psh`: (N.H)^p where N.L is positive, times the sun colour
            // and 3, times the blended specular colour and the palette alpha, and by 0.25 + 0.75 s
            // lm.a, fading out between 7 and 11 m from the eye (`terrain1.vsh`). The shader also
            // adds a reflected cube map (below).
            let view = normalize(camera.view_dir.xyz);
            let sun_dir = normalize(camera.sun_to.xyz);
            let lobe = specular_lobe(terrain.spec, n, terrain.albedo.a);
            var glint = 0.0;
            if (dot(n, sun_dir) >= 0.0) {
                glint = pow(max(dot(n, normalize(view + sun_dir)), 0.0), lobe.exponent) * lobe.peak;
            }
            let fade = clamp((11.0 - f.depth) * 0.25, 0.0, 1.0);
            // The reflected cube map (`smpCubemap0`, `terrain1.psh` as `ch1.psh`: read along the reflection of
            // the view in the shading normal at the level the exponent picks, times
            // `mml_fSpecularReflectionMult`, added to the tripled sun before the specular colour). The sun's
            // fade and shadow factors are applied to it too (GUESSED: the psh was read for the cube's
            // place, not for its weight).
            var cube = vec3<f32>(0.0);
            let probe_index = u32(object.probe.x + 0.5);
            if (probe_index > 0u) {
                let r = reflect(-normalize(camera.eye.xyz - f.world), n);
                cube = sample_probe(f.world, r, probe_index - 1u, lobe.lod)
                    * object.probe.z;
            }
            shine = (camera.sun_color.rgb * (3.0 * glint) + cube) * terrain.spec.rgb * terrain.albedo.a
                * ((0.25 + 0.75 * s * lm.a) * fade);
        }
        var fabric_local = dyn_light;
        if (object.probe.w > 0.5 && object.flags.x < 0.5 && any(fabric > vec3<f32>(0.0))
            && (camera.local_shadow_info.x >= 0.0 || camera.local_shadow_info.y >= 0.0)) {
            // Retail can exempt a lightmapped mesh from runtime shadow reception.
            // The new fabric layer still takes the physical local visibility.
            let points = point_lights_split_visibility(f.world, n, false, MAX_STATIC_LIGHTS, true);
            fabric_local = points.stat * (lm.a * s) + points.dynamic_light;
        }
        let fabric_light = fabric_lighting(f, n, fabric, indirect_light + fabric_local * direct_contact,
            camera.sun_color.rgb * (sun_mask * ndl * direct_contact), camera.sun_to.xyz);
        let baked_cavity = select(1.0, terrain.cavity, is_terrain);
        lit = highlight(wet_surface(f, n, color * irradiance * baked_cavity, shine + fabric_light,
            ground_rain, min(cavity, baked_cavity), sun_mask));
    } else if (object.flags.z == 5.0) {
        // Short blades still receive sky fill in the shade. Shadow the direct term
        // independently so their tips stay visible over the baked terrain below.
        let sun = camera.sun_color.rgb;
        let direct = max(camera.sun_to.z, 0.0) * sun_visibility(f.world);
        let sky_fill = mix(0.24, 0.38, 1.0 - f.uv0.y);
        let ambient = max(camera.ambient.rgb, sky_fill * sun);
        lit = highlight(color * min(ambient + sun * direct, vec3<f32>(1.0)));
    } else if (object.flags.x > 0.5 && object.flags.z > 1.5) {
        // The shipped SpeedTree frond/billboard programs use directional light
        // plus an additive colour constant, not the character probe or the
        // per-pixel point-light loop. The constant's binding is not recovered;
        // area ambient is an explicit fallback until it is known.
        let n = normalize(f.normal);
        remote_normal = n;
        let direct = camera.sun_color.rgb * max(dot(n, camera.sun_to.xyz), 0.0);
        let tree_light = (camera.ambient.rgb + direct) * max(sun_visibility(f.world), 0.25);
        lit = highlight(color * min(tree_light, vec3<f32>(1.0)));
    } else if (object.flags.x > 0.5) {
        var n = normalize(f.normal);
        if (object.ids.z == 1u && surface != 11u && surface != 12u) {
            let normal = sample_surface(normal_tex, uv_main, duv_dx, duv_dy, authored_relief);
            n = mapped_normal(n, tangent, normal);
        }
        remote_normal = n;
        let is_hair = surface == 11u || surface == 12u;
        let skin = skin_coverage(f, duv_dx, duv_dy);
        var skin_color = vec3<f32>(0.0);
        if (skin > 0.0) {
            var mask = vec4<f32>(0.55, 0.55, 0.55, 0.4);
            if ((object.ids.w & 1u) != 0u) {
                mask = sample_surface(specular_tex, uv_main, duv_dx, duv_dy, authored_relief);
            }
            let pores = skin_pores(uv_main, duv_dx, duv_dy);
            let skin_normal = mapped_normal_xy(n, detail_tangent, pores.xy);
            skin_color = highlight(skin_lighting(f, skin_normal, color, mask, face_indirect, pores));
        }
        if (skin >= 1.0) {
            lit = skin_color;
        } else if (camera.char_sun.w > 0.5) {
            // A dynamic object, as `ch1.psh` lights it: the diffuse times the light probe's ambient
            // (`char1.vsh`: the world normal through the three quadratic forms) plus the sun of
            // dynamic objects times N.L, plus the point lights. `ch1.psh` samples no shadow map
            // (NOTES, "Lighting model"), so the sun is not shadowed here; the characters still cast
            // into the sun's maps, which the rooms read.
            let ambient = character_ambient(n);
            let sun_ndl = dot(n, camera.sun_to.xyz);
            let sun = camera.char_sun.rgb * select(max(sun_ndl, 0.0), max(0.75 * sun_ndl + 0.25, 0.0), is_hair);
            var spec = vec3<f32>(0.0);
            if ((object.ids.w & 1u) == 1u && surface != 11u && surface != 12u) {
                let mask = sample_surface(specular_tex, uv_main, duv_dx, duv_dy, authored_relief);
                let grain = metal_grain(f, n, detail_tangent, mask, texel.rgb);
                spec = character_specular(f, n, mask, grain, normalize(camera.sun_to.xyz), camera.char_sun.rgb);
            }
            var indirect_light = (ambient + camera.ambient.rgb) * face_indirect;
            var diffuse_light = indirect_light + sun;
            // Diagnostic isolation: leave direct sun, point lights and specular reflections intact.
            if (camera.point_count.y > 0.5 && object.tflags.z > 0.5) {
                diffuse_light = sun;
                indirect_light = vec3<f32>(0.0);
            }
            if ((surface == SURFACE_SKIN || surface == SURFACE_SKIN_WRINKLE) && camera.fog_params.w > 0.5 && camera.point_count.w > 0.5 && (camera.point_count.w > 1.5 || f.depth < 4.0)) {
                // Artistic, local wrap/backlighting approximation, not a blur or a simulation of tissue.
                // Optional non-dialogue scattering fades with distance; dialogue keeps it at all camera distances.
                let near = select(1.0 - smoothstep(1.5, 4.0, distance(f.world, camera.eye.xyz)), 1.0, camera.point_count.w > 1.5);
                let ndl = dot(n, camera.sun_to.xyz);
                let wrap = max((ndl + 0.4) / 1.4, 0.0) - max(ndl, 0.0);
                let view = normalize(camera.eye.xyz - f.world);
                let rim = 1.0 - max(dot(n, view), 0.0);
                let tint = near * vec3<f32>(0.18, 0.07, 0.04);
                diffuse_light += tint * camera.char_sun.rgb * wrap
                    + skin_point_lights(f.world, n, tint * rim);
            } else if (is_hair) {
                diffuse_light += hair_static_lights(f.world, n);
            } else {
                let local_light = point_lights(f.world, n, false);
                diffuse_light += local_light;
                indirect_light += local_light;
            }
            let fabric_light = fabric_lighting(f, n, fabric, indirect_light, sun, camera.sun_to.xyz);
            lit = highlight(wet_surface(f, n, color * diffuse_light, spec + fabric_light, ground_rain, cavity, 1.0));
        } else {
            // No probe (a model on its own, or an area with none). Z-up world. Light from above and
            // a little to the side. abs() shades both sides alike, so a flipped normal does not
            // turn a surface black.
            let light_dir = normalize(vec3<f32>(0.35, -0.45, 0.82));
            // The directional part is what the sun casts a shadow on, so the shadow applies to it.
            // The point lights add to it, so a torch lights the models near it.
            let shade = 0.4 * face_indirect + 0.6 * abs(dot(n, light_dir)) * sun_visibility(f.world);
            var light = vec3<f32>(shade);
            if (is_hair) {
                light += hair_static_lights(f.world, n);
            } else {
                light += point_lights(f.world, f.normal, true);
            }
            if ((surface == SURFACE_SKIN || surface == SURFACE_SKIN_WRINKLE) && camera.fog_params.w > 0.5 && camera.point_count.w > 0.5 && (camera.point_count.w > 1.5 || f.depth < 4.0)) {
                let near = select(1.0 - smoothstep(1.5, 4.0, distance(f.world, camera.eye.xyz)), 1.0, camera.point_count.w > 1.5);
                let ndl = dot(n, light_dir);
                let wrap = max((ndl + 0.4) / 1.4, 0.0) - max(ndl, 0.0);
                light += near * vec3<f32>(0.18, 0.07, 0.04) * wrap;
            }
            var spec = vec3<f32>(0.0);
            if (object.metal.z > 0.0 && (object.ids.w & 1u) != 0u) {
                let mask = sample_surface(specular_tex, uv_main, duv_dx, duv_dy, authored_relief);
                let grain = metal_grain(f, n, detail_tangent, mask, texel.rgb);
                if (grain.w > 0.0) {
                    let sun_dir = camera.sun_to.xyz * inverseSqrt(max(dot(camera.sun_to.xyz, camera.sun_to.xyz), 1e-8));
                    spec = character_specular(f, n, mask, grain, sun_dir, camera.sun_color.rgb);
                }
            }
            var fabric_light = vec3<f32>(0.0);
            if (any(fabric > vec3<f32>(0.0))) {
                // Use real incoming light on the front hemisphere of the cloth.
                // The model preview's arbitrary fill and two-sided light are
                // part of the retail-style response above, not the sheen.
                let fabric_local = point_lights(f.world, n, false);
                let cloth_sun = camera.sun_color.rgb * max(dot(n, camera.sun_to.xyz), 0.0);
                fabric_light = fabric_lighting(f, n, fabric, fabric_local + camera.ambient.rgb,
                    cloth_sun, camera.sun_to.xyz);
            }
            lit = highlight(wet_surface(f, n, color * light, spec + fabric_light, ground_rain, cavity, 1.0));
        }
        if (skin > 0.0 && skin < 1.0) {
            lit = mix(lit, skin_color, skin);
        }
    }

    // Hair0.psh uses the packed red channel to shift the strand tangent,
    // alpha for specular strength, green and tiled noise for the secondary tint.
    if (surface == 11u && object.flags.x > 0.5 && (object.ids.w & 1u) != 0u && object.probe.y != 0.0
        && dot(f.normal, f.normal) > 1e-12 && dot(f.tangent.xyz, f.tangent.xyz) > 1e-12) {
        let packed = textureSample(specular_tex, tex_sampler, uv_main);
        var noise = 0.0;
        if (object.ids.z == 1u) {
            noise = textureSample(normal_tex, tex_sampler, uv_main * object.water[0].w).r;
        }
        let spec_tint = object.water[1].rgb * packed.g + object.water[2].rgb * noise
            + object.water[3].rgb * (1.0 - packed.g);
        let n = normalize(f.normal);
        let strand = normalize(f.tangent.xyz + n * (packed.r * 0.4 - 0.2));
        let view = normalize(camera.eye.xyz - f.world);
        // At gameplay distances retain the simpler authored highlights. The
        // alpha-tested and blended passes keep their original coverage rules.
        let detail = select(0.0, 1.0 - smoothstep(3.5, 8.0, f.depth), camera.ambient.w > 0.5);
        let hair = HairLight(strand, n, view, spec_tint, color, packed.a, texel.a, detail);
        var sun = normalize(vec3<f32>(0.35, -0.45, 0.82));
        var sun_color = vec3<f32>(0.6);
        if (camera.char_sun.w > 0.5 && dot(camera.sun_to.xyz, camera.sun_to.xyz) > 1e-12) {
            sun = normalize(camera.sun_to.xyz);
            sun_color = camera.char_sun.rgb;
        }
        var sun_visibility = 1.0;
        if (detail > 0.0 && any(sun_color > vec3<f32>(0.0))) {
            sun_visibility = material_sun_visibility(f.world);
        }
        var spec_light = sun_color * hair_light_response(hair, sun, sun_visibility);
        for (var k = 0u; k < light_slots(); k++) {
            let at = light_at(k);
            if (at < 0 || !light_applies(u32(at))) { continue; }
            let i = u32(at);
            if ((u32(camera.point_color[i].w + 0.5) & 2u) == 0u) { continue; }
            let to = camera.point_pos[i].xyz - f.world;
            let radius = camera.point_pos[i].w;
            let d = length(to);
            if (d >= radius || d < 1e-4) { continue; }
            let attenuation = cos(1.5707964 * d / radius);
            spec_light += camera.point_color[i].rgb * local_visibility(i, f.world) * attenuation * attenuation
                * hair_light_response(hair, to / d, 1.0);
        }
        lit += spec_light;
    }

    if (camera.activity.z>0.5 && object.plant_wind.z>0.0 && dot(camera.sun_to.xyz,camera.sun_to.xyz)>1e-6) {
        let sun = normalize(camera.sun_to.xyz);
        let back = max(0.0,dot(sun,normalize(f.world-camera.eye.xyz)));
        let thin = clamp(2.0*color.g-color.r-color.b,0.0,1.0);
        lit += color * camera.sun_color.rgb * (0.35*thin*back*back*material_sun_visibility(f.world));
    }
    // Optional artistic transmission for generated tree foliage only.
    // Sun behind the card and view angle control the glow; coverage is unchanged.
    if (camera.sky_up.w > 0.5 && object.flags.z > 2.5 && dot(camera.sun_to.xyz, camera.sun_to.xyz) > 1e-8) {
        let view = normalize(camera.eye.xyz - f.world);
        let sun = normalize(camera.sun_to.xyz);
        let transmission = pow(max(dot(-view, sun), 0.0), 2.0)
            * (0.35 + 0.65 * abs(dot(normalize(f.normal), sun)));
        lit += color * camera.sun_color.rgb * vec3<f32>(0.28, 0.36, 0.18) * transmission;
    }

    if ((surface == SURFACE_WRINKLE || surface == SURFACE_SKIN_WRINKLE)
        && camera.fog_params.w > 0.5 && f.depth < 4.0 && object.flags.x > 0.5) {
        let near = 1.0 - smoothstep(1.5, 4.0, distance(f.world, camera.eye.xyz));
        // Existing normal detail localizes the darkening; no procedural lines or new texture.
        let detail = clamp(length(remote_normal - normalize(f.normal)) * 2.0, 0.0, 1.0);
        lit *= 1.0 - 0.18 * near * compression * (0.2 + 0.8 * detail);
    }

    // The emissive mask (`mml_tEmissiveMask`, second mask slot) is added to the diffuse-lit colour
    // (`ch1emnotnt.psh`: `texld s4` then `mad r3, lit, diffuse, emissive`), unlit by the lights.
    if ((object.ids.w & 2u) == 2u && object.flags.x > 0.5) {
        lit = lit + textureSample(mask_a_tex, tex_sampler, uv_main).rgb;
    }

    // The eye's highlight is added to the lit colour (`eye0.psh` adds it after the lights).
    if (dot(object.eye, object.eye) > 0.0 && object.flags.x > 0.5) {
        lit = lit + vec3<f32>(eye_highlight(f, texel.a));
    }

    // The remote material of an effect on a creature (`ch1.psh`, the `b4` block): the lit colour is
    // mixed towards the decal's by the fresnel weight, before the fog.
    if (object.remote[1].w > 0.5 && object.flags.x > 0.5) {
        lit = remote_material(lit, remote_normal, f.uv0);
    }

    // The fog of war of the draw's room darkens the lit colour (before the area fog)
    lit = lit * (1.0 - FOG_OF_WAR_DARKEN * room_fog());

    // The hovered object's silhouette: a flat colour where the surface turns away from the eye
    if (is_highlighted()) {
        let edge = 1.0 - saturate(dot(normalize(f.normal), normalize(camera.eye.xyz - f.world)));
        lit = mix(lit, HIGHLIGHT_COLOUR, saturate(edge * edge * 1.6));
    }

    // The alpha of a translucent surface is the diffuse's. Opaque draws are drawn at alpha 1.
    var alpha = 1.0;
    if (surface != 0u && surface != SURFACE_SKIN && surface != SURFACE_WRINKLE && surface != SURFACE_SKIN_WRINKLE && surface != SURFACE_SKY) {
        alpha = texel.a;
    }
    if (surface == 13u) {
        // Green bottle pixels are dark tinted glass; the differently coloured paper,
        // sealing wax and cork in the same texture remain opaque.
        let bottle_spec = textureSample(specular_tex, tex_sampler, uv_main).g;
        let glass = smoothstep(0.015, 0.06, texel.g - max(texel.r, texel.b))
            * smoothstep(0.06, 0.15, bottle_spec);
        let view = normalize(camera.eye.xyz - f.world);
        let edge = pow(1.0 - abs(dot(normalize(f.normal), view)), 5.0);
        lit *= mix(vec3<f32>(1.0), vec3<f32>(0.55, 0.85, 0.45), glass);
        lit += vec3<f32>(0.14, 0.18, 0.12) * edge * glass;
        alpha = mix(1.0, 0.72 + 0.25 * edge, glass);
    }
    if (surface == 14u) {
        // The shared alchemy atlas has dark red vial bodies; its cork and metal
        // fittings are neutral. Restrict the response to red glossy pixels.
        let mask = textureSample(specular_tex, tex_sampler, uv_main).g
            * smoothstep(0.015, 0.05, texel.r - max(texel.g, texel.b));
        let edge = pow(1.0 - abs(dot(normalize(f.normal), normalize(camera.eye.xyz - f.world))), 5.0);
        lit += vec3<f32>(0.08, 0.045, 0.04) * mask * edge;
        alpha = mix(1.0, 0.82 + 0.16 * edge, mask);
    }
    if (BAKED == 0u && (object.ids.y & (1u << 18u)) != 0u) {
        // Preserve authored opacity and holes; only add a restrained grazing reflection.
        let mask = textureSample(specular_tex, tex_sampler, uv_main).g;
        let view = normalize(camera.eye.xyz - f.world);
        let edge = pow(1.0 - abs(dot(normalize(f.normal), view)), 5.0);
        lit += vec3<f32>(0.12, 0.13, 0.14) * mask * edge * texel.a;
    }
    var result = finish(lit, surface, distance(f.world, camera.eye.xyz), alpha);
    if (surface!=SURFACE_ADDITIVE) {
        result=vec4<f32>(result.rgb+air_light(f.world),result.a);
    }
    return result;
}

// The remote material of an effect (`ch1.psh`: `texld s11` of `smpRemoteMaterialDecal`, with
// `mml_vRMPSettings` c22 = (tint rgb, tint alpha) and c23 = (opacity, falloff, invert, 1), decoded
// from the bytecode and from the provider `FUN_004f8f50`). The decal's rgb times the tint replaces
// the lit colour by the weight
//   w = | (1 - invert) - saturate(|N.V| / falloff - invert) | * decal.a * opacity * tint.a,
// where N is the shading normal (with the normal map) and V the direction to the eye. With the
// invert flag 0 the decal is strongest at the silhouette (a rim, zero where N.V >= falloff), with 1
// where the surface faces the eye. The view direction is the camera's, not per fragment.
fn remote_material(lit: vec3<f32>, n: vec3<f32>, uv: vec2<f32>) -> vec3<f32> {
    let decal = textureSample(decal_tex, decal_sampler, uv);
    if (object.remote[1].w == 2.0) {
        // The stock L8 volume's slices were packed into RGBA. Interpolate
        // the density in the same coordinates at every view angle.
        let levels = array<f32, 5>(0.0, decal.r, decal.g, decal.b, decal.a);
        let z = clamp(object.remote[1].x, 0.0, 1.0) * 4.0;
        let layer = min(u32(z), 3u);
        let stain = mix(levels[layer], levels[layer + 1u], z - f32(layer));
        return lit * mix(vec3<f32>(1.0), object.remote[0].rgb, stain * object.remote[0].a);
    }
    let falloff = max(object.remote[1].y, 1e-4);
    let invert = object.remote[1].z;
    var facing = 0.0;
    if (dot(n, n) > 1e-12) {
        facing = dot(normalize(n), normalize(camera.view_dir.xyz));
    }
    let x = clamp(abs(facing / falloff) - invert, 0.0, 1.0);
    let w = abs((1.0 - invert) - x) * decal.a * object.remote[1].x * object.remote[0].w;
    return mix(lit, decode(decal.rgb) * object.remote[0].rgb, clamp(w, 0.0, 1.0));
}

// Hair0.psh evaluates sin(theta)^power where theta is between the shifted
// strand and the half vector. Its primary lobe has eight times the authored power.
fn hair_lobes(strand: vec3<f32>, view: vec3<f32>, light: vec3<f32>, tint: vec3<f32>) -> vec3<f32> {
    let half_sum = view + light;
    if (dot(half_sum, half_sum) < 1e-12) { return vec3<f32>(0.0); }
    let cosine = dot(strand, normalize(half_sum));
    let sine = sqrt(max(1.0 - cosine * cosine, 0.0));
    let primary = object.water[0].x * pow(sine, max(object.water[0].y * 8.0, 0.0001));
    let secondary = pow(sine, max(object.water[0].z, 0.0001));
    return vec3<f32>(primary) + tint * secondary;
}

struct HairLight {
    strand: vec3<f32>,
    normal: vec3<f32>,
    view: vec3<f32>,
    tint: vec3<f32>,
    color: vec3<f32>,
    specular: f32,
    coverage: f32,
    detail: f32,
}

// Evaluate a narrow dielectric ribbon and a broader pigmented lobe along
// the existing strand direction. Thin, backlit parts of a card also scatter
// transmitted light forward. Only direct lights feed these terms.
fn hair_light_response(hair: HairLight, light: vec3<f32>, visibility: f32) -> vec3<f32> {
    var legacy = vec3<f32>(0.0);
    if (hair.detail < 1.0) {
        legacy = hair.specular * hair_lobes(hair.strand, hair.view, light, hair.tint);
        if (hair.detail == 0.0) { return legacy; }
    }
    let normal = select(-hair.normal, hair.normal, dot(hair.normal, hair.view) >= 0.0);
    let facing = dot(normal, light);
    let view_facing = clamp(dot(normal, hair.view), 0.0, 1.0);
    let half_vector = hair.view + light;
    let half_len2 = dot(half_vector, half_vector);
    let half_dir = half_vector * inverseSqrt(max(half_len2, 1e-8));
    let tilt = dot(hair.strand, half_dir);
    let secondary_tilt = tilt - 0.10;
    let sharpness = clamp(object.water[0].y * 0.9 + 16.0, 16.0, 80.0);
    let broadness = clamp(object.water[0].z * 0.28 + 6.0, 6.0, 24.0);
    let primary = exp2(-sharpness * tilt * tilt);
    let secondary = exp2(-broadness * secondary_tilt * secondary_tilt);
    let fresnel = dielectric_fresnel(clamp(dot(hair.view, half_dir), 0.0, 1.0), 0.046);
    let reflection = hair.specular * smoothstep(-0.08, 0.35, facing) * step(1e-6, half_len2) * (
        vec3<f32>(min(fresnel, 0.34) * (0.55 + 0.5 * min(object.water[0].x, 1.0)) * primary)
        + clamp(hair.tint, vec3<f32>(0.0), vec3<f32>(0.45)) * secondary * 0.65);

    let forward = max(-dot(hair.view, light), 0.0);
    let scattering = forward * forward;
    let thin = 1.0 - smoothstep(0.38, 1.0, hair.coverage);
    let across_strands = 1.0 - abs(dot(hair.strand, light));
    let transmittance = sqrt(clamp(hair.color, vec3<f32>(0.0), vec3<f32>(1.0)));
    let transmission = transmittance * (0.10 + 0.33 * thin) * (1.0 - 0.55 * view_facing)
        * scattering * scattering * across_strands * smoothstep(0.0, 0.6, -facing);
    return mix(legacy, (reflection + transmission) * visibility, hair.detail);
}

// The lights the draw takes: the four the engine chose for the object (`pick_lights` in gpu.rs), or
// every light of the frame for a draw of no bounds. `light_at(k)` is the k-th of them, -1 for none.
// ponytail: a draw of no bounds loops over every light of the frame; none was seen in an area.
fn light_slots() -> u32 {
    if (object.lights.x == 0xffffffffu) {
        return u32(camera.point_count.x);
    }
    // The dynamic slot may be empty before the static slots. Skip only
    // trailing empty entries, including holes after the frame light cap.
    if (object.lights.w != 0u) { return 4u; }
    if (object.lights.z != 0u) { return 3u; }
    if (object.lights.y != 0u) { return 2u; }
    return select(0u, 1u, object.lights.x != 0u);
}

fn light_at(k: u32) -> i32 {
    if (object.lights.x == 0xffffffffu) {
        return i32(k);
    }
    return i32(object.lights[k]) - 1;
}

// Whether point light `i` lights the draw being shaded. The engine keeps two sets of lights and
// gives a draw one of them by its category (`FUN_004654e0`: the draws of the "character" category,
// flag 0x4000 set by `FUN_0055a050`, take the groups of domain 1 lights, every other draw the
// groups of the other lights; `FUN_00464e30` files a light by its domain and its static flag). A
// light that belongs to an object (an effect's) lights the draws of objects that have a tag only if
// the tag is the light's owner's (`FUN_0053d210`: a draw without an id, the rooms, takes every light).
fn light_applies(i: u32) -> bool {
    let bits = u32(camera.point_color[i].w + 0.5);
    let is_character = object.tflags.z > 0.5;
    if (((bits & 1u) != 0u) != is_character) {
        return false;
    }
    let owner = camera.point_owner[i].x;
    // A terrain piece (flags.y 2) is never an object of no tag: it has an owner of its own (`TERRAIN_OWNER`)
    let untagged = object.tflags.y < 0.5 && object.flags.y < 1.5;
    return owner < 0.5 || untagged || owner == object.tflags.y;
}

// The terrain vertex shader already computed the total light. Retain each mapped light's
// individual contribution as an interpolant, so the fragment can shadow it independently.
fn terrain_local_light(p: vec3<f32>, n: vec3<f32>, index: f32, sibling: f32) -> vec3<f32> {
    if (index < 0.0 || object.lights.x == 0xffffffffu) { return vec3<f32>(0.0); }
    var i = u32(index);
    var picked = false;
    for (var k = 0u; k < 4u; k++) { picked = picked || object.lights[k] == i + 1u; }
    if (!picked && sibling >= 0.0) {
        i = u32(sibling);
        for (var k = 0u; k < 4u; k++) { picked = picked || object.lights[k] == i + 1u; }
    }
    if (!picked || !light_applies(i)) { return vec3<f32>(0.0); }
    let to = camera.point_pos[i].xyz - p;
    let radius = camera.point_pos[i].w;
    let d = length(to);
    if (d >= radius || d < 1e-4) { return vec3<f32>(0.0); }
    let attenuation = cos(1.5707964 * d / radius);
    return camera.point_color[i].rgb * (max(dot(n, to / d), 0.0) * attenuation * attenuation * POINT_LIGHT_GAIN);
}

// The point lights' irradiance at world point `p` on a surface with normal `n`. Each light adds its
// colour times N.L and the engine's falloff, `cos^2(pi / 2 * d / r)` (`static1.psh` and `ch1.psh`:
// `sincos` of `0.25 d / r + 0.5` turns, less a half turn), which is 1 at the light and 0 at its
// radius. N.L is clamped at 0 as the shaders do; `two_sided` takes its absolute value instead, for
// room surfaces, whose normals do not face the light consistently (see NOTES). The engine's
// shaders take one dynamic light and the three strongest static ones (`MAX_STATIC_LIGHTS`), so the
// contributions are ranked by size per kind and the rest dropped.
// For bounded draws the CPU already chose up to three static lights and one
// dynamic light. Evaluate front lighting and back scatter from each direction
// together so neither distance attenuation nor light selection is repeated.
fn skin_point_lights(p: vec3<f32>, n: vec3<f32>, back_tint: vec3<f32>) -> vec3<f32> {
    if (object.lights.x == 0xffffffffu) {
        return point_lights(p, n, false) + back_tint * point_lights(p, -n, false);
    }
    var sum = vec3<f32>(0.0);
    for (var slot = 0u; slot < 4u; slot++) {
        let packed = object.lights[slot];
        if (packed == 0u) { continue; }
        let i = packed - 1u;
        let to = camera.point_pos[i].xyz - p;
        let radius = camera.point_pos[i].w;
        let d2 = dot(to, to);
        if (d2 >= radius * radius || !light_applies(i)) { continue; }
        let d = sqrt(d2);
        let cosine = dot(n, to) / max(d, 0.001);
        let attenuation = cos(1.5707964 * d / radius);
        let diffuse = max(cosine, 0.0) + back_tint * max(-cosine, 0.0);
        sum += camera.point_color[i].rgb * (attenuation * attenuation) * diffuse * local_visibility(i, p);
    }
    return sum * POINT_LIGHT_GAIN;
}

fn point_lights(p: vec3<f32>, n: vec3<f32>, two_sided: bool) -> vec3<f32> {
    let split = point_lights_shadowed_split(p, n, two_sided, MAX_STATIC_LIGHTS);
    return split.stat + split.dynamic_light;
}

// Hair0.psh and Hair2.psh read only the three static point slots (c0/c1,
// c5/c6 and c7/c8); neither reads the dynamic c9/c11 light. Their diffuse
// term wraps the normal-light cosine rather than clamping it directly.
fn hair_static_lights(p: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var best = array<vec3<f32>, MAX_STATIC_LIGHTS>();
    var sizes = array<f32, MAX_STATIC_LIGHTS>();
    for (var k = 0u; k < light_slots(); k++) {
        let at = light_at(k);
        if (at < 0 || !light_applies(u32(at))) { continue; }
        let i = u32(at);
        if ((u32(camera.point_color[i].w + 0.5) & 2u) == 0u) { continue; }
        let to = camera.point_pos[i].xyz - p;
        let radius = camera.point_pos[i].w;
        let d = length(to);
        if (d >= radius || d < 1e-4) { continue; }
        let attenuation = cos(1.5707964 * d / radius);
        let wrap = max(0.75 * dot(n, to / d) + 0.25, 0.0);
        let value = camera.point_color[i].rgb * (attenuation * attenuation * wrap);
        let size = value.r + value.g + value.b;
        var weakest = 0u;
        for (var j = 1u; j < MAX_STATIC_LIGHTS; j++) {
            if (sizes[j] < sizes[weakest]) { weakest = j; }
        }
        if (size > sizes[weakest]) { sizes[weakest] = size; best[weakest] = value * local_visibility(i, p); }
    }
    return best[0] + best[1] + best[2];
}

// The irradiance of the static lights (`stat`) and of the dynamic one, apart. A room surface
// (`static1.psh`) multiplies the static lights, like the sun, by the shadow term and the lightmap's
// alpha, and adds the dynamic light as it is.
struct PointLight {
    stat: vec3<f32>,
    dynamic_light: vec3<f32>,
}

fn point_lights_split(p: vec3<f32>, n: vec3<f32>, two_sided: bool, statics: u32) -> PointLight {
    if (dot(n, n) < 1e-12) {
        return PointLight(vec3<f32>(0.0), vec3<f32>(0.0));
    }
    let nn = normalize(n);
    var best = array<vec3<f32>, MAX_STATIC_LIGHTS>();
    var best_size = array<f32, MAX_STATIC_LIGHTS>();
    var dynamic_light = vec3<f32>(0.0);
    var dynamic_size = 0.0;
    for (var k = 0u; k < light_slots(); k++) {
        let at = light_at(k);
        if (at < 0 || !light_applies(u32(at))) {
            continue;
        }
        let i = u32(at);
        let to = camera.point_pos[i].xyz - p;
        let r = camera.point_pos[i].w;
        let d2 = dot(to, to);
        if (d2 >= r * r) {
            continue;
        }
        let d = sqrt(d2);
        let l = to / max(d, 1e-3);
        let c = cos(1.5707964 * d / r);
        var ndl = dot(nn, l);
        if (two_sided) {
            ndl = abs(ndl);
        } else {
            ndl = max(ndl, 0.0);
        }
        let light = camera.point_color[i].rgb * (ndl * c * c);
        let size = light.r + light.g + light.b;
        if ((u32(camera.point_color[i].w + 0.5) & 2u) == 0u) {
            if (size > dynamic_size) {
                dynamic_light = light;
                dynamic_size = size;
            }
            continue;
        }
        // Keep a static light if it beats the weakest kept one.
        var weakest = 0u;
        for (var k = 1u; k < statics; k++) {
            if (best_size[k] < best_size[weakest]) {
                weakest = k;
            }
        }
        if (size > best_size[weakest]) {
            best[weakest] = light;
            best_size[weakest] = size;
        }
    }
    var sum = vec3<f32>(0.0);
    for (var k = 0u; k < MAX_STATIC_LIGHTS; k++) {
        sum += best[k];
    }
    return PointLight(sum * POINT_LIGHT_GAIN, dynamic_light * POINT_LIGHT_GAIN);
}

fn point_lights_shadowed_split(p: vec3<f32>, n: vec3<f32>, two_sided: bool, statics: u32) -> PointLight {
    return point_lights_split_visibility(p, n, two_sided, statics, false);
}

fn point_lights_split_visibility(
    p: vec3<f32>, n: vec3<f32>, two_sided: bool, statics: u32, fabric: bool,
) -> PointLight {
    if (dot(n, n) < 1e-12) {
        return PointLight(vec3<f32>(0.0), vec3<f32>(0.0));
    }
    let nn = normalize(n);
    var best = array<vec3<f32>, MAX_STATIC_LIGHTS>();
    var best_size = array<f32, MAX_STATIC_LIGHTS>();
    var dynamic_light = vec3<f32>(0.0);
    var dynamic_size = 0.0;
    for (var k = 0u; k < light_slots(); k++) {
        let at = light_at(k);
        if (at < 0 || !light_applies(u32(at))) {
            continue;
        }
        let i = u32(at);
        let to = camera.point_pos[i].xyz - p;
        let r = camera.point_pos[i].w;
        let d2 = dot(to, to);
        if (d2 >= r * r) {
            continue;
        }
        let d = sqrt(d2);
        let l = to / max(d, 1e-3);
        let c = cos(1.5707964 * d / r);
        var ndl = dot(nn, l);
        if (two_sided) {
            ndl = abs(ndl);
        } else {
            ndl = max(ndl, 0.0);
        }
        let light = camera.point_color[i].rgb * (ndl * c * c);
        let size = light.r + light.g + light.b;
        if ((u32(camera.point_color[i].w + 0.5) & 2u) == 0u) {
            if (size > dynamic_size) {
                dynamic_light = light * point_visibility(i, p, fabric);
                dynamic_size = size;
            }
            continue;
        }
        // Keep a static light if it beats the weakest kept one.
        var weakest = 0u;
        for (var k = 1u; k < statics; k++) {
            if (best_size[k] < best_size[weakest]) {
                weakest = k;
            }
        }
        if (size > best_size[weakest]) {
            best[weakest] = light * point_visibility(i, p, fabric);
            best_size[weakest] = size;
        }
    }
    var sum = vec3<f32>(0.0);
    for (var k = 0u; k < MAX_STATIC_LIGHTS; k++) {
        sum += best[k];
    }
    return PointLight(sum * POINT_LIGHT_GAIN, dynamic_light * POINT_LIGHT_GAIN);
}

fn point_visibility(i: u32, world: vec3<f32>, fabric: bool) -> f32 {
    if (fabric) {
        return material_local_visibility(i, world);
    }
    return local_visibility(i, world);
}

// Closed form of the six unit-aspect, 90-degree shadow cameras. The caster
// views use the same directions, up vectors and 0.05 m near plane in gpu.rs.
// Keep face selection per tap so filters are continuous across face boundaries.
fn local_projection(slot: u32, ray: vec3<f32>, depth_scale: f32) -> vec4<f32> {
    let a = abs(ray);
    var face: u32;
    var xy: vec2<f32>;
    if (a.x >= a.y && a.x >= a.z) {
        face = select(1u, 0u, ray.x >= 0.0);
        xy = vec2<f32>(select(ray.z, -ray.z, ray.x >= 0.0), ray.y);
    } else if (a.y >= a.z) {
        face = select(3u, 2u, ray.y >= 0.0);
        xy = vec2<f32>(ray.x, select(ray.z, -ray.z, ray.y >= 0.0));
    } else {
        face = select(5u, 4u, ray.z >= 0.0);
        xy = vec2<f32>(select(-ray.x, ray.x, ray.z >= 0.0), ray.y);
    }
    let inverse = 1.0 / max(max(a.x, a.y), max(a.z, 1e-6));
    return vec4<f32>(xy * (0.5 * inverse) + 0.5,
        depth_scale * (1.0 - 0.05 * inverse), f32(slot * 6u + face));
}

// Fixed disk in world-oriented ray space: no screen-space randomization or temporal shimmer.
const LOCAL_DISK = array<vec2<f32>, 24>(
    vec2<f32>(0.144338, 0.000000),
    vec2<f32>(-0.184342, 0.168873),
    vec2<f32>(0.028217, -0.321513),
    vec2<f32>(0.232351, 0.303061),
    vec2<f32>(-0.426393, -0.075423),
    vec2<f32>(0.403917, -0.256939),
    vec2<f32>(-0.135102, 0.502574),
    vec2<f32>(-0.257655, -0.496099),
    vec2<f32>(0.559008, 0.204149),
    vec2<f32>(-0.581555, 0.240057),
    vec2<f32>(0.280348, -0.599087),
    vec2<f32>(0.207170, 0.660490),
    vec2<f32>(-0.624412, -0.361860),
    vec2<f32>(0.732507, -0.161040),
    vec2<f32>(-0.447038, 0.635865),
    vec2<f32>(-0.103276, -0.796974),
    vec2<f32>(0.634013, 0.534347),
    vec2<f32>(-0.853183, 0.035282),
    vec2<f32>(0.622332, -0.619303),
    vec2<f32>(-0.041636, 0.900426),
    vec2<f32>(-0.592151, -0.709594),
    vec2<f32>(0.938032, 0.126211),
    vec2<f32>(-0.794793, 0.552996),
    vec2<f32>(0.217183, -0.965401));

// A point-light map stores perspective depth in six light-facing layers. Estimate average
// blocker distance, then widen the filter with receiver/blocker separation (PCSS).
fn local_visibility(i: u32, world: vec3<f32>) -> f32 {
    // Character shaders do not receive retail sun maps, but this optional point-light
    // enhancement can shade them. Other surfaces retain their authored receiver flag.
    if (object.probe.w > 0.5 && object.flags.x < 0.5) { return 1.0; }
    return material_local_visibility(i, world);
}

fn material_local_visibility(i: u32, world: vec3<f32>) -> f32 {
    var slot = 2u;
    if ((camera.local_shadow_info.x >= 0.0 && i == u32(camera.local_shadow_info.x)) ||
        (camera.local_shadow_info.z >= 0.0 && i == u32(camera.local_shadow_info.z))) { slot = 0u; }
    else if ((camera.local_shadow_info.y >= 0.0 && i == u32(camera.local_shadow_info.y)) ||
        (camera.local_shadow_info.w >= 0.0 && i == u32(camera.local_shadow_info.w))) { slot = 1u; }
    if (slot == 2u) { return 1.0; }
    let light = camera.point_pos[u32(camera.local_shadow_info[slot])];
    let ray = world - light.xyz;
    let distance_to_light = length(ray);
    let far = light.w;
    let near = 0.05;
    let depth_scale = far / (far - near);
    let centre = local_projection(slot, ray, depth_scale);
    if (centre.z < 0.0 || centre.z > 1.0) { return 1.0; }
    if (camera.local_shadow_soft.x <= 0.0) {
        return textureSampleCompareLevel(local_shadow_maps, shadow_sampler, centre.xy, u32(centre.w), centre.z - 0.0015);
    }
    let axis = ray / max(distance_to_light, 0.0001);
    let up = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 0.0), abs(axis.z) > 0.99999);
    let tangent = normalize(cross(up, axis));
    let bitangent = cross(axis, tangent);
    // Search in an angular disk, bounded to avoid fetching distant unrelated geometry.
    let search = min(camera.local_shadow_soft.x / max(distance_to_light, 0.05) * 2.0, 0.15);
    var blocker_ratio = 0.0;
    var blockers = 0.0;
    let dimensions = vec2<i32>(textureDimensions(local_shadow_maps));
    for (var j = 0u; j < 8u; j++) {
        let o = select(vec2<f32>(0.0), LOCAL_DISK[j * 3u], j > 0u) * search;
        let sample_ray = ray + (tangent * o.x + bitangent * o.y) * distance_to_light;
        let q = local_projection(slot, sample_ray, depth_scale);
        let pixel = clamp(vec2<i32>(q.xy * vec2<f32>(dimensions)), vec2<i32>(0), dimensions - vec2<i32>(1));
        let depth = textureLoad(local_shadow_maps, pixel, i32(q.w), 0);
        if (depth < q.z - 0.0015) {
            let blocker_axial = near * far / max(far - depth * (far - near), 0.0001);
            let receiver_axial = max(max(abs(sample_ray.x), abs(sample_ray.y)), abs(sample_ray.z));
            blocker_ratio += blocker_axial / receiver_axial;
            blockers += 1.0;
        }
    }
    if (blockers == 0.0) { return 1.0; }
    let ratio = clamp(blocker_ratio / blockers, 0.01, 1.0);
    let angular = min(camera.local_shadow_soft.x * (1.0 - ratio) / (ratio * max(distance_to_light, 0.05)), 0.15);
    var visibility = 0.0;
    if (camera.local_shadow_soft.y > 0.5) {
        for (var j = 0u; j < 24u; j++) {
            let o = LOCAL_DISK[j] * angular;
            let q = local_projection(slot, ray + (tangent * o.x + bitangent * o.y) * distance_to_light, depth_scale);
            visibility += textureSampleCompareLevel(local_shadow_maps, shadow_sampler, q.xy, u32(q.w), q.z - 0.0015);
        }
        return visibility / 24.0;
    }
    for (var j = 0u; j < 16u; j++) {
        let o = LOCAL_DISK[j * 3u / 2u] * angular;
        let q = local_projection(slot, ray + (tangent * o.x + bitangent * o.y) * distance_to_light, depth_scale);
        visibility += textureSampleCompareLevel(local_shadow_maps, shadow_sampler, q.xy, u32(q.w), q.z - 0.0015);
    }
    return visibility / 16.0;
}

// The sun's visibility at a world point, 1 where it is lit and 0 where it is in shadow. The point
// is tested against the partition it is in (near or far, by `split`), with five taps of the
// engine's filter: the offsets are those of `static1.psh`, decoded from the bytecode, and the map
// texel size they are scaled for is not known (see NOTES). Points outside the map are lit. A draw
// whose mesh has ReceiveRuntimeShadow 0 (`object.probe.w`) does not sample the maps: it is lit.
fn partition_visibility(world: vec3<f32>, layer: u32) -> f32 {
    let lp = camera.shadow_vp[layer] * vec4<f32>(world, 1.0);
    let p = lp.xyz / lp.w;
    let uv = vec2<f32>(0.5 + 0.5 * p.x, 0.5 - 0.5 * p.y);
    if (uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || p.z < 0.0 || p.z > 1.0) {
        return 1.0;
    }
    let taps = array<vec2<f32>, 5>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(-0.00141302, -0.000598593),
        vec2<f32>(0.00141838, -0.00115336),
        vec2<f32>(-0.000141276, -0.00139408),
        vec2<f32>(0.000517439, 0.000440816),
    );
    // The far map is `smpShadowPartition2` (s15) in `static1.psh`: four taps (the centre, c33.xy, c33.zw
    // and c34.xy) at weight 0.25 (`c30.y`). The near map (s7) has a fifth offset, c34.zw, in its blurred
    // channel (pass 460).
    let count = select(5, 4, layer == 1u);
    // The lower-resolution water capture and ripple sampling already filter these edges.
    let capture_count = select(count, 1, camera.water_reflection.y == -1.0);
    var lit = 0.0;
    // The recorded offsets have an unknown reference map size. Treat them as a
    // 1024-texel kernel so higher-resolution maps sharpen rather than keeping a
    // constant world-space blur. Indoor multi-actor projection retains its own scale.
    let outdoor_scale = 1024.0 / f32(textureDimensions(shadow_maps).x);
    for (var i = 0; i < capture_count; i++) {
        let tap = taps[i] * select(outdoor_scale, 0.2, camera.shadow_params.x > 2.5);
        let sample = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + tap, layer, p.z);
        if (camera.shadow_params.x > 1.5) {
            // Ignore blockers more than three metres along the approximate light direction.
            let vp = camera.shadow_vp[layer];
            let depth_per_metre = length(vec3<f32>(vp[0].z, vp[1].z, vp[2].z));
            let close = textureSampleCompareLevel(shadow_maps, shadow_sampler, uv + tap, layer,
                                                   p.z - 3.0 * depth_per_metre);
            lit += sample + 1.0 - close;
        } else {
            lit += sample;
        }
    }
    return lit / f32(capture_count);
}

fn sun_visibility(world: vec3<f32>) -> f32 {
    if (camera.shadow_params.x < 0.5 || object.probe.w > 0.5) {
        return 1.0;
    }
    return directional_shadow_visibility(world);
}

// Added material lobes receive outdoor sun shadows even on meshes whose retail
// shader deliberately skips them. Indoors the map projects actors onto the floor
// from a local fixture; it does not describe sky visibility.
fn material_sun_visibility(world: vec3<f32>) -> f32 {
    if (camera.shadow_params.x != 1.0) {
        return 1.0;
    }
    return directional_shadow_visibility(world);
}

fn directional_shadow_visibility(world: vec3<f32>) -> f32 {
    let d = dot(camera.split.xyz, world) + camera.split.w;
    let layer = select(0u, 1u, d > 0.0);
    let width = camera.shadow_params.w;
    if (width > 0.0 && abs(d) < width) {
        return mix(partition_visibility(world, 0u), partition_visibility(world, 1u),
                   smoothstep(-width, width, d));
    }
    return partition_visibility(world, layer);
}

// The object-id pass: the id of the draw, or 0 where the draw is cut out.
@fragment
fn fs_pick(f: VertexOut) -> @location(0) u32 {
    if (object.flags.z > 0.5 && alpha_rejected(coverage(textureSample(diffuse_tex, tex_sampler, f.uv0).a, f.uv0))) {
        discard;
    }
    if (card_faded(f)) {
        discard;
    }
    return object.ids.x;
}

// The shadow pass: depth only. An alpha-tested card is cut out as in the view, so its shadow has
// its shape. The vertex stages are the main ones, with the camera's view-projection set to the sun's.
// Only the alpha-tested casters' pipelines have this stage (`gpu.rs`, `shadow.rs`): a solid caster
// has none, so no fragment can discard.
@fragment
fn fs_shadow(f: VertexOut) {
    if (object.flags.z > 0.5 && alpha_rejected(coverage(textureSample(diffuse_tex, tex_sampler, f.uv0).a, f.uv0))) {
        discard;
    }
}

// Approximate partial coverage of generated tree canopies in the sun map. The
// shared light-map-space pattern prevents intersecting cards from accumulating
// an unrealistically opaque shadow; local lights retain ordinary cutouts.
@fragment
fn fs_sun_shadow(f: VertexOut) {
    if (object.flags.z > 0.5 && alpha_rejected(coverage(textureSample(diffuse_tex, tex_sampler, f.uv0).a, f.uv0))) {
        discard;
    }
    if (object.flags.z > 3.5) {
        let p = vec2<u32>(f.clip.xy);
        let threshold = (p.x * 3u + p.y * 5u) & 15u;
        if (threshold >= 8u) { discard; }
    }
}
