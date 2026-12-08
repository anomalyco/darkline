// Copies a rectangle of a rendered Rgba8Unorm texture into a pass the host owns,
// premultiplied, cut to a rounded rectangle, encoding to linear light when the pass's
// target is an sRGB format. This is the same present shader crates/render-gpu blits
// pages with (present.rs), kept here so the 3D viewport lands with the same clip,
// premultiplication and colour-space rule; the two move into one crate when the
// compositor is shared.
//
// struct U: rect (target pixels), dst (target size, then the source's origin in the
// target), flags.x (1 to encode linear light), clip (x0 y0 x1 y1, target pixels) and
// corner radii (top left, top right, bottom right, bottom left).

struct U {
    rect: vec4<f32>,
    dst: vec4<f32>,
    flags: vec4<f32>,
    clip: vec4<f32>,
    radii: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var src: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let p = mix(u.rect.xy, u.rect.zw, c);
    return vec4<f32>(p.x / u.dst.x * 2.0 - 1.0, 1.0 - p.y / u.dst.y * 2.0, 0.0, 1.0);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

// How much of the pixel centred at p the clip covers: its rounded rectangle's signed
// distance, anti-aliased over a pixel, as the host's own shapes are.
fn clip_cover(p: vec2<f32>) -> f32 {
    let half = (u.clip.zw - u.clip.xy) * 0.5;
    let q = p - (u.clip.xy + half);
    let r = abs(select(select(u.radii.x, u.radii.y, q.x > 0.0), select(u.radii.w, u.radii.z, q.x > 0.0), q.y > 0.0));
    let d = abs(q) - half + vec2<f32>(r);
    return clamp(0.5 - (length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0) - r), 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dim = vec2<i32>(textureDimensions(src));
    // A copy is 1:1 (the source is the rect's size, and dim / size is 1), and a target
    // capped under the rect's size stretches instead: a 3D viewport past the device's
    // largest texture can be drawn smaller and upscaled rather than cut short.
    let size = max(u.rect.zw - u.rect.xy, vec2<f32>(1.0));
    let xy = clamp(vec2<i32>(floor((pos.xy + u.dst.zw) * vec2<f32>(dim) / size)), vec2<i32>(0), dim - 1);
    let c = textureLoad(src, xy, 0);
    let rgb = select(c.rgb, to_linear(c.rgb), u.flags.x > 0.5);
    let a = c.a * clip_cover(pos.xy);
    return vec4<f32>(rgb * a, a);
}
