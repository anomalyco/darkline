// Liquid ink bead: Beer-Lambert pigment over the field's dome thickness,
// a pinned capillary meniscus, a short internal caustic band, and anisotropic
// studio highlights that tighten and settle as freshness falls from 1 to 0.
// Field channels: r = dome height, g = depth (1 - d), b = fresh, a = coverage.

// A single direction from the upper left. The tangent component of the half
// vector is compressed below the normal one, so highlights stretch along the
// stroke instead of forming a plastic dot.
fn blood_dir() -> vec3f { return normalize(vec3f(-0.46, -0.66, 0.59)); }

fn blood(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
    if (f.a <= 0.0) {
        return vec4f(0.0);
    }
    let px = max(pixel(), 0.0001);

    // Gentle coordinate warp softens the geometric capsule contour into a
    // surface-tension edge and breaks the ridges at segment joins.
    let w1 = vec2f(
        noise(p * 0.07 + vec2f(7.1, 3.3)),
        noise(p * 0.07 + vec2f(41.2, 17.9))
    ) - vec2f(0.5);
    let w2 = vec2f(
        noise(p * 0.23 + vec2f(13.7, 5.1)),
        noise(p * 0.23 + vec2f(29.3, 37.4))
    ) - vec2f(0.5);
    let q = p + w1 * 1.1 + w2 * 0.45;
    let fs = field(q);
    if (fs.a <= 0.0 && fs.g <= 0.0) {
        return vec4f(0.0);
    }

    // Central differences of height and depth give the local bevel normal and
    // the capsule radius (|grad(1 - d)| = 1 / r inside a single capsule).
    let eps = max(px * 0.86, 0.39);
    let fx1 = field(q + vec2f(eps, 0.0));
    let fx0 = field(q - vec2f(eps, 0.0));
    let fy1 = field(q + vec2f(0.0, eps));
    let fy0 = field(q - vec2f(0.0, eps));
    let h = clamp(fs.r, 0.0, 1.0);
    let depth = clamp(fs.g, 0.0, 1.0);
    let fresh = clamp(fs.b, 0.0, 1.0);
    let cover = clamp(fs.a, 0.0, 1.0);
    let grad_h = vec2f(fx1.r - fx0.r, fy1.r - fy0.r) / (2.0 * eps);
    let grad_d = vec2f(fx1.g - fx0.g, fy1.g - fy0.g) / (2.0 * eps);
    let radius = clamp(1.0 / max(length(grad_d), 0.015), 0.7, 14.0);
    let edge = depth * radius;
    let alpha = cover * (0.52 + 0.48 * smoothstep(0.0, 0.46 * px, edge));
    if (alpha <= 0.0) {
        return vec4f(0.0);
    }

    // Height slope in logical points; the clamp keeps the bevel from folding
    // back past grazing. Fresh ink carries stronger capillary ripples.
    var slope = grad_h * (radius * 0.85);
    let slope_len = length(slope);
    if (slope_len > 2.4) {
        slope *= 2.4 / slope_len;
    }
    slope += (vec2f(
        noise(p * 0.62 + vec2f(3.1, 8.7)),
        noise(p * 0.62 + vec2f(19.4, 2.2))
    ) - vec2f(0.5)) * (0.10 + 0.08 * fresh);
    slope += (vec2f(
        noise(p * 1.7 + vec2f(5.3, 1.1)),
        noise(p * 1.7 + vec2f(11.2, 23.4))
    ) - vec2f(0.5)) * (0.03 + 0.05 * fresh);
    let nz = inverseSqrt(1.0 + dot(slope, slope));
    let n = vec3f(-slope * nz, nz);
    let tangent_len = length(slope);
    let tangent = select(
        vec2f(1.0, 0.0),
        vec2f(-slope.y, slope.x) / max(tangent_len, 1e-5),
        tangent_len > 1e-5
    );

    let light = blood_dir();
    let half_raw = normalize(light + vec3f(0.0, 0.0, 1.0));
    let half_t = dot(half_raw.xy, tangent);
    let half_aniso = normalize(vec3f(
        half_raw.xy - tangent * (half_t * 0.62),
        half_raw.z
    ));
    let ndl = max(dot(n, light), 0.0);
    let ndh = clamp(dot(n, half_aniso), 0.0, 1.0);
    let ndh_sharp = clamp(dot(n, half_raw), 0.0, 1.0);

    // Dimensional optical depth: a thick bead pools darker, the shadow flank
    // is denser than the lit flank, and settling slowly densifies the layer.
    let pig = clamp(color, vec3f(0.002), vec3f(1.0));
    let absorb = -log(pig);
    let pool = 0.86 + 0.22 * smoothstep(0.52, 0.78, h);
    let lit = smoothstep(0.15, 0.82, ndl);
    let thickness = 0.29 + 3.78 * pow(max(h, 0.0001), 1.32) * pool
        * (0.94 + 0.12 * fresh) * (0.72 + 0.85 * (1.0 - lit));
    let trans = exp(-absorb * thickness);
    let deep = pow(pig, vec3f(1.38)) * 0.44 + pig * 0.05;

    // Contact-line meniscus: a deep maroon outline and a softer inner shadow
    // on the side turned away from the light.
    let rim = 1.0 - smoothstep(
        0.10 * px,
        1.22 + 0.20 * fresh + 0.5 * px,
        edge
    );
    let inner_band = 1.0 - smoothstep(0.0, 3.8 + 0.8 * px, edge);

    // Anisotropic highlights: a broad sheen, a tight wet core and a narrow
    // glint, broken along the stroke so it never reads as a uniform tube.
    let breakup = clamp(
        0.55
            + 0.50 * noise(p * vec2f(0.16, 0.21) + vec2f(11.3, 4.7))
            + 0.26 * noise(p * vec2f(0.43, 0.55) + vec2f(2.7, 9.1)),
        0.35,
        1.25
    );
    let sheen = pow(ndh, 4.0) * 0.006;
    let core = pow(ndh, 34.0 + 6.0 * fresh) * 0.22;
    // Widen a subpixel glint by the angular footprint of the texel,
    // attenuating its peak so the reflected energy remains bounded.
    let footprint = px / max(radius, 0.7);
    let filter_width = 1.0 + 22.0 * footprint * footprint;
    let glint = pow(ndh_sharp, (110.0 + 20.0 * fresh) / filter_width) * 0.72;
    let gloss = (0.84 + 0.20 * fresh) * (0.90 + 0.10 * fresh);
    // A soft strip on the left and a dimmer return on the right.
    let refl = reflect(vec3f(0.,0.,-1.), n);
    let axis = normalize(vec3f(-0.61, -0.73, 0.35));
    let side = dot(refl, normalize(vec3f(0.73, -0.61, 0.)));
    let strip = pow(clamp(dot(refl, axis) + 0.46 * side * side, 0., 1.), 52. / filter_width);
    let bounce = pow(max(0., dot(refl, normalize(vec3f(0.77, 0.53, 0.24)))), 44.);
    var spec = (sheen + core + (glint + 1.06 * strip + 0.54 * bounce) * inverseSqrt(filter_width)) * breakup * gloss;

    // Selective Fresnel: Schlick at the ink/air interface only where the
    // meniscus faces the light, so the rim glints instead of wrapping plastic.
    let f0 = 0.032 + 0.010 * fresh;
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - nz, 5.0);
    let out_len = max(length(grad_h), 1e-6);
    let outward = -grad_h / out_len;
    let light_xy = normalize(light.xy);
    let face = max(dot(outward, light_xy), 0.0);
    spec += fresnel * smoothstep(0.05, 0.60, face)
        * (0.40 + 0.35 * fresh) * breakup * 0.30;
    spec = clamp(spec * (1.0 - 0.80 * rim), 0.0, 0.94);

    // Light piped through the thin inner shoulder: brighter, still saturated
    // pigment rather than a white ring, strongest on the far flank.
    let away = 1.0 - smoothstep(-0.05, 0.55, face);
    let inner = (1.0 - rim) * inner_band;
    let caustic = min(
        0.34,
        inner * (0.05 + 0.18 * away + 0.08 * smoothstep(0.05, 0.75, face))
    );
    let thin = exp(-absorb * (thickness * 0.72));

    // A little internal scatter keeps deep pigment from collapsing to black
    // and lifts the selected hue without desaturating it.
    var body = trans
        + pig * (0.040 * ndl * (1.0 - exp(-1.8 * thickness)))
        + pow(pig, vec3f(0.8)) * (0.020 * (1.0 - exp(-1.6 * thickness)));
    body *= (1.0 - 0.14 * inner) * (1.0 - 0.34 * away * inner);
    body = mix(body, thin, caustic);
    body = mix(body, deep, 0.94 * rim);

    // Tiny trapped inclusions only in deep pools. A fixed cell centre,
    // dark lip and a partial reflected crescent survive a DPI change.
    if h > 0.56 && depth > 0.44 {
        let cell = floor(p / 4.2);
        let pick = hash(cell);
        let centre = 4.2 * (cell + vec2f(0.30) + vec2f(hash(cell+7.0),hash(cell-9.0)) * 0.40);
        let d = p - centre;
        let r = 0.29 + 0.40 * hash(cell+31.0);
        let rr = length(d);
        let pool = smoothstep(0.56,0.72,h) * smoothstep(0.44,0.69,depth) * smoothstep(0.76,0.89,pick);
        let lip = 1.0 - smoothstep(0.02,0.16 + px * 0.67,abs(rr-r));
        let facing = max(0.0, dot(d / max(rr,0.001),light_xy));
        body *= 1.0 - pool * lip * 0.34;
        spec += pool * lip * facing * facing * 0.53;
    }

    // Specular reflection picks up a trace of the ink's own colour.
    let spec_col = vec3f(0.90) + 0.10 * pig;
    let rgb = clamp(mix(body, spec_col, spec), vec3f(0.0), vec3f(1.0));
    return vec4f(rgb, alpha);
}
