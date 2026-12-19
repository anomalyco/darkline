//! Software rasterizer for ink frames: the same capsule heightfield the GPU deposits,
//! shaded per material with straight sRGB RGBA output.

use crate::{Frame, Material};

const PAD_W: f32 = 448.0;
const PAD_H: f32 = 160.0;
/// Watercolor wash reaches this far past the contour, in logical points.
const WATER_BLEED: f32 = 2.0;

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
        // Same tapered disc envelope as fs_deposit.
        let dr = br - ar;
        let contained = len2 <= dr * dr;
        let slope = dr / (len2 - dr * dr).max(1e-8).sqrt();
        let inv_aa = 1.0 / grid.aa;
        for py in y0..y1 {
            let ly = (py as f32 + 0.5) * inv_sy;
            let row = py * grid.w;
            for px in x0..x1 {
                let lx = (px as f32 + 0.5) * inv_sx;
                let cross = ((lx - ax) * dy - (ly - ay) * dx).abs();
                let t = if contained {
                    f32::from(dr > 0.)
                } else {
                    (((lx - ax) * dx + (ly - ay) * dy + slope * cross) * inv_len2).clamp(0., 1.)
                };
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

    fn sample(&self, i: usize, dx: f32, dy: f32, channel: usize) -> f32 {
        let g = self.grid;
        let x = ((i % g.w) as f32 + dx * g.sx).clamp(0., (g.w - 1) as f32);
        let y = ((i / g.w) as f32 + dy * g.sy).clamp(0., (g.h - 1) as f32);
        let (ix, iy) = (x as usize, y as usize);
        let row = |j: usize| {
            let a = self.field[j * g.w + ix][channel];
            let b = self.field[j * g.w + (ix + 1).min(g.w - 1)][channel];
            a + (b - a) * (x - ix as f32)
        };
        let top = row(iy);
        top + (row((iy + 1).min(g.h - 1)) - top) * (y - iy as f32)
    }

    // Keep the stencil in logical pad points at every export resolution.
    fn relief(&self, i: usize, d: f32, gain: f32) -> [f32; 3] {
        let h = |x, y| self.sample(i, x, y, 0);
        let (l, r, t, b) = (h(-d, 0.), h(d, 0.), h(0., -d), h(0., d));
        let (nw, ne, sw, se) = (h(-d, -d), h(d, -d), h(-d, d), h(d, d));
        [
            (0.5 * (l - r) + 0.25 * (nw + sw - ne - se)) * gain / d,
            (0.5 * (t - b) + 0.25 * (nw + ne - sw - se)) * gain / d,
            0.58 * self.field[i][0] + 0.105 * (l + r + t + b),
        ]
    }

    fn position(&self, i: usize) -> [f32; 2] {
        let g = self.grid;
        [
            ((i % g.w) as f32 + 0.5) / g.sx,
            ((i / g.w) as f32 + 0.5) / g.sy,
        ]
    }

    fn grain(&self, x: f32, y: f32) -> f32 {
        noise(
            x + (self.seed & 255) as f32,
            y + ((self.seed >> 8) & 255) as f32,
        )
    }

    fn cell(&self, x: f32, y: f32) -> f32 {
        hash(
            x + (self.seed & 255) as f32,
            y + ((self.seed >> 8) & 255) as f32,
        )
    }

    fn shade_blood(&mut self, color: Rgb) {
        let px = self.grid.aa;
        let dye = color.map(|v| v.clamp(0.002, 0.995));
        let body = pigment(dye, 0.87, 7.37);
        let red = ramp(0.25, 0.64, dye[0] - dye[1].max(dye[2]));
        let shadow_color = [0.20, 0.036, 0.05];
        for (i, &[h, edge, wet, cov]) in self.field.iter().enumerate() {
            let shadow =
                0.27 * self.sample(i, -0.38, -0.96, 0) + 0.17 * self.sample(i, -0.52, -1.84, 0);
            if cov == 0. {
                if shadow > 0. {
                    self.put(i, shadow_color, shadow);
                }
                continue;
            }
            let [x, y] = self.position(i);
            let [gx, gy, dome] = self.relief(i, px.max(0.52), 3.7);
            let radius = (10. * h * h / (edge * (2. - edge)).max(0.035)).clamp(0.55, 11.);
            let slope2 = gx * gx + gy * gy;
            let key = (-gx * 0.63 - gy * 0.7766) / slope2.sqrt().max(0.0001);
            let side = ramp(-0.3, 0.87, key);
            let ripple = self.grain(x * 0.22, y * 0.22) - 0.5;
            let rim = 1. - ramp(0.03, 0.55 + px * 0.55, edge * radius);
            let path =
                (0.09 + 0.62 * dome + 0.13 * edge + 0.055 * key + 0.14 * ripple).clamp(0., 1.);
            let index = ((5. * path * path + 1.5 * rim) * (127. / 6.5)).round() as usize;
            let bounce = (1. - side) * (1. - rim) * (1. - ramp(0.35, 0.86, edge));
            let mut rgb = [0, 1, 2].map(|k| {
                let scatter = [0.055, 0.002, 0.064][k] * red + 0.02 * dye[k];
                body[index][k] * (1. - 0.48 * rim)
                    + scatter * (0.28 + 1.50 * bounce + 0.28 * wet)
                    + red * [0.096, 0.006, 0.024][k] * bounce
            });
            let nz = 1. / (1. + slope2).sqrt();
            let spec = |a: f32, b: f32, c: f32| {
                let dot = 2. * nz * nz * (gx * a + gy * b + c) - c;
                (dot / (a * a + b * b + c * c).sqrt()).max(0.)
            };
            let spread = 0.052 + 0.49 * px / radius;
            let band = (edge - 0.18 - 0.065 * key - (0.10 + 0.09 * wet) * ripple) / spread;
            let breakup = 0.31
                + 0.88 * self.grain(x * 0.084, y * 0.084)
                + 0.09 * self.grain(x * 0.73, y * 0.73);
            let ribbon = (-band * band).exp() * side * breakup * 0.105 / spread;
            let grazing = (0.022 + 0.978 * (1. - nz).powi(5)) * side * 0.48;
            let mut light = (0.91 + 0.09 * wet)
                * (side * (1. - edge) * 0.13
                    + grazing
                    + 0.78 * ribbon
                    + 0.68 * spec(-0.62, -0.75, 0.24).powi(38)
                    + 0.31 * spec(0.80, 0.57, 0.16).powi(50));
            if dome > 0.58 && edge > 0.50 {
                let (cx, cy) = ((x / 5.2).floor(), (y / 5.2).floor());
                let cell = |d| self.cell(cx + d, cy + d);
                let dx = x - 5.2 * (cx + 0.30 + 0.40 * cell(7.));
                let dy = y - 5.2 * (cy + 0.30 + 0.40 * cell(-11.));
                let dist = (dx * dx + dy * dy).sqrt();
                let lip = 1.
                    - ramp(
                        0.04,
                        0.18 + 0.45 * px,
                        (dist - 0.25 - 0.48 * cell(12.)).abs(),
                    );
                let film = ramp(0.60, 0.74, dome) * ramp(0.82, 0.93, cell(0.)) * lip;
                rgb = rgb.map(|v| v * (1. - 0.44 * film));
                light += 0.62 * film * ((-0.6 * dx - 0.8 * dy) / dist.max(0.01)).max(0.);
            }
            let lit = mix_color(
                rgb,
                [1., 0.98, 0.98],
                (light * (1. - 0.4 * rim)).clamp(0., 0.98),
            );
            let alpha = cov + (1. - cov) * shadow;
            self.put(i, mix_color(shadow_color, lit, cov / alpha), alpha);
        }
    }

    fn shade_watercolor(&mut self, color: Rgb, sdf: &[f32]) {
        // Tabulate the same two-flux glaze as watercolor.wgsl, including
        // removal of the white paper before compositing onto a PDF page.
        let coat: [(Rgb, f32); 128] = std::array::from_fn(|i| {
            let thickness = 0.12 + 1.28 * i as f32 / 127.;
            let reflected = color.map(|v| {
                let a = 1. - 0.54 * v.clamp(0.015, 0.998).ln() / 0.055;
                let b = (a * a - 1.).max(0.00001).sqrt();
                let e = (-0.055 * thickness * b).exp();
                let den = a * (1. - e * e) + b * (1. + e * e);
                let refl = (1. - e * e) / den;
                let trans = 2. * b * e / den;
                refl + trans * trans / (1. - refl)
            });
            let white = reflected[0].min(reflected[1]).min(reflected[2]);
            (
                reflected.map(|v| (v - white) / (1. - white).max(0.001)),
                1. - white,
            )
        });
        for (i, (&f, &sd)) in self.field.iter().zip(sdf).enumerate() {
            if sd >= WATER_BLEED {
                continue;
            }
            let [x, y] = self.position(i);
            let contact = 0.25
                * (self.sample(i, -1.42, 0., 3)
                    + self.sample(i, 1.42, 0., 3)
                    + self.sample(i, 0., -1.42, 3)
                    + self.sample(i, 0., 1.42, 3));
            if f[3] + contact == 0. {
                continue;
            }
            let wx = self.grain(x * 0.38, y * 0.38) - 0.5;
            let wy = self.grain(x * 0.36 + 8., y * 0.36 + 8.) - 0.5;
            let wet = f[2].max(self.sample(i, wx, wy, 2));
            let dry = 1. - wet;
            let reach = 0.46 + 0.92 * dry;
            let stain = self.sample(i, wx * reach, wy * reach, 3);
            let paper = 0.66 * stain + 0.23 * f[3] + 0.11 * contact;
            let grain = 0.46 * self.grain(x * 1.73, y * 2.36)
                + 0.34 * self.grain(x * 0.85, y * 0.39)
                + 0.20 * self.cell((x * 3.).floor(), (y * 3.).floor());
            let cloud = self.grain(x * 0.11 + wx * 0.38, y * 0.11 + wy * 0.38);
            let rim = (1. - ramp(0., 0.30, (contact - 0.47).abs())) * (0.35 + 0.65 * dry);
            let front = self.grain(
                x * 0.147 + wx * 0.43 + cloud * 0.31,
                y * 0.147 + wy * 0.43 + cloud * 0.31,
            ) - 0.37
                - 0.26 * wet;
            let ring = (-front * front * 310.).exp() - 0.37 * ramp(0., 0.15, front);
            let depth = 0.31 + 0.53 * cloud + 0.33 * (grain - 0.5) + 0.36 * rim + 0.24 * ring * dry;
            let (ink, alpha) =
                coat[((depth - 0.12) * (127. / 1.28)).round().clamp(0., 127.) as usize];
            self.put(i, ink, alpha * paper);
        }
    }

    fn shade_fountain(&mut self, color: Rgb) {
        let table = pigment(color.map(|v| v.max(0.004)), 0.52, 1.70);
        for (i, &[h, depth, wet, cov]) in self.field.iter().enumerate() {
            if cov == 0. {
                continue;
            }
            let [x, y] = self.position(i);
            let pull = self.grain(x * 0.95 + 3., y * 3. + 11.);
            let fibre = 0.7 * pull + 0.3 * self.grain(x * 3.5, y * 1.1);
            let blot = self.grain(x * 0.165 + fibre * 0.18, y * 0.165 + fibre * 0.18);
            let edge = 1. - ramp(0.02, 0.42, depth);
            let pool = ramp(0.22, 0.64, h) * (0.68 + 0.32 * blot);
            let dry = 1. - wet;
            let thickness = 0.64 + 0.55 * pool + 0.18 * edge + 0.20 * dry + 0.21 * (fibre - 0.5);
            let dye = table[((thickness - 0.52) * (127. / 1.18)).round().clamp(0., 127.) as usize];
            let [gx, gy, _] = self.relief(i, self.grid.aa.max(0.36), 2.8);
            let dot = (-0.43 * gx - 0.34 * gy + 0.85) / ((1. + gx * gx + gy * gy) * 1.023).sqrt();
            let gloss = (0.07 + 0.24 * wet) * dot.max(0.).powi(21) * (0.36 + 0.64 * blot);
            let ink =
                [0, 1, 2].map(|j| dye[j] + [0.085, 0.042, 0.029][j] * dry * pool * pool * pull);
            self.put(
                i,
                mix_color(ink, [0.92, 0.94, 1.], gloss),
                cov * (0.9 + 0.12 * pool + edge * (fibre - 0.5) * 0.32).clamp(0., 1.),
            );
        }
    }

    fn shade_ballpoint(&mut self, color: Rgb) {
        for (i, &[h, depth, wet, cov]) in self.field.iter().enumerate() {
            if cov == 0. {
                continue;
            }
            let [x, y] = self.position(i);
            let pressure = ramp(0.17, 0.45, h);
            let rail = 1. - ramp(0.02, 0.38, (depth - 0.39).abs());
            let fibre = 0.5 * (self.grain(x * 1.24, y * 3.7) + self.grain(x * 2.8, y * 0.96));
            let grit = 0.5
                + (self.cell((x * 3.8).floor(), (y * 3.8).floor()) - 0.5)
                    * (1. - 0.52 * ramp(0.23, 0.7, self.grid.aa));
            let tooth = 0.6 * fibre + 0.4 * grit;
            let bite = ramp(0.05, 0.52, tooth + 0.19 * pressure);
            let track = self.grain(x * 0.61 + 3., y * 0.61 + 8.);
            let goop = pressure * pressure * ramp(0.37, 0.73, track);
            let skip = ramp(0.69, 0.85, track) * (1. - pressure) * (1. - bite);
            let oil = 0.76 + 0.19 * rail + 0.30 * goop + 0.08 * pressure;
            let paste = color.map(|v| v * (1.64 - 0.77 * oil).clamp(0.56, 1.07));
            let wax = (0.025 + 0.14 * wet) * tooth * ramp(0.44, 0.86, depth) * (0.6 + goop);
            let opacity = (0.52 + 0.29 * bite + 0.13 * rail + 0.26 * goop + 0.08 * pressure
                - 0.43 * skip)
                .clamp(0., 1.);
            self.put(i, mix_color(paste, [0.9, 0.91, 1.], wax), cov * opacity);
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

fn quant(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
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
