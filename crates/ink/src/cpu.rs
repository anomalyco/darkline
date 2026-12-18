//! Software rasterizer for ink frames: the same capsule heightfield the GPU deposits,
//! shaded per material with straight sRGB RGBA output.

use crate::{Frame, Material};

const PAD_W: f32 = 448.0;
const PAD_H: f32 = 160.0;
/// Watercolor wash reaches this far past the contour, in logical points.
const WATER_BLEED: f32 = 1.5;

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
    let track_sdf = frame.material == Material::Watercolor;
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
            Material::Fountain => canvas.shade_fountain(frame.color),
            Material::Ballpoint => canvas.shade_ballpoint(frame.color),
        }
    }
    out
}

/// Deposits every capsule with per-channel max blending into the heightfield.
fn deposit(grid: &Grid, frame: &Frame, field: &mut [[f32; 4]], sdf: &mut [f32]) {
    let water = frame.material == Material::Watercolor;
    let track_sdf = water;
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
                let sq = ox * ox + oy * oy;
                if sq > (r + pad) * (r + pad) {
                    continue;
                }
                let dist = sq.sqrt();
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

    fn shade_blood(&mut self, color: Rgb) {
        let g = self.grid;
        let body = pigment(color, 0.80, 4.9);
        let red = ramp(0.2, 0.62, color[0] - color[1].max(color[2]));
        let w = g.w;
        for (i, &[h, depth, wet, coverage]) in self.field.iter().enumerate() {
            if coverage == 0. {
                if i >= w && self.field[i - w][0] > 0. {
                    self.put(i, [0.2, 0.036, 0.05], self.field[i - w][0] * 0.20);
                }
                continue;
            }
            let [gx, gy] = self.grad(0, i % w, i / w);
            let key = (gx * 0.63 + gy * 0.7766) / (gx * gx + gy * gy + 0.000001).sqrt();
            let side = ramp(-0.35, 0.85, key);
            let rim = 1. - ramp(0., 0.2, depth);
            let path = 0.09 + 0.62 * h + 0.13 * depth + 0.055 * key;
            let index = ((path * path + 0.36 * rim) * 127.).clamp(0., 127.) as usize;
            let mut rgb = body[index];
            let glow = (1. - side) * (1. - rim) * (1. - ramp(0.36, 0.86, depth));
            rgb[0] += 0.16 * red * glow;
            rgb[2] += 0.065 * red * (0.23 + glow);
            let width = 0.055 + 0.06 * g.aa;
            let band = 1. - ramp(0., width * 1.65, (depth - 0.18 - 0.065 * key).abs());
            let glint = 0.76 * band * side * (0.78 + 0.22 * wet);
            self.put(i, mix_color(rgb, [1., 0.97, 0.97], glint), coverage);
        }
    }

    fn shade_watercolor(&mut self, color: Rgb, sdf: &[f32]) {
        let g = self.grid;
        let c = clamp_color(color);
        for (i, (&f, &sd)) in self.field.iter().zip(sdf).enumerate() {
            if sd >= WATER_BLEED {
                continue;
            }
            let x = (i % g.w) as f32 / g.sx;
            let y = (i / g.w) as f32 / g.sy;
            let grain = tooth(x, y, self.seed);
            let cloud = noise(
                x * 0.125 + (self.seed & 255) as f32,
                y * 0.125 + ((self.seed >> 8) & 255) as f32,
            );
            let bloom = 1. - ramp(0., 0.1, (cloud - 0.44 - 0.13 * f[2]).abs());
            let reach = 0.32 + 0.6 * grain + 0.46 * cloud;
            let a = 1. - ramp(0., reach, sd);
            let rim = 1. - ramp(0., 1.18, (sd + 0.3).abs());
            let density = 0.43 + 0.32 * cloud + 0.18 * grain + 0.15 * bloom + 0.14 * rim;
            let ink = c.map(|v| v * (1.1 - 0.29 * rim - 0.12 * bloom));
            self.put(i, ink, a * density);
        }
    }

    fn shade_fountain(&mut self, color: Rgb) {
        let table = pigment(color, 0.58, 1.66);
        let g = self.grid;
        for (i, &[h, depth, wet, cov]) in self.field.iter().enumerate() {
            if cov == 0. {
                continue;
            }
            let x = (i % g.w) as f32 / g.sx;
            let y = (i / g.w) as f32 / g.sy;
            let fibre = tooth(x, y, self.seed);
            let edge = 1. - ramp(0.02, 0.42, depth);
            let pool = ramp(0.22, 0.64, h);
            let dye = 0.12 + 0.45 * pool + 0.15 * edge + 0.15 * (1. - wet) + 0.12 * fibre;
            let gloss = wet * (1. - edge) * fibre * 0.18;
            let rgb = mix_color(table[(dye * 127.) as usize], [0.87, 0.85, 0.89], gloss);
            self.put(
                i,
                rgb,
                cov * (0.9 + 0.12 * pool + edge * (fibre - 0.5) * 0.32),
            );
        }
    }

    fn shade_ballpoint(&mut self, color: Rgb) {
        let g = self.grid;
        for (i, &[h, depth, wet, cov]) in self.field.iter().enumerate() {
            if cov == 0. {
                continue;
            }
            let x = (i % g.w) as f32 / g.sx;
            let y = (i / g.w) as f32 / g.sy;
            let grit = tooth(x, y, self.seed);
            let rail = 1. - ramp(0., 0.4, (depth - 0.39).abs());
            let pressure = ramp(0.16, 0.45, h);
            let ink = color.map(|v| v * (1.04 - 0.15 * rail - 0.18 * pressure) + 0.06 * wet * grit);
            self.put(
                i,
                ink,
                cov * (0.56 + 0.30 * grit + 0.12 * rail + 0.15 * pressure),
            );
        }
    }
}

// One optical-depth table per frame, not three transcendental operations
// per covered pixel. Index it with the integrated film thickness.
fn pigment(color: Rgb, lo: f32, hi: f32) -> [Rgb; 128] {
    std::array::from_fn(|i| {
        color.map(|c| c.clamp(0.002, 1.0).powf(lo + (hi - lo) * i as f32 / 127.))
    })
}

fn tooth(x: f32, y: f32, seed: u32) -> f32 {
    let mut bits = seed
        ^ ((x * 3.) as u32).wrapping_mul(0x9e3779b9)
        ^ ((y * 3.) as u32).wrapping_mul(0x85ebca6b);
    bits = (bits ^ (bits >> 16)).wrapping_mul(0x7feb352d);
    (bits >> 8) as f32 * (1. / 16777216.)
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

fn ramp(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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
