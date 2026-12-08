// The iOS 3D viewport's shader: feature for feature the same pipeline as
// crates/render-3d/src/shader.wgsl (the desktop, web and Android renderer), so a model looks the
// same everywhere. One vertex and two fragment entry points cover all fifteen ISO 32000 /RM
// render modes and all twelve /LS lighting schemes: a mode is per-draw flags, never a switch on a
// mode number, and the core resolves a lighting scheme to at most four distant lights plus
// ambient before the draw.
//
// Baseline: Apple family 2, so the iOS Simulator (which redirects to the host GPU and reports
// that family) runs this too. No geometry stage, no barycentrics, no programmable blending, no
// texture-level-of-detail tricks; the frame block is 368 bytes at offset 0 so it sits well inside
// the simulator's 64 KB constant-buffer limit and its 256-byte offset alignment.
//
// Colours: the core's materials are linear, vertex colours and uniforms are straight sRGB, and
// the drawable is a plain bgra8Unorm layer: this shader converts to linear light, shades, and
// encodes back to sRGB on the way out, exactly as the wgsl does. Diffuse textures are
// rgba8Unorm for the same reason - an _srgb format would linearise on sample and the manual
// to_linear below would apply twice.

#include <metal_stdlib>
using namespace metal;

struct Light3D {
    float4 dir;    // the direction the rays travel
    float4 color;  // linear rgb, w unused
};

// 368 bytes; Model3DRenderer asserts its Swift mirror is the same size.
struct Frame3D {
    float4x4 view;         // world to camera, translation included
    float4x4 projection;   // camera to clip, z in [0, 1]
    float4 cameraPos;      // eye in scene space
    float4 ambient;        // linear rgb
    float4 auxColor;       // /AC: edges and points that follow the artwork
    float4 faceColor;      // /FC: faces a mode paints flat (kept for shape parity)
    float4 params;         // x lights, y clip planes, z /O opacity override (0 = none)
    float4 planes[2];      // /SA half-spaces in scene space: dot(p, xyz) + w <= 0 is kept
    Light3D lights[4];
};

// 128 bytes.
struct Draw3D {
    float4x4 model;    // node world: the model's object space to scene space
    float4 diffuse;    // straight sRGB rgb and opacity
    float4 specular;   // straight sRGB rgb and the Phong exponent
    float4 emissive;   // straight sRGB rgb and the emissive lift
    float4 mode;       // x lit, y vertex colour, z depth bias, w unused
};

// The blocks are shared with the Swift mirrors (Model3DRenderer's asserts check the same
// numbers), and the vertex record is the core's 36-byte Reader3DVertex.
static_assert(sizeof(Frame3D) == 368, "the frame block must stay 368 bytes");
static_assert(sizeof(Draw3D) == 128, "the draw block must stay 128 bytes");
static_assert(sizeof(Light3D) == 32, "a light must stay 32 bytes");

// 36 bytes, Reader3DVertex: position, normal, uv, straight sRGB RGBA8.
struct VertexIn {
    float3 pos     [[attribute(0)]];
    float3 normal  [[attribute(1)]];
    float2 uv      [[attribute(2)]];
    float4 color   [[attribute(3)]];
};

struct VertexOut {
    float4 clip    [[position]];
    float3 world;
    float3 normal;
    float2 uv;
    float4 color;
};

static inline float3 unit(float3 v) {
    return v / max(length(v), 1e-12f);
}

static inline float3 to_linear(float3 c) {
    float3 l = clamp(c, float3(0.0f), float3(1.0f));
    float3 hi = pow((l + float3(0.055f)) / 1.055f, float3(2.4f));
    return select(hi, l / 12.92f, l <= float3(0.04045f));
}

static inline float3 to_srgb(float3 c) {
    float3 l = max(c, float3(0.0f));
    float3 hi = 1.055f * pow(l, float3(1.0f / 2.4f)) - 0.055f;
    return select(hi, l * 12.92f, l <= float3(0.0031308f));
}

// Inside the kept side of every /SA half-space? The core hands the planes in scene space
// (crates/pdf3d's CrossSection::plane_vec4, the space Reader3DNode.world maps into), so this is
// dot(world, xyz) + w; the wgsl transforms them to its camera-relative space for the same test.
// Two planes cover the practical cases; the cut is open because /ST and /SC caps need a stencil.
static inline bool cut(float3 world, constant Frame3D &frame) {
    for (uint i = 0; i < 2; ++i) {
        if (float(i) >= frame.params.y) { break; }
        float4 plane = frame.planes[i];
        if (dot(world, plane.xyz) + plane.w > 0.0f) { return true; }
    }
    return false;
}

