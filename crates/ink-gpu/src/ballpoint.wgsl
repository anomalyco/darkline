// Ballpoint: viscous oil-based paste rolled onto paper by a steel ball.
// Pressure (the local capsule radius) sets the film load and presses it into
// paper tooth; light, fast strokes touch only fibre tips and skip. The ball's
// groove leaves a faint lighter centre rail, and stalled turns and stroke ends
// collect pooled, darker goop with a waxy gloss. Field channels:
// r = sqrt(1-d^2)*sqrt(clamp(radius/10,0,1)), g = 1-d, b = freshness (1 wet,
// 0 settled), a = coverage.

fn ballpoint_radius(f: vec4f) -> f32 {
  let h = clamp(f.r, 0.0, 1.0);
  let g = clamp(f.g, 0.0, 1.0);
  let rim = clamp(g * (2.0 - g), 0.0, 1.0);
  return clamp(10.0 * h * h / max(rim, 0.055), 0.0, 5.5);
}

fn ballpoint_tooth(p: vec2f, px: f32) -> f32 {
  // Crossed stretched noises are cellulose fibres; the isotropic layer is
  // pulp grain, and the fine octave fades out before it aliases at preview.
  let fibre_a = noise(vec2f(p.x * 0.55 + 4.3, p.y * 1.55 + 9.1));
  let fibre_b = noise(vec2f(p.x * 1.60 + 14.7, p.y * 0.62 + 2.6));
  let pulp = noise(p * 1.05 + vec2f(8.2, 5.4));
  let fine_fade = 1.0 - smoothstep(0.28, 0.46, px);
  let micro = noise(p * 2.30 + vec2f(1.1, 12.8));
  let norm = 0.68 + 0.16 * fine_fade;
  let height = (0.22 * fibre_a + 0.22 * fibre_b + 0.24 * pulp
              + 0.16 * fine_fade * micro) / norm;
  return clamp(0.5 + (height - 0.5) * 1.10, 0.0, 1.0);
}

