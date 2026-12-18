//! Software rasterizer for ink frames: the same capsule heightfield the GPU deposits,
//! shaded per material with straight sRGB RGBA output.

use crate::{Frame, Material};

const PAD_W: f32 = 448.0;
const PAD_H: f32 = 160.0;
/// Watercolor wash reaches this far past the contour, in logical points.
const WATER_BLEED: f32 = 4.0;

type Rgb = [f32; 3];

struct Grid {
    w: usize,
    h: usize,
    sx: f32,
    sy: f32,
    /// Logical size of one output pixel.
    aa: f32,
}

/// Renders a frame into a transparent straight-alpha sRGB RGBA8 buffer.
pub fn raster(frame: &Frame, width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let Some(len) = w.checked_mul(h) else {
        return Vec::new();
    };
    let Some(bytes) = len.checked_mul(4) else {
        return Vec::new();
    };
    let mut out = vec![0u8; bytes];
    if len == 0 {
        return out;
    }
    let grid = Grid {
        w,
        h,
        sx: width as f32 / PAD_W,
        sy: height as f32 / PAD_H,
        aa: (PAD_W / width as f32).max(PAD_H / height as f32),
    };
    let track_sdf = matches!(frame.material, Material::Watercolor | Material::Fountain);
    let mut field = vec![[0.0f32; 4]; len];
    let mut sdf = if track_sdf {
        vec![f32::INFINITY; len]
    } else {
        Vec::new()
    };
    deposit(&grid, frame, &mut field, &mut sdf);
    {
        let mut canvas = Canvas {
            grid: &grid,
            seed: frame.seed,
            field: &field,
            out: &mut out,
        };
        match frame.material {
            Material::Blood => canvas.shade_blood(frame.color),
            Material::Watercolor => canvas.shade_watercolor(frame.color, &sdf),
            Material::Fountain => canvas.shade_fountain(frame.color, &sdf),
            Material::Ballpoint => canvas.shade_ballpoint(frame.color),
        }
    }
    out
}

/// Deposits every capsule with per-channel max blending into the heightfield.
fn deposit(grid: &Grid, frame: &Frame, field: &mut [[f32; 4]], sdf: &mut [f32]) {
    let water = frame.material == Material::Watercolor;
    let track_sdf = water || frame.material == Material::Fountain;
    let pad = if water { WATER_BLEED } else { grid.aa };
    let wf = grid.w as f32;
    let hf = grid.h as f32;
    let inv_sx = 1.0 / grid.sx;
    let inv_sy = 1.0 / grid.sy;
    for seg in &frame.segments {
        let [ax, ay, ar, af] = seg.a;
        let [bx, by, br, bf] = seg.b;
        let finite = ax.is_finite()
            && ay.is_finite()
            && ar.is_finite()
            && af.is_finite()
            && bx.is_finite()
            && by.is_finite()
            && br.is_finite()
            && bf.is_finite();
        if !finite || (ar <= 0.0 && br <= 0.0) {
            continue;
        }
        let rmax = ar.max(br);
        let x0 = (((ax.min(bx) - rmax - pad) * grid.sx).floor().max(0.0) as usize).min(grid.w);
        let x1 = (((ax.max(bx) + rmax + pad) * grid.sx).ceil().clamp(0.0, wf) as usize).min(grid.w);
        let y0 = (((ay.min(by) - rmax - pad) * grid.sy).floor().max(0.0) as usize).min(grid.h);
        let y1 = (((ay.max(by) + rmax + pad) * grid.sy).ceil().clamp(0.0, hf) as usize).min(grid.h);
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let dx = bx - ax;
        let dy = by - ay;
        let len2 = dx * dx + dy * dy;
        let inv_len2 = if len2 > 1e-12 { 1.0 / len2 } else { 0.0 };
        let inv_aa = 1.0 / grid.aa;
        for py in y0..y1 {
            let ly = (py as f32 + 0.5) * inv_sy;
            let row = py * grid.w;
            for px in x0..x1 {
                let lx = (px as f32 + 0.5) * inv_sx;
                let t = (((lx - ax) * dx + (ly - ay) * dy) * inv_len2).clamp(0.0, 1.0);
                let ox = lx - (ax + dx * t);
                let oy = ly - (ay + dy * t);
                let r = (ar + (br - ar) * t).max(1e-4);
                let dist = (ox * ox + oy * oy).sqrt();
                let sd = dist - r;
                let idx = row + px;
                if track_sdf && sd < sdf[idx] {
                    sdf[idx] = sd;
                }
                let cov = (0.5 - sd * inv_aa).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let d = dist / r;
                let height = (1.0 - d * d).max(0.0).sqrt() * (r * 0.1).min(1.0).sqrt();
                let depth = (1.0 - d).clamp(0.0, 1.0);
                let fresh = (af + (bf - af) * t).clamp(0.0, 1.0);
                let f = &mut field[idx];
                f[0] = f[0].max(height);
                f[1] = f[1].max(depth);
                f[2] = f[2].max(fresh);
                f[3] = f[3].max(cov);
            }
        }
    }
}

