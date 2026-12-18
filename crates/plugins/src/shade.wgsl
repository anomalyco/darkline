struct Uniforms {
    color_gloss: vec4<f32>,
    coeff: vec4<f32>,
}
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var<storage, read> packed: array<u32>;
@group(0) @binding(2) var<storage, read_write> pixels: array<u32>;

fn shade(h: f32, s: f32, d: f32, g: f32) -> f32 {
    return u.coeff.x + h * u.coeff.y + d * u.coeff.z + s * g * u.coeff.w;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x >= 896u || id.y >= 320u {
        return;
    }
    let i = id.y * 896u + id.x;
    let p = packed[i];
    if (p & 255u) == 0u {
        pixels[i] = 0u;
        return;
    }
    let h = f32((p >> 8u) & 255u) / 255.0;
    let s = f32((p >> 16u) & 255u) / 255.0;
    let d = f32((p >> 24u) & 255u) / 255.0;
    let b = shade(h, s, d, u.color_gloss.w);
    let rgb = clamp(
        u.color_gloss.rgb * min(b, 1.0) + vec3<f32>(max(b - 1.0, 0.0)),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    let r = u32(round(rgb.r * 255.0));
    let g = u32(round(rgb.g * 255.0));
    let bl = u32(round(rgb.b * 255.0));
    pixels[i] = r | (g << 8u) | (bl << 16u) | ((p & 255u) << 24u);
}
