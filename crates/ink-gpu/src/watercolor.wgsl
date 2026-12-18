// Transparent watercolor pigment layer over PDF paper. Pigment thickness is mapped to
// reflectance with two-flux Kubelka-Munk (Curtis et al., Computer-Generated Watercolor,
// SIGGRAPH 1997): wet washes creep outward and dry into pinned, pigment-rich rims
// (Deegan et al., Nature 389, 1997), settle into paper tooth, and backrun into pale
// rings with dark frilled fronts. No paper is painted: only pigment and its alpha.

fn watercolor_fbm(p: vec2f) -> f32 {
  var q = p;
  var amp = 0.5;
  var v = 0.0;
  for (var i = 0; i < 4; i = i + 1) {
    v += amp * noise(q);
    q = vec2f(1.6 * q.x - 1.2 * q.y, 1.2 * q.x + 1.6 * q.y) + vec2f(17.1, 31.7);
    amp *= 0.5;
  }
  return v / 0.9375;
}

// Two-flux Kubelka-Munk reflectance of a pigment layer over white paper for per-channel
// absorption k and thickness x. Scattering is low (0.04), keeping glazes transparent.
fn watercolor_km(k: vec3f, x: f32) -> vec3f {
  let s = 0.04;
  let a = vec3f(1.0) + k / s;
  let b = sqrt(max(a * a - vec3f(1.0), vec3f(1e-8)));
  let sx = b * (s * x);
  let sh = sinh(sx);
  let ch = cosh(sx);
  let den = a * sh + b * ch;
  let rl = sh / den;
  let tl = b / den;
  return clamp(rl + tl * tl / max(vec3f(1.0) - rl, vec3f(1e-4)), vec3f(0.0), vec3f(1.0));
}

// Samples one 12-direction ring around p and returns (weighted coverage, weighted fresh).
// Three rings approximate the capillary spread beyond the drawn contour.
fn watercolor_ring(p: vec2f, base_ang: f32, ridx: f32, rbase: f32, wt: f32) -> vec2f {
  var acc = vec2f(0.0);
  for (var i = 0; i < 12; i = i + 1) {
    let fi = f32(i);
    let ang = base_ang + (fi + ridx * 0.37) * 0.52359878;
    let wob = 0.72 + 0.56 * noise(vec2f(p.x * 0.16 + fi * 3.1 + ridx * 7.7, p.y * 0.16 + fi * 1.7 - ridx * 2.3));
    let g = field(p + vec2f(cos(ang), sin(ang)) * (rbase * wob));
    let w = wt * g.a / 12.0;
    acc += vec2f(w, w * g.b);
  }
  return acc;
}

