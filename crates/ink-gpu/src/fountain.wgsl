// Fountain pen ink on sized paper: a translucent dye load (Beer-Lambert
// optical depth), pooling in slow thick strokes, a pinned-contact-line rim,
// a subtle iron-gall surface film, and capillary feathering along paper fibers.
// Field channels: r = sqrt(1-d^2)*sqrt(clamp(radius/10,0,1)), g = 1-d,
// b = freshness (1 wet, 0 settled), a = coverage.

fn fountain_to_linear(c: vec3f) -> vec3f {
  let lo = c / 12.92;
  let hi = pow((c + vec3f(0.055)) / 1.055, vec3f(2.4));
  return select(hi, lo, c <= vec3f(0.04045));
}

fn fountain_to_srgb(c: vec3f) -> vec3f {
  let x = clamp(c, vec3f(0.0), vec3f(1.0));
  let lo = x * 12.92;
  let hi = 1.055 * pow(x, vec3f(1.0 / 2.4)) - vec3f(0.055);
  return clamp(select(hi, lo, x <= vec3f(0.0031308)), vec3f(0.0), vec3f(1.0));
}

fn fountain_fibers(p: vec2f, outward: vec2f, px: f32) -> f32 {
  // Ridged, anisotropic noise stretched across the contour makes short
  // cellulose-fiber tendrils. Sub-pixel octaves fade out before they alias.
  let tangent = vec2f(-outward.y, outward.x);
  let rp = vec2f(dot(p, outward), dot(p, tangent));
  let wob = vec2f(
    noise(p * 0.63 + vec2f(4.3, 9.1)),
    noise(p * 0.63 + vec2f(15.7, 2.3))
  ) - vec2f(0.5);
  let q = rp + wob * vec2f(1.1, 1.4);
  let a = noise(vec2f(q.x * 0.52 + 2.7, q.y * 0.92 + 8.4) + wob * 0.8);
  let b = noise(vec2f(q.x * 1.15 + 11.2, q.y * 1.75 + 1.9) + wob * 0.9);
  let c = noise(vec2f(q.x * 2.35 + 19.3, q.y * 3.40 + 5.6) + wob * 1.1);
  let ra = 1.0 - abs(2.0 * a - 1.0);
  let rb = 1.0 - abs(2.0 * b - 1.0);
  let rc = 1.0 - abs(2.0 * c - 1.0);
  let mid_fade = 1.0 - 0.45 * smoothstep(0.32, 0.50, px);
  let fine_fade = 1.0 - smoothstep(0.30, 0.46, px);
  let grain = noise(p * 1.07 + vec2f(31.1, 7.4));
  let raw = 0.56 * ra * ra + 0.22 * mid_fade * rb * rb + 0.16 * fine_fade * rc * rc;
  let mixed = raw * (0.72 + 0.42 * grain) + 0.10 * grain;
  return smoothstep(0.16, 0.86, clamp(mixed, 0.0, 1.0));
}

