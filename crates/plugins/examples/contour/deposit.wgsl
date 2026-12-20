// Capsule deposit into the Rgba8Unorm heightfield, max blended per channel:
// vec4(sqrt(1 - d^2) * sqrt(clamp(r / 10, 0, 1)), 1 - d, fresh, coverage).

struct InkDeposit {
    pixel_size: vec4f,
};

@group(0) @binding(0) var<uniform> ink_deposit: InkDeposit;

struct DepositOut {
    @builtin(position) clip: vec4f,
    @location(0) p: vec2f,
    @location(1) @interpolate(flat) a: vec4f,
    @location(2) @interpolate(flat) b: vec4f,
};

@vertex
fn vs_deposit(@builtin(vertex_index) vertex: u32, @location(0) a: vec4f, @location(1) b: vec4f) -> DepositOut {
    let u = f32(vertex >> 1u);
    let v = f32(vertex & 1u);
    let rmax = max(max(a.z, b.z), 0.0);
    let delta = b.xy - a.xy;
    let len = length(delta);
    let tangent = select(vec2f(1.0, 0.0), delta / max(len, 1e-6), len > 1e-5);
    let normal = vec2f(-tangent.y, tangent.x);
    let pad = rmax + 2.0 * ink_deposit.pixel_size.x;
    let p = mix(a.xy - tangent * pad, b.xy + tangent * pad, u) + normal * ((v * 2.0 - 1.0) * pad);
    let clip = vec2f(p.x * (2.0 / 448.0) - 1.0, 1.0 - p.y * (2.0 / 160.0));
    var result: DepositOut;
    result.clip = vec4f(clip, 0.0, 1.0);
    result.p = p;
    result.a = a;
    result.b = b;
    return result;
}

@fragment
fn fs_deposit(frag: DepositOut) -> @location(0) vec4f {
    let ba = frag.b.xy - frag.a.xy;
    let pa = frag.p - frag.a.xy;
    // Closest point on the envelope of linearly changing discs. Projecting
    // onto the centreline alone leaves a scallop at each pressure knot.
    let l2 = max(dot(ba, ba), 1e-8);
    let dr = frag.b.z - frag.a.z;
    let cross_dist = abs(pa.x * ba.y - pa.y * ba.x);
    let shift = dr * cross_dist * inverseSqrt(max(l2 - dr * dr, 1e-8));
    let h = select(clamp((dot(pa, ba) + shift) / l2, 0., 1.),
                   select(0., 1., dr > 0.), dr * dr >= l2);
    let r = mix(frag.a.z, frag.b.z, h);
    let dist = length(frag.p - (frag.a.xy + ba * h));
    let d = dist / max(r, 1e-4);
    let coverage = clamp(0.5 - (dist - r) / max(ink_deposit.pixel_size.x, 1e-6), 0.0, 1.0);
    if coverage <= 0.0 {
        return vec4f(0.0);
    }
    let cap = sqrt(max(1.0 - d * d, 0.0));
    let height = cap * sqrt(clamp(r / 10.0, 0.0, 1.0));
    let depth = clamp(1.0 - d, 0.0, 1.0);
    let fresh = mix(frag.a.w, frag.b.w, h);
    if fresh > ink_deposit.pixel_size.y { return vec4f(0.0); }
    return vec4f(height, depth, fresh, coverage);
}
