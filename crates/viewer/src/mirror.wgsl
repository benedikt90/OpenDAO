// Draw the authored panel against the depth established by its regular material.
struct Camera { view_proj: mat4x4<f32> }
struct Object { model: mat4x4<f32> }
struct Reflection {
    view_proj: mat4x4<f32>,
    // xy: fraction of the texture used by the cropped viewport. z: coverage fade. w: tinted glass.
    viewport: vec4<f32>,
}
@group(0) @binding(0) var<uniform> camera: Camera;
@group(1) @binding(0) var<uniform> object: Object;
@group(1) @binding(1) var panel: texture_2d<f32>;
@group(1) @binding(3) var panel_sampler: sampler;
@group(2) @binding(0) var<uniform> capture: Reflection;
@group(2) @binding(1) var reflection: texture_2d<f32>;
@group(2) @binding(2) var linear_sampler: sampler;

struct Vertex {
    @builtin(position) clip: vec4<f32>,
    @location(0) reflected: vec3<f32>,
    @location(1) uv: vec2<f32>,
}

@vertex
fn vs_mirror(@location(0) position: vec3<f32>, @location(2) uv: vec2<f32>) -> Vertex {
    let world = object.model * vec4<f32>(position, 1.0);
    let reflected = capture.view_proj * world;
    return Vertex(camera.view_proj * world, reflected.xyw, uv);
}

@fragment
fn fs_mirror(f: Vertex) -> @location(0) vec4<f32> {
    let sample_uv = f.reflected.xy / f.reflected.z * vec2<f32>(0.5, -0.5) + 0.5;
    let size = vec2<f32>(textureDimensions(reflection));
    let half_texel = 0.5 / size;
    let uv = clamp(sample_uv * capture.viewport.xy, half_texel, capture.viewport.xy - half_texel);
    let glass = textureSample(panel, panel_sampler, f.uv).rgb;
    let bright = max(glass.r, max(glass.g, glass.b));
    let dark = min(glass.r, min(glass.g, glass.b));
    // The atlas carries the dark surround and tarnish. Retain those markings over the capture.
    let silver = (1.0 - smoothstep(0.075, 0.18, bright - dark)) * smoothstep(0.07, 0.31, bright);
    let scene = textureSample(reflection, linear_sampler, uv).rgb;
    let tinted = capture.viewport.w > 0.5;
    let attenuation = select(mix(vec3<f32>(0.78), vec3<f32>(0.96), glass),
                             mix(vec3<f32>(0.22), vec3<f32>(1.0), glass), tinted);
    let weight = select(0.92 * silver, 0.65, tinted);
    return vec4<f32>(scene * attenuation, weight * capture.viewport.z);
}