fn watercolor(p: vec2f, f: vec4f, color: vec3f) -> vec4f {
  // Palette calibration: KM(k, 1) reproduces color over white, so washes keep the hue
  // while alpha and density carry dilution, glazing and pooling.
  let k = -log(clamp(color, vec3f(0.012), vec3f(0.998))) * 0.52;

  let base_ang = 6.2831853 * (noise(vec2f(p.x * 0.09 + 11.3, p.y * 0.09 + 4.7)) - 0.5) / 12.0;
  let t0 = watercolor_ring(p, base_ang, 0.0, 0.88, 0.42);
  let t1 = watercolor_ring(p, base_ang, 1.0, 1.64, 0.34);
  let t2 = watercolor_ring(p, base_ang, 2.0, 2.90, 0.24);
  let h_acc = t0.x + t1.x + t2.x;
  if (h_acc == 0.0 && f.a == 0.0) { return vec4f(0.0); }
  let f_acc = t0.y + t1.y + t2.y;
  let halo_fresh = clamp(f_acc / max(h_acc, 1e-5), 0.0, 1.0);

  // Paper tooth (fine, medium, coarse and fibre ridge). Fine grain is capped by pixel size
  // so the 2x preview does not alias while the 4x export resolves more tooth.
  let px = max(pixel(), 0.0001);
  let fine_freq = 1.65;
  let fine = mix(0.5, noise(p * fine_freq + vec2f(5.3, 1.7)), 1.0 - 0.62 * smoothstep(0.27, 0.75, px));
  let med = noise(vec2f(p.x * 0.42 + 2.2, p.y * 0.42 + 9.4));
  let coarse = noise(vec2f(p.x * 0.12 + 7.1, p.y * 0.12 + 3.3));
  let ridge = 1.0 - abs(2.0 * noise(vec2f(p.x * 0.72 + 3.4, p.y * 0.72 + 8.8)) - 1.0);
  let tooth = clamp((0.55 * fine + 0.25 * ridge + 0.20 * med - 0.5) * 2.0, -1.0, 1.0);

  let cov = clamp(f.a, 0.0, 1.0);
  let age = 1.0 - clamp(f.b, 0.0, 1.0);
  let dry = smoothstep(0.0, 1.0, age);
  var tau = 0.0;

  if (cov > 0.001) {
    let core = clamp(f.g, 0.0, 1.0);
    // Recover radius in points from the deposited profile h = sqrt(1-d^2)*sqrt(r/10).
    let rad = clamp(10.0 * f.r * f.r / max(core * (2.0 - core), 1e-4), 0.6, 9.0);
    let edge_warp = (coarse - 0.5) * 1.6 + (med - 0.5) * 0.9 + (fine - 0.5) * 0.35;
    let edge_dist = max(core * rad, 0.0) + edge_warp * mix(0.65, 1.0, dry);
    let rim_width = max(mix(1.65, 1.15, dry) + (med - 0.5) * 0.5, 0.35);
    let rim = exp(-edge_dist / rim_width);
    let rim_gain = mix(0.30, 1.0, dry);
    var body = (0.50 + 0.075 * dry) * (0.86 + 0.26 * smoothstep(0.8, 6.0, rad));
    let cloud = watercolor_fbm(vec2f(p.x * 0.10 + age * 0.30 + 3.7, p.y * 0.10 - age * 0.12 + 8.1)) - 0.5;
    body *= 1.0 + mix(0.72, 0.92, dry) * cloud;
    // Pigment leaves the interior as the pinned contact line evaporates, pooling at the rim.
    var ti = body * (1.0 - 0.30 * rim * rim_gain) + (0.31 * rim_gain) * rim;

    // Cauliflower backruns: a warped level set spreads with age; its front accumulates
    // pigment as a frilled dark ring while the interior is flushed pale.
    let qx = p.x + (watercolor_fbm(vec2f(p.x * 0.11 + 1.3, p.y * 0.11 + 5.9)) - 0.5) * 14.0;
    let qy = p.y + (watercolor_fbm(vec2f(p.x * 0.11 + 8.3, p.y * 0.11 + 2.9)) - 0.5) * 10.0;
    var fb = watercolor_fbm(vec2f(qx * 0.075 + age * 0.18 + 4.2, qy * 0.075 - age * 0.10 + 6.6));
    fb += (noise(vec2f(qx * 0.85 + 1.1, qy * 0.85 + 7.2)) - 0.5) * 0.035 + (fine - 0.5) * 0.018;
    let thr = mix(0.58, 0.47, smoothstep(0.05, 0.95, age));
    let db = fb - thr;
    let in_bloom = smoothstep(-0.012, 0.03, db);
    let bd = db - 0.015;
    let bloom_ring = exp(-(bd * bd) / 0.0036);
    let bloom_patch = smoothstep(0.32, 0.54, watercolor_fbm(vec2f(p.x * 0.034 + 0.4, p.y * 0.034 + 9.1)));
    ti += bloom_patch * (bloom_ring * 0.37 - in_bloom * 0.21);
    ti = max(ti, 0.03);

    // Granulation: pigment grains settle into paper hollows, strongest in a wet wash.
    let gran = 0.38 + 0.08 * (1.0 - dry);
    ti *= 1.0 + gran * tooth;
    tau += ti * cov;
  }

  // Wet bleed and outer bloom front beyond the drawn contour.
  if (h_acc > 0.005 && cov < 0.999) {
    let h_age = 1.0 - halo_fresh;
    let h_dry = smoothstep(0.0, 1.0, h_age);
    // The threshold drops as the wash dries, pushing the front outward until pinned.
    let front = mix(0.40, 0.07, smoothstep(0.0, 1.0, h_age));
    let qx = p.x + (watercolor_fbm(vec2f(p.x * 0.13 + 3.1, p.y * 0.13 + 1.9)) - 0.5) * 10.0;
    let qy = p.y + (watercolor_fbm(vec2f(p.x * 0.13 + 7.3, p.y * 0.13 + 6.2)) - 0.5) * 8.0;
    let hn = watercolor_fbm(vec2f(qx * 0.20 + 9.2 + 0.15 * h_age, qy * 0.20 + 4.2 - 0.10 * h_age)) - 0.5;
    let hn2 = noise(vec2f(qx * 1.05 + 2.2, qy * 1.05 + 6.1)) - 0.5;
    let hsig = h_acc + (hn * 0.10 + hn2 * 0.025 + (fine - 0.5) * 0.020) * smoothstep(0.0, 0.4, h_age + 0.2);
    let fw = mix(0.055, 0.020, smoothstep(0.0, 1.0, h_age));
    let mask = smoothstep(front - fw, front + fw, hsig);
    let rw = max(0.042 + (med - 0.5) * 0.018, 0.016);
    let rd = hsig - front - 0.012;
    let ring = exp(-(rd * rd) / (rw * rw));
    var tau_h = (0.28 + 0.09 * h_dry) * mask;
    tau_h += (0.46 + 0.18 * h_dry) * ring * smoothstep(front - fw * 0.3, front + fw * 0.8, hsig);
    tau_h *= 1.0 + (0.36 + 0.08 * (1.0 - h_dry)) * tooth;
    let hcloud = watercolor_fbm(vec2f(p.x * 0.10 + h_age * 0.25 + 5.7, p.y * 0.10 - h_age * 0.10 + 2.1)) - 0.5;
    tau_h *= 1.0 + 0.72 * hcloud * mask;
    tau += max(tau_h, 0.0) * (1.0 - cov);
  }

  if (tau < 0.004) {
    return vec4f(0.0);
  }

  let r = watercolor_km(k, tau * 0.93);
  let mn = min(r.x, min(r.y, r.z));
  let alpha = clamp(1.0 - mn, 0.0, 1.0);
  if (alpha < 1e-4) {
    return vec4f(0.0);
  }
  // Straight colour that composites to the KM reflectance over white.
  let rgb = clamp((r - vec3f(mn)) / alpha, vec3f(0.0), vec3f(1.0));
  return vec4f(rgb, alpha);
}
