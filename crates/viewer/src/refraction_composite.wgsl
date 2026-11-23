@group(0) @binding(0) var scene: texture_2d<f32>;
@group(0) @binding(1) var field: texture_2d<f32>;
@group(0) @binding(2) var linear_sampler: sampler;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let corners = array(vec2<f32>(-1,-1), vec2<f32>(3,-1), vec2<f32>(-1,3));
    return vec4<f32>(corners[i], 0, 1);
}
@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(p.xy);
    let dimensions = vec2<f32>(textureDimensions(field));
    let vector = textureLoad(field, pixel, 0);
    if (vector.a == 1.0) { return textureLoad(scene, pixel, 0); }
    let uv = p.xy / dimensions;
    let shift = (vector.rg * 2.0 - 1.0) * 0.1 * vec2<f32>(dimensions.y / dimensions.x, 1.0);
    let dest = clamp(uv + shift, vec2<f32>(0.0), vec2<f32>(1.0));
    // Distortion.psh rejects a lookup that landed outside the displacement field.
    let target_vector = textureSampleLevel(field, linear_sampler, dest, 0.0).rg;
    if (all(abs(target_vector - vec2<f32>(127.0 / 255.0)) < vec2<f32>(0.001))) {
        return textureLoad(scene, pixel, 0);
    }
    return textureSampleLevel(scene, linear_sampler, dest, 0.0);
}
