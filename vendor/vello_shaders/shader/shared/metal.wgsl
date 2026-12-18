// Rune's Metal translator passes these WGSL builtins through as undefined MSL calls.
// Keep the other backends on their native intrinsics.
fn bit_count(x: u32) -> u32 {
    let a = x - ((x >> 1u) & 0x55555555u);
    let b = (a & 0x33333333u) + ((a >> 2u) & 0x33333333u);
    return (((b + (b >> 4u)) & 0x0f0f0f0fu) * 0x01010101u) >> 24u;
}

fn trailing_zeros(x: u32) -> u32 {
    return bit_count((~x) & (x - 1u));
}

fn lowest_bit(x: u32) -> u32 {
    return select(trailing_zeros(x), 0xffffffffu, x == 0u);
}

fn highest_bit(x: u32) -> u32 {
    var v = x | (x >> 1u);
    v |= v >> 2u;
    v |= v >> 4u;
    v |= v >> 8u;
    return bit_count(v | (v >> 16u)) - 1u;
}

fn decode_rgba(v: u32) -> vec4f {
    return vec4f(vec4u(v, v >> 8u, v >> 16u, v >> 24u) & vec4u(255u)) / 255.0;
}

fn encode_rgba(v: vec4f) -> u32 {
    let p = vec4u(round(clamp(v, vec4f(0.0), vec4f(1.0)) * 255.0));
    return p.x | (p.y << 8u) | (p.z << 16u) | (p.w << 24u);
}

// The stroke miter limit is a half in the low 16 bits of the style word.
fn decode_half(v: u32) -> f32 {
    let sign = (v & 0x8000u) << 16u;
    let exponent = (v >> 10u) & 31u;
    let mantissa = v & 1023u;
    if exponent == 0u {
        return bitcast<f32>(sign | bitcast<u32>(f32(mantissa) * 0.000000059604644775390625));
    }
    let biased = select(exponent + 112u, 255u, exponent == 31u);
    return bitcast<f32>(sign | (biased << 23u) | (mantissa << 13u));
}
