// Particle vectors are stored in the A/G channels of the shipped normal textures.
// The material loader repacks these into R/G, with modifier coverage in A.
struct Camera { view_proj: mat4x4<f32> }
@group(0) @binding(0) var<uniform> camera: Camera;
@group(1) @binding(0) var warp_tex: texture_2d<f32>;
@group(1) @binding(1) var warp_sampler: sampler;
struct MaskVertex {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) view_position: vec3<f32>,
    @location(2) gain_and_coverage: vec2<f32>,
}
@vertex
fn mask_vs(@location(0) p: vec3<f32>, @location(1) uv: vec2<f32>,
           @location(2) params: vec4<f32>) -> MaskVertex {
    let clip = camera.view_proj * vec4<f32>(p, 1.0);
    let rows = transpose(camera.view_proj);
    let right = normalize(rows[0].xyz);
    let up = normalize(rows[1].xyz);
    let depth_fade = max(1.0 - abs(clip.w) / max(params.y, 0.0001), params.z);
    return MaskVertex(clip, uv, vec3<f32>(dot(p, right), dot(p, up), dot(p, cross(right, up))),
                      vec2<f32>(params.x, params.w * depth_fade));
}
@fragment
fn mask_fs(f: MaskVertex) -> @location(0) vec4<f32> {
    let warp = textureSample(warp_tex, warp_sampler, f.uv);
    let xy = warp.rg * 2.0 - 1.0;
    let slope = vec3<f32>(xy, sqrt(max(0.0, 1.0 - dot(xy, xy))));
    // The generated quads and effect meshes carry UVs and positions. Recover their
    // screen-space tangent axes so rotating a particle also rotates the displacement.
    let ux = dpdx(f.uv); let uy = dpdy(f.uv);
    let px = dpdx(f.view_position); let py = dpdy(f.view_position);
    let det = ux.x * uy.y - uy.x * ux.y;
    var direction = xy;
    if (abs(det) > 1e-14) {
        let t = normalize((px * uy.y - py * ux.y) * sign(det));
        let b = normalize((py * ux.x - px * uy.x) * sign(det));
        let n = normalize(cross(t, b));
        direction = (t * slope.x + b * slope.y + n * slope.z).xy * vec2<f32>(1.0, -1.0);
    }
    let coverage = warp.a * f.gain_and_coverage.y;
    if (coverage <= 0.0001) { discard; }
    // DistortionGeom.psh scales the direction by 0.1 and packs XY into UNORM.
    return vec4<f32>(0.5 + 0.05 * direction * coverage * f.gain_and_coverage.x, 0.0, 0.707107);
}