fn fountain(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
  if (f.a <= 0.0) {
    return vec4f(0.0);
  }

  let px = max(pixel(), 0.0001);
  let g = clamp(f.g, 0.0, 1.0);
  let h = clamp(f.r, 0.0, 1.0);
  let wet = clamp(f.b, 0.0, 1.0);
  let cover = clamp(f.a, 0.0, 1.0);

  // Sample the height and coverage around p for the contour normal and the
  // distance (in logical points) inside the nominal contact line.
  let eps = max(px * 1.5, 0.30);
  let fx1 = field(p + vec2f(eps, 0.0));
  let fx0 = field(p - vec2f(eps, 0.0));
  let fy1 = field(p + vec2f(0.0, eps));
  let fy0 = field(p - vec2f(0.0, eps));
  let grad_h = vec2f(fx1.r - fx0.r, fy1.r - fy0.r) / (2.0 * eps);
  let grad_g = vec2f(fx1.g - fx0.g, fy1.g - fy0.g) / (2.0 * eps);
  let grad_mag = length(grad_g);
  let local_r = clamp(1.0 / max(grad_mag, 0.001), 0.30, 8.0);
  let dist = clamp(g / max(grad_mag, 0.001), 0.0, local_r + 1.0);
  let outward = select(vec2f(0.0, -1.0), -grad_g / max(grad_mag, 0.00001), grad_mag > 0.00001);

  // Capillary wicking: ink follows surface fibers, so the outer band is
  // eroded between tendrils that still reach the nominal contour.
  let fuzz = (0.46 + 0.34 * wet) * (0.70 + 0.60 * noise(p * 0.31 + vec2f(2.2, 6.8)));
  let band = min(fuzz, local_r * 0.58);
  let fiber = fountain_fibers(p, outward, px);
  let erosion = band * (1.0 - fiber);
  let aa = max(px * 0.75, 0.08);
  let wick = smoothstep(erosion - aa, erosion + aa, dist);
  let alpha = cover * wick;
  if (alpha <= 0.001) {
    return vec4f(0.0);
  }
  let thin = smoothstep(0.25, 0.95, wick);

  // Recover clamped radius from h = sqrt(1-d^2)*sqrt(clamp(r/10,0,1)).
  let rim = clamp(g * (2.0 - g), 0.0, 1.0);
  let radius_norm = clamp(h * h / max(rim, 0.05), 0.0, 1.0);
  let thick = smoothstep(0.05, 0.42, radius_norm);
  let heart = smoothstep(0.06, 0.74, rim);

  // Puddling varies slowly across the sheet; pinned edges collect dye.
  let pool_noise = noise(p * 0.17 + vec2f(7.3, 2.1));
  let pool_fine = noise(p * 0.41 + vec2f(1.9, 13.7));
  let puddle = smoothstep(0.22, 0.80, pool_noise * 0.65 + pool_fine * 0.35);
  let pool = clamp(thick * (0.50 + 0.50 * heart) * (0.62 + 0.38 * puddle), 0.0, 1.0);
  let ring = smoothstep(0.0, 0.12, g) * (1.0 - smoothstep(0.16, 0.46, g));
  let tooth = (noise(p * 1.90 + vec2f(5.5, 12.3)) - 0.5) * 0.60
            + (noise(p * 2.70 + vec2f(17.2, 3.8)) - 0.5) * 0.30;

  // Optical depth: hairlines are a thin wash, thick strokes pool darker, and
  // the fresh layer darkens slightly as it settles (iron-gall oxidation).
  var optical = mix(0.60, 1.06, smoothstep(0.03, 0.34, radius_norm));
  optical += 0.42 * pool;
  optical += 0.18 * ring;
  optical += 0.10 * (1.0 - wet);
  optical += 0.16 * tooth;
  optical *= mix(0.70, 1.0, thin);
  optical = clamp(optical, 0.34, 2.02);

  let lin = fountain_to_linear(clamp(color, vec3f(0.0), vec3f(1.0)));
  let body = pow(max(lin, vec3f(0.0005)), vec3f(optical));

  // Meniscus highlight from the upper left: wet gloss while fresh, then a
  // restrained metallic film on pools as the iron-gall layer settles.
  let light_dir = normalize(vec2f(-0.58, -0.81));
  let grad_slope = length(grad_h);
  let in_normal = grad_h / max(grad_slope, 0.00001);
  let facing = clamp(dot(in_normal, -light_dir), 0.0, 1.0);
  let meniscus = smoothstep(0.06, 0.26, g) * (1.0 - smoothstep(0.55, 0.90, g));
  let tight = pow(facing, 9.0) * meniscus;
  let wide = pow(facing, 2.5) * meniscus;
  let gloss_break = 0.72 + 0.28 * noise(p * 0.85 + vec2f(9.4, 4.6));
  let roundness = 0.55 + 0.45 * smoothstep(0.05, 0.40, radius_norm);
  let wet_gloss = (0.75 * tight + 0.25 * wide) * gloss_break * roundness * (0.45 + 0.55 * wet);
  let bloom = noise(p * 0.74 + vec2f(21.3, 6.2));
  let film = thick * (0.35 + 0.65 * puddle) * (0.35 + 0.65 * smoothstep(0.30, 0.78, bloom));
  let dry_sheen = (film + 0.35 * wide * (0.35 + 0.65 * thick)) * (1.0 - 0.50 * wet);

  let sheen_tint = mix(mix(body, vec3f(1.0), 0.55), vec3f(0.88, 0.86, 0.82), 0.42);
  let gloss = clamp(wet_gloss * 0.30, 0.0, 0.30);
  let metal = clamp(dry_sheen * 0.22, 0.0, 0.22);
  var col = mix(body, sheen_tint, gloss);
  col = mix(col, sheen_tint * vec3f(1.0, 0.985, 0.96), metal);

  return vec4f(fountain_to_srgb(col), alpha);
}