// Blinn-Phong against the resolved /LS rig. The caller has already turned the normal to face the
// eye, so an open shell lights like a closed one.
static inline float3 shade(float3 n, float3 view, float3 albedo, float3 specular,
                           constant Frame3D &frame, constant Draw3D &draw) {
    float3 diffuse = frame.ambient.rgb;
    float3 gloss = float3(0.0f);
    uint count = uint(frame.params.x);
    for (uint i = 0; i < 4; ++i) {
        if (i >= count) { break; }
        float3 l = -frame.lights[i].dir.xyz;
        float ndl = max(dot(n, l), 0.0f);
        diffuse += frame.lights[i].color.rgb * ndl;
        float3 h = unit(l + view);
        gloss += frame.lights[i].color.rgb * ndl * pow(max(dot(n, h), 0.0f), max(draw.specular.w, 1.0f));
    }
    return albedo * diffuse + specular * gloss;
}

vertex VertexOut vs_main(VertexIn in [[stage_in]],
                         constant Frame3D &frame [[buffer(1)]],
                         constant Draw3D &draw [[buffer(2)]]) {
    float4 world = draw.model * float4(in.pos, 1.0f);
    float4 clip = frame.projection * (frame.view * world);
    // Outlines sit on the faces they trace; the w multiply applies the bias after the
    // perspective divide. A line drawn on its own (no faces) gets a bias of zero.
    clip.z -= draw.mode.z * clip.w;
    VertexOut out;
    out.clip = clip;
    out.world = world.xyz;
    out.normal = unit((draw.model * float4(in.normal, 0.0f)).xyz);
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

fragment float4 fs_surface(VertexOut in [[stage_in]],
                           constant Frame3D &frame [[buffer(0)]],
                           constant Draw3D &draw [[buffer(1)]],
                           bool frontFacing [[front_facing]],
                           texture2d<float> diffuseTex [[texture(0)]],
                           sampler diffuseSampler [[sampler(0)]]) {
    // The sample sits before any discard so it stays in uniform control flow (as in the wgsl).
    float4 texel = diffuseTex.sample(diffuseSampler, in.uv);
    if (cut(in.world, frame)) { discard_fragment(); }
    float3 albedo = to_linear(draw.diffuse.rgb) * to_linear(in.color.rgb) * to_linear(texel.rgb);
    float alpha = draw.diffuse.a * in.color.a * texel.a;
    if (frame.params.z > 0.0f) { alpha = frame.params.z; }
    // Open shells are common in exported models: turn the normal, never cull.
    float3 n = unit(in.normal);
    if (!frontFacing) { n = -n; }
    float3 view = unit(frame.cameraPos.xyz - in.world);
    float3 lit = to_linear(draw.emissive.rgb);
    if (draw.mode.x > 0.5f) {
        lit += shade(n, view, albedo, to_linear(draw.specular.rgb), frame, draw);
    } else {
        lit += albedo;
    }
    lit += albedo * draw.mode.w;
    float a = clamp(alpha, 0.0f, 1.0f);
    // Premultiplied: the transparent and line pipelines blend with (one, one-minus-source-alpha).
    return float4(to_srgb(lit) * a, a);
}

fragment float4 fs_line(VertexOut in [[stage_in]],
                        constant Frame3D &frame [[buffer(0)]],
                        constant Draw3D &draw [[buffer(1)]]) {
    if (cut(in.world, frame)) { discard_fragment(); }
    float3 albedo = frame.auxColor.rgb;
    float alpha = frame.auxColor.a;
    if (draw.mode.y > 0.5f) {
        // A point batch paints its material's own colour; an edge follows /AC (black).
        albedo = draw.diffuse.rgb * in.color.rgb;
        alpha = draw.diffuse.a * in.color.a;
    }
    albedo = to_linear(albedo);
    float3 lit = albedo;
    if (draw.mode.x > 0.5f) {
        float3 view = unit(frame.cameraPos.xyz - in.world);
        lit = shade(unit(in.normal), view, albedo, float3(0.0f), frame, draw);
    }
    float a = clamp(alpha, 0.0f, 1.0f);
    return float4(to_srgb(lit) * a, a);
}
