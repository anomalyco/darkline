// Fullscreen material pass: straight RGBA sRGB to the Rgba8Unorm output texture.

fn ink_color() -> vec3f {
    return ink_view.color.rgb;
}

@vertex
fn vs_present(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4f {
    let x = f32((vertex << 1u) & 2u);
    let y = f32(vertex & 2u);
    return vec4f(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_blood(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    if f.a <= 0.0 {
        return vec4f(0.0);
    }
    return blood(p, f, ink_color());
}

@fragment
fn fs_watercolor(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    return watercolor(p, f, ink_color());
}

@fragment
fn fs_fountain(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    if f.a <= 0.0 {
        return vec4f(0.0);
    }
    return fountain(p, f, ink_color());
}

@fragment
fn fs_ballpoint(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let p = pos.xy * pixel();
    let f = field(p);
    if f.a <= 0.0 {
        return vec4f(0.0);
    }
    return ballpoint(p, f, ink_color());
}