struct Canvas<'a> {
    seed: u32,
    grid: &'a Grid,
    field: &'a [[f32; 4]],
    out: &'a mut [u8],
}

impl Canvas<'_> {
    fn put(&mut self, idx: usize, rgb: Rgb, alpha: f32) {
        let a = quant(alpha);
        if a == 0 {
            return;
        }
        let o = idx * 4;
        self.out[o] = quant(rgb[0]);
        self.out[o + 1] = quant(rgb[1]);
        self.out[o + 2] = quant(rgb[2]);
        self.out[o + 3] = a;
    }

    /// Heightfield gradient in logical units for one channel.
    fn grad(&self, channel: usize, x: usize, y: usize) -> [f32; 2] {
        let g = self.grid;
        let xm = x.saturating_sub(1);
        let xp = (x + 1).min(g.w - 1);
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(g.h - 1);
        let row = y * g.w;
        let gx = if xp > xm {
            (self.field[row + xp][channel] - self.field[row + xm][channel]) * g.sx
                / (xp - xm) as f32
        } else {
            0.0
        };
        let gy = if yp > ym {
            (self.field[yp * g.w + x][channel] - self.field[ym * g.w + x][channel]) * g.sy
                / (yp - ym) as f32
        } else {
            0.0
        };
        [gx, gy]
    }

    fn normal(&self, x: usize, y: usize) -> Rgb {
        let d = self.grad(0, x, y);
        let nx = -(d[0] * 5.0);
        let ny = -(d[1] * 5.0);
        let inv = 1.0 / (nx * nx + ny * ny + 1.0).sqrt();
        [nx * inv, ny * inv, inv]
    }

    fn shade_blood(&mut self, color: Rgb) {
        let c = clamp_color(color);
        let deep = [c[0] * c[0] * 0.62, c[1] * c[1] * 0.62, c[2] * c[2] * 0.62];
        let mid = [c[0] * 0.86, c[1] * 0.86, c[2] * 0.86];
        let (l, hv) = key_light();
        let g = self.grid;
        for y in 0..g.h {
            let py = (y as f32 + 0.5) / g.sy + ((self.seed >> 8) & 255) as f32;
            let row = y * g.w;
            for x in 0..g.w {
                let idx = row + x;
                let f = self.field[idx];
                let cov = f[3];
                if cov <= 0.0 {
                    continue;
                }
                let t = f[1].clamp(0.0, 1.0);
                let fresh = f[2].clamp(0.0, 1.0);
                let px = (x as f32 + 0.5) / g.sx + (self.seed & 255) as f32;
                let swirl = noise(px * 0.42 + 2.0, py * 0.42 + 7.0);
                let body_mix = ramp(0.04, 0.62, t);
                let glow = 0.13 * t * t * (0.85 + 0.30 * swirl);
                let var = 0.93 + 0.12 * swirl;
                let n = self.normal(x, y);
                let ndl = (n[0] * l[0] + n[1] * l[1] + n[2] * l[2]).max(0.0);
                let ndh = (n[0] * hv[0] + n[1] * hv[1] + n[2] * hv[2]).max(0.0);
                let lit = 0.70 + 0.36 * ndl;
                let spec =
                    ((ndh.powf(72.0) + 0.12 * ndh.powf(12.0)) * (1.0 + 0.40 * fresh)).min(1.0);
                let wet = 0.05 * fresh;
                let b0 = (deep[0] + (mid[0] - deep[0]) * body_mix + c[0] * glow) * var;
                let b1 = (deep[1] + (mid[1] - deep[1]) * body_mix + c[1] * glow) * var;
                let b2 = (deep[2] + (mid[2] - deep[2]) * body_mix + c[2] * glow) * var;
                let rgb = [
                    b0 * lit + c[0] * wet + spec,
                    b1 * lit + c[1] * wet + spec,
                    b2 * lit + c[2] * wet + spec,
                ];
                let alpha = cov * (0.90 + 0.10 * ramp(0.0, 0.35, t));
                self.put(idx, rgb, alpha);
            }
        }
    }

    fn shade_watercolor(&mut self, color: Rgb, sdf: &[f32]) {
        let c = clamp_color(color);
        let dark = dark_ink(c);
        let wash_base = [c[0] * 0.95, c[1] * 0.95, c[2] * 0.95];
        let bleed_col = [c[0] * 0.90, c[1] * 0.90, c[2] * 0.90];
        let g = self.grid;
        for y in 0..g.h {
            let py = (y as f32 + 0.5) / g.sy + ((self.seed >> 8) & 255) as f32;
            let row = y * g.w;
            for x in 0..g.w {
                let idx = row + x;
                let f = self.field[idx];
                let cov = f[3];
                let sd = sdf[idx];
                if cov <= 0.0 && sd >= WATER_BLEED {
                    continue;
                }
                let px = (x as f32 + 0.5) / g.sx + (self.seed & 255) as f32;
                let broad = noise(px * 0.14 + 3.1, py * 0.14 + 8.7);
                let edge = noise(px * 0.55 + 11.0, py * 0.55 + 4.0);
                let fine = noise(px * 1.85 + 0.7, py * 1.85 + 5.4);
                let reach = (1.6 + 1.5 * edge + 0.55 * broad).min(WATER_BLEED);
                let bleed = if sd < reach {
                    let k = (1.0 - sd.max(0.0) / reach).clamp(0.0, 1.0);
                    k * k * (0.70 + 0.30 * fine)
                } else {
                    0.0
                };
                let bleed_alpha = bleed * 0.30;
                let mut wash_alpha = 0.0;
                let mut wash_col = wash_base;
                if cov > 0.0 {
                    let t = f[1].clamp(0.0, 1.0);
                    let fresh = f[2].clamp(0.0, 1.0);
                    let rim = 1.0 - ramp(0.0, 0.32, t);
                    let mottle = 0.68 + 0.32 * noise(px * 0.11 + 5.3, py * 0.11 + 2.1);
                    let grain = (0.90 + 0.10 * fine + 0.05 * fresh).min(1.0);
                    let dried = 0.90 + 0.10 * (1.0 - fresh);
                    wash_alpha = ((0.50 + 0.30 * mottle) * grain * dried
                        + rim * (0.28 + 0.10 * mottle))
                        .min(0.97);
                    wash_col = mix_color(
                        wash_base,
                        dark,
                        (rim * (0.55 + 0.35 * broad)).clamp(0.0, 1.0),
                    );
                }
                let w_wash = wash_alpha * cov;
                let w_bleed = bleed_alpha * (1.0 - cov);
                let alpha = (w_wash + w_bleed).clamp(0.0, 0.97);
                if alpha <= 0.0 {
                    continue;
                }
                let rgb = mix_color(bleed_col, wash_col, w_wash / (w_wash + w_bleed));
                self.put(idx, rgb, alpha);
            }
        }
    }

    fn shade_fountain(&mut self, color: Rgb, sdf: &[f32]) {
        let c = clamp_color(color);
        let lin = to_linear(c);
        let g = self.grid;
        for y in 0..g.h {
            let py = (y as f32 + 0.5) / g.sy + ((self.seed >> 8) & 255) as f32;
            let row = y * g.w;
            for x in 0..g.w {
                let idx = row + x;
                let f = self.field[idx];
                let cov = f[3];
                if cov <= 0.0 {
                    continue;
                }
                let px = (x as f32 + 0.5) / g.sx + (self.seed & 255) as f32;
                let h = f[0].clamp(0.0, 1.0);
                let depth = f[1].clamp(0.0, 1.0);
                let wet = f[2].clamp(0.0, 1.0);
                let rim_g = (depth * (2.0 - depth)).max(0.0001);
                let radius_norm = (h * h / rim_g).clamp(0.0, 1.0);
                let radius = (10.0 * radius_norm).clamp(0.30, 8.0);

                // Paper-fiber wicking along the contact line.
                let band = ((0.46 + 0.34 * wet)
                    * (0.70 + 0.60 * noise(px * 0.31 + 2.2, py * 0.31 + 6.8)))
                .min(radius * 0.58);
                let fa = noise(px * 0.90 + 2.7, py * 0.90 + 8.4);
                let fb = noise(px * 2.10 + 11.2, py * 2.10 + 1.9);
                let fg = noise(px * 1.07 + 31.1, py * 1.07 + 7.4);
                let ra = 1.0 - (2.0 * fa - 1.0).abs();
                let rb = 1.0 - (2.0 * fb - 1.0).abs();
                let mixed = ((0.72 * ra * ra + 0.28 * rb * rb) * (0.72 + 0.42 * fg) + 0.10 * fg)
                    .clamp(0.0, 1.0);
                let fiber = ramp(0.16, 0.86, mixed);
                let erosion = band * (1.0 - fiber);
                let aa = (g.aa * 0.75).max(0.08);
                let inside = (-sdf[idx]).max(0.0);
                let wick = ramp(erosion - aa, erosion + aa, inside);
                let alpha = cov * wick;
                if alpha <= 0.001 {
                    continue;
                }

                let thick = ramp(0.05, 0.42, radius_norm);
                let heart = ramp(0.06, 0.74, rim_g);
                let pool_noise = noise(px * 0.17 + 7.3, py * 0.17 + 2.1);
                let pool_fine = noise(px * 0.41 + 1.9, py * 0.41 + 13.7);
                let puddle = ramp(0.22, 0.80, pool_noise * 0.65 + pool_fine * 0.35);
                let pool = (thick * (0.50 + 0.50 * heart) * (0.62 + 0.38 * puddle)).clamp(0.0, 1.0);
                let ring = ramp(0.0, 0.12, depth) * (1.0 - ramp(0.16, 0.46, depth));
                let tooth = (noise(px * 1.90 + 5.5, py * 1.90 + 12.3) - 0.5) * 0.60
                    + (noise(px * 2.70 + 17.2, py * 2.70 + 3.8) - 0.5) * 0.30;
                let thin = ramp(0.25, 0.95, wick);
                let mut optical = 0.60 + (1.06 - 0.60) * ramp(0.03, 0.34, radius_norm);
                optical += 0.42 * pool + 0.18 * ring + 0.10 * (1.0 - wet) + 0.16 * tooth;
                optical *= 0.70 + 0.30 * thin;
                optical = optical.clamp(0.34, 2.02);
                let body = dye(lin, optical);

                let gh = self.grad(0, x, y);
                let glen = (gh[0] * gh[0] + gh[1] * gh[1]).sqrt();
                let facing = if glen > 0.00001 {
                    ((gh[0] * 0.582 + gh[1] * 0.813) / glen).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let meniscus = ramp(0.06, 0.26, depth) * (1.0 - ramp(0.55, 0.90, depth));
                let tight = facing.powf(9.0) * meniscus;
                let wide = facing.powf(2.5) * meniscus;
                let gloss_break = 0.72 + 0.28 * noise(px * 0.85 + 9.4, py * 0.85 + 4.6);
                let roundness = 0.55 + 0.45 * ramp(0.05, 0.40, radius_norm);
                let wet_gloss =
                    (0.75 * tight + 0.25 * wide) * gloss_break * roundness * (0.45 + 0.55 * wet);
                let bloom = noise(px * 0.74 + 21.3, py * 0.74 + 6.2);
                let film = thick * (0.35 + 0.65 * puddle) * (0.35 + 0.65 * ramp(0.30, 0.78, bloom));
                let dry_sheen = (film + 0.35 * wide * (0.35 + 0.65 * thick)) * (1.0 - 0.50 * wet);
                let sheen_tint = mix_color(
                    mix_color(body, [1.0, 1.0, 1.0], 0.55),
                    [0.88, 0.86, 0.82],
                    0.42,
                );
                let gloss = (wet_gloss * 0.30).clamp(0.0, 0.30);
                let metal = (dry_sheen * 0.22).clamp(0.0, 0.22);
                let col = mix_color(body, sheen_tint, gloss);
                let rgb = mix_color(
                    col,
                    [sheen_tint[0], sheen_tint[1] * 0.985, sheen_tint[2] * 0.96],
                    metal,
                );
                self.put(idx, rgb, alpha);
            }
        }
    }

    fn shade_ballpoint(&mut self, color: Rgb) {
        let c = clamp_color(color);
        let g = self.grid;
        for y in 0..g.h {
            let py = (y as f32 + 0.5) / g.sy + ((self.seed >> 8) & 255) as f32;
            let row = y * g.w;
            for x in 0..g.w {
                let idx = row + x;
                let f = self.field[idx];
                let cov = f[3];
                if cov <= 0.0 {
                    continue;
                }
                let t = f[1].clamp(0.0, 1.0);
                let fresh = f[2].clamp(0.0, 1.0);
                let px = (x as f32 + 0.5) / g.sx + (self.seed & 255) as f32;
                let tooth = noise(px * 1.55 + 7.0, py * 1.55 + 3.0);
                let fine = noise(px * 4.30 + 1.0, py * 4.30 + 9.0);
                let grain = 0.70 * tooth + 0.30 * fine;
                let pressure = ramp(0.0, 0.40, t);
                let alpha =
                    cov * (0.80 + 0.16 * pressure) * (0.88 + 0.12 * grain) * (1.0 + 0.03 * fresh);
                let shade = (0.78 + 0.14 * pressure + 0.05 * grain - 0.03 * fresh).clamp(0.0, 1.0);
                let rgb = [c[0] * shade, c[1] * shade, c[2] * shade];
                self.put(idx, rgb, alpha);
            }
        }
    }
}

