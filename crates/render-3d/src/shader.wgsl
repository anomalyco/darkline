// One shader for all fifteen ISO 32000 /RM render modes and all twelve /LS lighting
// schemes. The pipelines differ only in depth and blend state; a mode is the per-draw
// flags below, so nothing here switches on a mode number.
//
// WebGL2 is the floor (the browser build falls back to it): uniform blocks only, every
// member 16-byte aligned, one 2D texture and a sampler, no storage buffers, no clip
// distances, no fwidth, and the texture sample sits before any discard so it stays in
// uniform control flow.

struct Light {
    dir: vec4<f32>,
    color: vec4<f32>,
};

// 368 bytes. tests/wgsl.rs compares these offsets with the Rust mirror.
struct Frame {
    view: mat4x4<f32>,
    proj: mat4x4<f32>,
    camera_pos: vec4<f32>,
    ambient: vec4<f32>,
    aux_color: vec4<f32>,
    face_color: vec4<f32>,
    // x lights, y clip planes, z /O override opacity (0 = none).
    params: vec4<f32>,
    planes: array<vec4<f32>, 2>,
    lights: array<Light, 4>,
};

// 128 bytes. x lit, y vertex colour (lines, points) or opaque (faces), z depth bias, w emissive lift.
struct Draw {
    model: mat4x4<f32>,
    diffuse: vec4<f32>,
    specular: vec4<f32>,
    emissive: vec4<f32>,
    mode: vec4<f32>,
};

@group(0) @binding(0) var<uniform> frame: Frame;
@group(1) @binding(0) var<uniform> draw: Draw;
@group(2) @binding(0) var diffuse_tex: texture_2d<f32>;
@group(2) @binding(1) var diffuse_sampler: sampler;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
};

fn unit(v: vec3<f32>) -> vec3<f32> {
    return v / max(length(v), 1e-12);
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let l = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = pow((l + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, l / 12.92, l <= vec3<f32>(0.04045));
}

fn to_srgb(c: vec3<f32>) -> vec3<f32> {
    let l = max(c, vec3<f32>(0.0));
    let hi = 1.055 * pow(l, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, l * 12.92, l <= vec3<f32>(0.0031308));
}

// Inside the kept side of every /SA half-space? The planes arrive in the same
// camera-relative space the model matrices produce. Two planes cover the practical
// cases and keep the frame block small enough for WebGL2's uniform budget.
//
// The cut is open: /ST and /SC cut faces need a stencil pass and a depth-stencil
// target, so the geometry is clipped away rather than capped.
fn cut(world: vec3<f32>) -> bool {
    for (var i = 0u; i < 2u; i = i + 1u) {
        if (f32(i) >= frame.params.y) { break; }
        let plane = frame.planes[i];
        if (dot(world, plane.xyz) + plane.w > 0.0) { return true; }
    }
    return false;
}

// Blinn-Phong against the resolved /LS rig. The caller has already turned the normal
// to face the eye, so an open shell lights like a closed one.
fn shade(n: vec3<f32>, view: vec3<f32>, albedo: vec3<f32>, specular: vec3<f32>) -> vec3<f32> {
    var diffuse = frame.ambient.rgb;
    var gloss = vec3<f32>(0.0);
    let count = u32(frame.params.x);
    for (var i = 0u; i < 4u; i = i + 1u) {
        if (i >= count) { break; }
        let light = frame.lights[i];
        let l = -light.dir.xyz;
        let ndl = max(dot(n, l), 0.0);
        diffuse = diffuse + light.color.rgb * ndl;
        let h = unit(l + view);
        gloss = gloss + light.color.rgb * ndl * pow(max(dot(n, h), 0.0), max(draw.specular.w, 1.0));
    }
    return albedo * diffuse + specular * gloss;
}

@vertex
fn vs_main(input: VsIn) -> VsOut {
    let world = (draw.model * vec4<f32>(input.pos, 1.0)).xyz;
    var clip = frame.proj * (frame.view * vec4<f32>(world, 1.0));
    // Outlines sit on the faces they trace; the w multiply applies the bias after the
    // perspective divide. A line drawn on its own (no faces) gets a bias of zero.
    clip.z = clip.z - draw.mode.z * clip.w;
    var out: VsOut;
    out.clip = clip;
    out.world = world;
    out.normal = unit((draw.model * vec4<f32>(input.normal, 0.0)).xyz);
    out.uv = input.uv;
    out.color = input.color;
    return out;
}

@fragment
fn fs_surface(input: VsOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let texel = textureSample(diffuse_tex, diffuse_sampler, input.uv);
    if (cut(input.world)) { discard; }
    let albedo = to_linear(draw.diffuse.rgb) * to_linear(input.color.rgb) * to_linear(texel.rgb);
    var alpha = draw.diffuse.a * input.color.a * texel.a;
    if (frame.params.z > 0.0) { alpha = frame.params.z; }
    if (draw.mode.y > 0.5) { alpha = 1.0; }
    // Open shells are common in exported models: turn the normal, never cull.
    var n = unit(input.normal);
    if (!front) { n = -n; }
    let view = unit(frame.camera_pos.xyz - input.world);
    var lit = to_linear(draw.emissive.rgb);
    if (draw.mode.x > 0.5) {
        lit = lit + shade(n, view, albedo, to_linear(draw.specular.rgb));
    } else {
        lit = lit + albedo;
    }
    lit = lit + albedo * draw.mode.w;
    let a = clamp(alpha, 0.0, 1.0);
    return vec4<f32>(to_srgb(lit) * a, a);
}

@fragment
fn fs_line(input: VsOut) -> @location(0) vec4<f32> {
    if (cut(input.world)) { discard; }
    var albedo = frame.aux_color.rgb;
    var alpha = frame.aux_color.a;
    if (draw.mode.y > 0.5) {
        albedo = draw.diffuse.rgb * input.color.rgb;
        alpha = draw.diffuse.a * input.color.a;
    }
    albedo = to_linear(albedo);
    var lit = albedo;
    if (draw.mode.x > 0.5) {
        let view = unit(frame.camera_pos.xyz - input.world);
        lit = shade(unit(input.normal), view, albedo, vec3<f32>(0.0, 0.0, 0.0));
    }
    let a = clamp(alpha, 0.0, 1.0);
    return vec4<f32>(to_srgb(lit) * a, a);
}
