// One draw of a Scaleform (Flash) fill: a batch of triangles with an affine transform to stage
// pixels, a colour multiply and add, and one of four paints. See gui.rs.

struct Params {
    // Stage pixels = row0.x * x + row0.y * y + row0.z, and likewise for y with row1.
    row0: vec4<f32>,
    row1: vec4<f32>,
    // out = clamp(paint * mul + add)
    mul: vec4<f32>,
    add: vec4<f32>,
    // Solid colour (mode 0), and the colour of a glyph (mode 4). For a bitmap (mode 3), xy is the
    // offset of the image in its texture.
    color: vec4<f32>,
    // x: mode (0 solid, 1 linear gradient, 2 radial gradient, 3 bitmap, 4 glyph), yz: the uv scale
    // of a bitmap or glyph (its size in the texture, and the inverse of its pixel size).
    info: vec4<f32>,
    // Target size in pixels. For a glyph, zw: the uv of its top-left texel in the glyph atlas.
    view: vec4<f32>,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VsIn {
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(i: VsIn) -> VsOut {
    let x = p.row0.x * i.pos.x + p.row0.y * i.pos.y + p.row0.z;
    let y = p.row1.x * i.pos.x + p.row1.y * i.pos.y + p.row1.z;
    var o: VsOut;
    o.clip = vec4<f32>(x / p.view.x * 2.0 - 1.0, 1.0 - y / p.view.y * 2.0, 0.0, 1.0);
    o.uv = i.uv;
    return o;
}

@fragment
fn fs_main(i: VsOut) -> @location(0) vec4<f32> {
    let mode = p.info.x;
    // Gradients sample a 256x1 ramp: linear runs along x over -1..1, radial by distance from the
    // centre. Bitmaps sample at the uv scaled to 0..1.
    var uv = i.uv * p.info.yz + p.color.xy;
    if (mode > 0.5 && mode < 1.5) {
        uv = vec2<f32>(i.uv.x * 0.5 + 0.5, 0.5);
    } else if (mode > 1.5 && mode < 2.5) {
        uv = vec2<f32>(length(i.uv), 0.5);
    } else if (mode > 3.5) {
        uv = i.uv * p.info.yz + p.view.zw;
    }
    let sampled = textureSample(tex, samp, uv);
    var c = sampled;
    if (mode < 0.5) {
        c = p.color;
    } else if (mode > 3.5) {
        // A glyph: the text colour, with the atlas's coverage as its alpha
        c = p.color;
    }
    var out = clamp(c * p.mul + p.add, vec4<f32>(0.0), vec4<f32>(1.0));
    if (mode > 3.5) {
        // Colour transforms apply to the glyph before rasterization. Even when
        // alpha is added, transparent texels outside the glyph stay transparent.
        out.a *= sampled.a;
    }
    // Multiply blends premultiplied colour: dst * (1 - a + a * colour)
    if (p.info.w > 0.5) {
        out = vec4<f32>(out.rgb * out.a, out.a);
    }
    return out;
}