fn quant(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn clamp_color(c: Rgb) -> Rgb {
    [
        c[0].clamp(0.0, 1.0),
        c[1].clamp(0.0, 1.0),
        c[2].clamp(0.0, 1.0),
    ]
}

fn mix_color(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn dark_ink(c: Rgb) -> Rgb {
    [
        c[0] * (0.46 + 0.34 * c[0]),
        c[1] * (0.46 + 0.34 * c[1]),
        c[2] * (0.46 + 0.34 * c[2]),
    ]
}

fn ramp(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn key_light() -> (Rgb, Rgb) {
    let l = [-0.42f32, -0.62, 0.66];
    let inv = 1.0 / (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
    let l = [l[0] * inv, l[1] * inv, l[2] * inv];
    let [hx, hy, hz] = [l[0], l[1], l[2] + 1.0];
    let hi = 1.0 / (hx * hx + hy * hy + hz * hz).sqrt();
    (l, [hx * hi, hy * hi, hz * hi])
}

fn to_linear(c: Rgb) -> Rgb {
    let f = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    [f(c[0]), f(c[1]), f(c[2])]
}

fn to_srgb(c: Rgb) -> Rgb {
    let f = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        }
    };
    [f(c[0]), f(c[1]), f(c[2])]
}

fn dye(lin: Rgb, depth: f32) -> Rgb {
    to_srgb([
        lin[0].max(0.0005).powf(depth),
        lin[1].max(0.0005).powf(depth),
        lin[2].max(0.0005).powf(depth),
    ])
}

fn fract(v: f32) -> f32 {
    v - v.floor()
}

/// Matches the shared shader hash so paper grain lines up with the GPU frame.
fn hash(x: f32, y: f32) -> f32 {
    let mut qx = fract(x * 0.1031);
    let mut qy = fract(y * 0.1030);
    let mut qz = fract(x * 0.0973);
    let d = qx * (qy + 33.33) + qy * (qz + 33.33) + qz * (qx + 33.33);
    qx += d;
    qy += d;
    qz += d;
    fract((qx + qy) * qz)
}

fn noise(x: f32, y: f32) -> f32 {
    let ix = x.floor();
    let iy = y.floor();
    let fx = x - ix;
    let fy = y - iy;
    let ux = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0);
    let uy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0);
    let a = hash(ix, iy);
    let b = hash(ix + 1.0, iy);
    let c = hash(ix, iy + 1.0);
    let d = hash(ix + 1.0, iy + 1.0);
    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    top + (bot - top) * uy
}
