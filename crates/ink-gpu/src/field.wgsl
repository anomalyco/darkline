// Shared sampling and noise helpers for the ink material functions.
// p is in logical 448 x 160 pad points, y down, the same space as frame segments.

struct InkView {
    pixel_size: vec4f,
    color: vec4f,
};

@group(0) @binding(0) var<uniform> ink_view: InkView;
@group(0) @binding(1) var ink_field_tex: texture_2d<f32>;
@group(0) @binding(2) var ink_field_sampler: sampler;

// Logical size of one output pixel.
fn pixel() -> f32 {
    return ink_view.pixel_size.x;
}

// Bilinear heightfield sample: x height, y depth, z freshness, w coverage.
fn field(p: vec2f) -> vec4f {
    let uv = clamp(p, vec2f(0.0), vec2f(448.0, 160.0)) / vec2f(448.0, 160.0);
    return textureSampleLevel(ink_field_tex, ink_field_sampler, uv, 0.0);
}

fn hash(cell: vec2f) -> f32 {
    let p = cell + ink_view.pixel_size.yz;
    var q = fract(vec3f(p.x, p.y, p.x) * vec3f(0.1031, 0.1030, 0.0973));
    q += vec3f(dot(q, q.yzx + vec3f(33.33)));
    return fract((q.x + q.y) * q.z);
}

fn noise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    let a = hash(i);
    let b = hash(i + vec2f(1.0, 0.0));
    let c = hash(i + vec2f(0.0, 1.0));
    let d = hash(i + vec2f(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
