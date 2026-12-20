struct View {
    pixel_size: vec4f,
    color: vec4f,
};
@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var field: texture_2d<f32>;
@group(0) @binding(2) var ink_sampler: sampler;

@vertex fn vs_present(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4f {
    let x = f32((vertex << 1u) & 2u);
    let y = f32(vertex & 2u);
    return vec4f(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs_outline(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let uv = pos.xy * view.pixel_size.x / vec2f(448.0, 160.0);
    let ink = textureSampleLevel(field, ink_sampler, uv, 0.);
    return vec4f(view.color.rgb, ink.a);
}