fn ballpoint(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
  let cover = clamp(f.a, 0.0, 1.0);
  if (cover <= 0.0005) {
    return vec4f(0.0);
  }
  let px = max(pixel(), 0.0001);
  let h = clamp(f.r, 0.0, 1.0);
  let g = clamp(f.g, 0.0, 1.0);
  let wet = clamp(f.b, 0.0, 1.0);
  let base = clamp(color, vec3f(0.0), vec3f(1.0));

  // Recover the capsule's ball radius: it rises at slow, pressure-heavy turns.
  let radius = ballpoint_radius(f);
  let pressure = smoothstep(0.38, 1.55, radius);
  let film = clamp(h * 2.55 + 0.12 * g, 0.0, 1.0);
  let slow = noise(p * 0.33 + vec2f(4.7, 9.2));
  let load = clamp(film * (0.84 + 0.20 * pressure) + 0.06 * (slow - 0.5), 0.0, 1.0);

  // Pooling at turns, stops and stroke ends: compare local thickness with
  // four neighbours, so a bend or rounded cap raises a bead even when dry.
  let off = clamp(radius * 1.6, 1.2, 3.2);
  let avg_r = 0.25 * (
    ballpoint_radius(field(p + vec2f(off, 0.0)))
    + ballpoint_radius(field(p - vec2f(off, 0.0)))
    + ballpoint_radius(field(p + vec2f(0.0, off)))
    + ballpoint_radius(field(p - vec2f(0.0, off)))
  );
  let peak = clamp((radius - avg_r) / max(radius, 0.25), 0.0, 1.0);
  let turn = smoothstep(0.06, 0.28, peak);
  let thick = smoothstep(0.66, 1.15, radius) * smoothstep(0.22, 0.62, g);
  let pool_noise = noise(p * 0.58 + vec2f(17.3, 4.1)) * 0.62
                 + noise(p * 1.31 + vec2f(6.4, 12.9)) * 0.38;
  let bead = smoothstep(0.36, 0.62, pool_noise);
  let pool = clamp(thick * (0.25 + 0.75 * turn) * (0.35 + 0.65 * bead), 0.0, 1.0);

  // Paper tooth: pressure and pooled paste press into valleys; light fast
  // strokes only catch the raised fibre tips, leaving pinholes and speckle.
  let tooth = ballpoint_tooth(p, px);
  let firm = clamp(0.38 + 0.34 * pressure + 0.28 * load + 0.45 * pool + 0.08 * wet, 0.0, 1.0);
  let thr = mix(0.34, 0.08, firm);
  let bite = smoothstep(thr, thr + 0.20, tooth);
  var grain = 1.0 - (1.0 - bite) * 0.85;
  grain = mix(grain, 1.0, smoothstep(0.35, 0.85, pool));

  // The groove across the ball leaves a lighter centre rail on broad strokes.
  let broad = smoothstep(0.60, 1.15, radius);
  let centre = smoothstep(0.70, 0.96, g);
  let rail_noise = noise(p * 0.60 + vec2f(9.1, 2.4)) * 0.65
                 + noise(p * 1.25 + vec2f(3.2, 14.8)) * 0.35;
  let split = smoothstep(0.46, 0.84, rail_noise) * centre * broad
            * (1.0 - 0.80 * pressure) * (1.0 - 0.90 * pool);
  let split_ragged = split * (0.55 + 0.45 * noise(p * 1.60 + vec2f(7.7, 1.3)));

  // Intermittent starvation opens short skips on thin, fast strokes; full
  // pressure and pooled ink fill them back in.
  let skip_noise = noise(p * 0.39 + vec2f(21.7, 7.3)) * 0.70
                 + noise(p * 0.91 + vec2f(5.2, 15.8)) * 0.30;
  let starve = smoothstep(0.70, 0.86, skip_noise);
  let centre_rail = centre * broad;
  let skip_gate = clamp(1.0 - 0.72 * pressure, 0.18, 1.0)
                * (1.0 - 0.90 * pool)
                * (1.0 - 0.25 * broad * pressure)
                * (1.0 - 0.30 * wet);
  var skip = 1.0 - starve * skip_gate * (0.72 + 0.28 * centre_rail);
  skip = mix(skip, 1.0, smoothstep(0.35, 0.85, pool));

  let ink_alpha = clamp(grain * (1.0 - 0.18 * split_ragged) * skip, 0.0, 1.0);
  let alpha = cover * clamp(0.84 + 0.16 * load, 0.0, 1.0) * ink_alpha;
  if (alpha <= 0.001) {
    return vec4f(0.0);
  }

  // Dense paste and pooled ink carry more pigment; paste squeezed to the
  // contact edge leaves a slightly darker rim.
  let depth = clamp(0.22 * load + 0.20 * pressure + 0.58 * pool, 0.0, 1.0);
  var shade = 1.0 + (0.50 - 1.0) * depth;
  let rim_dark = smoothstep(0.06, 0.22, g) * (1.0 - smoothstep(0.25, 0.62, g));
  shade = shade * (1.0 - 0.16 * rim_dark * (0.5 + 0.5 * pressure));
  shade = shade * (1.0 - 0.04 * wet);
  var col = base * shade;

  // Waxy sheen from the dome slope: satin on pools, glossy while fresh, then
  // it settles to dry paste. All lifts stay on the selected hue.
  let eps = max(px * 1.25, 0.22);
  let gx = (field(p + vec2f(eps, 0.0)).r - field(p - vec2f(eps, 0.0)).r) / (2.0 * eps);
  let gy = (field(p + vec2f(0.0, eps)).r - field(p - vec2f(0.0, eps)).r) / (2.0 * eps);
  let normal = normalize(vec3f(-gx * 2.2, -gy * 2.2, 1.0));
  let light = normalize(vec3f(-0.60, -0.70, 0.34));
  let half_vec = normalize(light + vec3f(0.0, 0.0, 1.0));
  let ndh = max(dot(normal, half_vec), 0.0);
  let satin = pow(ndh, 6.0) * (0.035 + 0.16 * pool + 0.05 * pressure) * (1.0 - 0.45 * wet);
  let pool_sheen = (pow(ndh, 4.0) * 0.22 + pow(ndh, 22.0) * 0.44) * pool;
  let wet_gloss = (pow(ndh, 30.0) * 0.26 + pow(ndh, 8.0) * 0.08) * wet
                * (0.55 + 0.45 * pressure);
  let sheen_break = 0.72 + 0.28 * noise(p * 1.70 + vec2f(2.2, 6.6));
  let spec = clamp((satin + pool_sheen + wet_gloss) * sheen_break
                   * smoothstep(0.12, 0.45, g), 0.0, 0.58);
  let tint = mix(base, vec3f(1.0), 0.72);
  col = mix(col, tint, spec);

  return vec4f(clamp(col, vec3f(0.0), vec3f(1.0)), alpha);
}
