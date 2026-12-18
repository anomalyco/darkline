//! Liquid ink rasteriser and the CPU fallback for the fixed 896x320 shading kernel.
//!
//! Strokes arrive as normalised polylines. The renderer builds a signed-distance coverage field
//! and a raised height field in one pass over tapered capsules, adds deterministic drips and
//! speckles, then packs height, specular and diffuse into the 32-bit attributes shared with the
//! GPU kernel. The GPU and CPU paths therefore shade the same packed image.

use std::f32::consts::{SQRT_2, TAU};

use crate::{Canvas, Fault, Texture};

const WIDTH: usize = 896;
const HEIGHT: usize = 320;
const WF: f32 = WIDTH as f32;
const HF: f32 = HEIGHT as f32;
/// Logical drawing surface is 448x160; the texture is stored at 2x for crisp strokes.
const PIXEL_SCALE: f32 = 2.0;

// The protocol already caps input at these values; the renderer enforces the same caps so a
// direct caller cannot turn a single frame into unbounded work.
const MAX_STROKES: usize = 64;
const MAX_POINTS: usize = 1024;
const MAX_DRIPS: usize = 10;
const MAX_SPECKLES: usize = 64;
const MAX_SITES: usize = 2048;
/// Upper bound on pixel updates in the stroke rasteriser. Dense adversarial polylines are
/// thinned (endpoints kept) before rasterising, which keeps worst-case work bounded and fast.
const WORK_BUDGET: usize = 6_000_000;

// Light from the upper left, its half vector for the glossy highlight, and a weaker bounce
// half vector from the lower right for the liquid rim. All are unit length.
const LX: f32 = -0.2796;
const LY: f32 = -0.5192;
const LZ: f32 = 0.8088;
const HX: f32 = -0.1470;
const HY: f32 = -0.2729;
const HZ: f32 = 0.9507;
const H2X: f32 = 0.1552;
const H2Y: f32 = 0.2174;
const H2Z: f32 = 0.9638;

/// A tapered capsule: a segment from (x0,y0) to (x1,y1) whose radius runs linearly r0..r1.
/// A circle is the degenerate case with both endpoints equal.
#[derive(Clone, Copy)]
struct Prim {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r0: f32,
    r1: f32,
}

impl Prim {
    fn capsule(x0: f32, y0: f32, x1: f32, y1: f32, r0: f32, r1: f32) -> Self {
        Self { x0, y0, x1, y1, r0, r1 }
    }

    fn circle(x: f32, y: f32, r: f32) -> Self {
        Self {
            x0: x,
            y0: y,
            x1: x,
            y1: y,
            r0: r,
            r1: r,
        }
    }
}

#[derive(Clone, Copy)]
struct Sample {
    x: f32,
    y: f32,
    r: f32,
}

#[derive(Clone, Copy)]
struct Site {
    x: f32,
    y: f32,
    r: f32,
    weight: f32,
}

#[derive(Clone, Copy, Default)]
struct Field {
    /// Antialiased coverage in 0..=1.
    cov: f32,
    /// Height above the surface in pixels.
    height: f32,
}

#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
struct GpuState {
    wanted: bool,
    failed: bool,
    device: Option<crate::gpu::Gpu>,
}

pub struct Renderer {
    coeff: [f32; 4],
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    gpu: GpuState,
}

impl Renderer {
    /// Validate the shader now; initialise the GPU only when the first draw actually happens.
    pub fn new(source: &str, gpu: bool) -> Result<Self, Fault> {
        let coeff = crate::shader::validate(source)?;
        let _ = gpu;
        Ok(Self {
            coeff,
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            gpu: GpuState {
                wanted: gpu,
                failed: false,
                device: None,
            },
        })
    }

    pub fn render(&mut self, canvas: &Canvas, strokes: &[Vec<[f32; 2]>]) -> Result<Texture, Fault> {
        let radius = if canvas.radius.is_finite() {
            canvas.radius.clamp(1.0, 16.0)
        } else {
            7.0
        };
        let gloss = if canvas.gloss.is_finite() {
            canvas.gloss.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let drip = if canvas.drip.is_finite() {
            canvas.drip.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let color = canvas.color & 0x00FF_FFFF;
        let base_r = radius * PIXEL_SCALE;

        let samples = sanitize_strokes(strokes, base_r);
        let sites = collect_sites(&samples, base_r);
        let mut prims = build_prims(&samples);
        if estimate_cost(&prims) > WORK_BUDGET {
            let mut stride = 2usize;
            loop {
                let thinned = thin(&samples, stride);
                prims = build_prims(&thinned);
                if estimate_cost(&prims) <= WORK_BUDGET || stride >= MAX_POINTS {
                    break;
                }
                stride *= 2;
            }
        }
        if drip > 0.0 && !sites.is_empty() {
            let mut drip_rng = Rng::new(0x5EED_1A1A_C0FF_EE01);
            add_drips(&sites, drip, &mut drip_rng, &mut prims);
            let mut speck_rng = Rng::new(0x5EED_5BEC_C1E5_0002);
            add_speckles(&sites, drip, &mut speck_rng, &mut prims);
        }

        let mut field = vec![Field::default(); WIDTH * HEIGHT];
        for prim in &prims {
            splat(prim, &mut field);
        }
        smooth_heights(&mut field);
        let packed = pack_fields(&field, base_r);
        drop(field);

        let base = [
            ((color >> 16) & 0xFF) as f32 / 255.0,
            ((color >> 8) & 0xFF) as f32 / 255.0,
            (color & 0xFF) as f32 / 255.0,
        ];
        let color_gloss = [base[0], base[1], base[2], gloss];
        let coeff = self.coeff;
        let mut rgba = {
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            {
                self.gpu_shade(&packed, color_gloss)
                    .unwrap_or_else(|| shade_cpu(&packed, color_gloss, coeff))
            }
            #[cfg(not(all(feature = "gpu", not(target_arch = "wasm32"))))]
            {
                shade_cpu(&packed, color_gloss, coeff)
            }
        };
        // Transparent pixels carry no colour on either path, so a GPU rounding difference can
        // never leave stray RGB behind an alpha of zero.
        for px in rgba.as_chunks_mut::<4>().0 {
            if px[3] == 0 {
                px.fill(0);
            }
        }
        let png = encode_png_cropped(&rgba)?;
        Ok(Texture {
            width: WIDTH as u32,
            height: HEIGHT as u32,
            rgba,
            png,
        })
    }

    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    fn gpu_shade(&mut self, packed: &[u32], color_gloss: [f32; 4]) -> Option<Vec<u8>> {
        let coeff = self.coeff;
        let state = &mut self.gpu;
        if !state.wanted || state.failed {
            return None;
        }
        if state.device.is_none() {
            state.device = crate::gpu::Gpu::new();
            if state.device.is_none() {
                state.failed = true;
                return None;
            }
        }
        let result = state
            .device
            .as_mut()
            .and_then(|gpu| gpu.shade(packed, color_gloss, coeff));
        match result {
            Some(rgba) if rgba.len() == WIDTH * HEIGHT * 4 => Some(rgba),
            _ => {
                // A failed device stays failed; the CPU path covers every later frame.
                state.failed = true;
                state.device = None;
                None
            }
        }
    }
}

/// Sanitise, clamp and convert normalised points to canvas pixels, assigning each point a
/// speed-dependent radius (slow strokes pool wider, fast flicks thin out).
fn sanitize_strokes(strokes: &[Vec<[f32; 2]>], base_r: f32) -> Vec<Vec<Sample>> {
    let mut out = Vec::new();
    let mut seen = 0usize;
    'outer: for stroke in strokes.iter().take(MAX_STROKES) {
        let mut pts: Vec<[f32; 2]> = Vec::new();
        for point in stroke {
            if seen >= MAX_POINTS {
                break 'outer;
            }
            seen += 1;
            if !point[0].is_finite() || !point[1].is_finite() {
                continue;
            }
            let x = point[0].clamp(0.0, 1.0) * WF;
            let y = point[1].clamp(0.0, 1.0) * HF;
            if let Some(last) = pts.last()
                && (x - last[0]).abs() < 0.05
                && (y - last[1]).abs() < 0.05
            {
                continue;
            }
            pts.push([x, y]);
        }
        if pts.is_empty() {
            continue;
        }
        let n = pts.len();
        let mut samples = Vec::with_capacity(n);
        for i in 0..n {
            let speed = if n == 1 {
                0.0
            } else if i == 0 {
                normalized_distance(&pts[0], &pts[1])
            } else if i + 1 == n {
                normalized_distance(&pts[n - 2], &pts[n - 1])
            } else {
                0.5 * (normalized_distance(&pts[i - 1], &pts[i]) + normalized_distance(&pts[i], &pts[i + 1]))
            };
            let factor = if n == 1 {
                1.12
            } else {
                // 0.006..0.060 of the canvas per sample spans slow, pooling strokes to fast flicks.
                let t = ((speed - 0.006) / 0.054).clamp(0.0, 1.0);
                let smooth = t * t * (3.0 - 2.0 * t);
                1.36 - 0.72 * smooth
            };
            let r = (base_r * factor).max(0.75);
            samples.push(Sample {
                x: pts[i][0],
                y: pts[i][1],
                r,
            });
        }
        out.push(samples);
    }
    out
}

fn normalized_distance(a: &[f32; 2], b: &[f32; 2]) -> f32 {
    let dx = (b[0] - a[0]) / WF;
    let dy = (b[1] - a[1]) / HF;
    (dx * dx + dy * dy).sqrt()
}

fn build_prims(samples: &[Vec<Sample>]) -> Vec<Prim> {
    let mut prims = Vec::new();
    for stroke in samples {
        if stroke.len() == 1 {
            let s = stroke[0];
            prims.push(Prim::circle(s.x, s.y, s.r));
        } else {
            for pair in stroke.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                prims.push(Prim::capsule(a.x, a.y, b.x, b.y, a.r, b.r));
            }
        }
    }
    prims
}

fn collect_sites(samples: &[Vec<Sample>], base_r: f32) -> Vec<Site> {
    let mut sites = Vec::new();
    for stroke in samples {
        for p in stroke {
            push_site(&mut sites, base_r, p.x, p.y, p.r);
        }
        for pair in stroke.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 24.0 {
                let parts = ((len / 26.0).floor() as usize).min(8);
                for j in 1..=parts {
                    let t = j as f32 / (parts + 1) as f32;
                    if sites.len() >= MAX_SITES {
                        return sites;
                    }
                    push_site(&mut sites, base_r, a.x + dx * t, a.y + dy * t, a.r + (b.r - a.r) * t);
                }
            }
            if sites.len() >= MAX_SITES {
                return sites;
            }
        }
    }
    sites
}

fn push_site(sites: &mut Vec<Site>, base_r: f32, x: f32, y: f32, r: f32) {
    if sites.len() >= MAX_SITES {
        return;
    }
    let room = ((HF - y) / 72.0).clamp(0.0, 1.0);
    let width = ((r / base_r - 0.70) / 0.55).clamp(0.0, 1.0);
    let weight = (0.28 + 0.62 * (y / HF) + 0.32 * width) * (0.25 + 0.75 * room);
    if weight > 0.0 {
        sites.push(Site { x, y, r, weight });
    }
}

fn thin(samples: &[Vec<Sample>], stride: usize) -> Vec<Vec<Sample>> {
    let mut out = Vec::with_capacity(samples.len());
    for stroke in samples {
        if stroke.len() <= 2 {
            out.push(stroke.clone());
            continue;
        }
        let mut kept = Vec::with_capacity(stroke.len() / stride + 2);
        kept.push(stroke[0]);
        let mut i = stride;
        while i + 1 < stroke.len() {
            kept.push(stroke[i]);
            i += stride;
        }
        kept.push(stroke[stroke.len() - 1]);
        out.push(kept);
    }
    out
}

/// Conservative upper bound on the pixel visits `splat` will make for these primitives.
fn estimate_cost(prims: &[Prim]) -> usize {
    let mut total = 0usize;
    for p in prims {
        let dx = (p.x1 - p.x0).abs();
        let dy = (p.y1 - p.y0).abs();
        let rmax = p.r0.max(p.r1).max(0.5);
        let x_major = dx >= dy;
        let major = ((dx.max(dy) + 2.0 * rmax + 5.0).ceil() as usize).min(if x_major { WIDTH } else { HEIGHT });
        let per = ((2.0 * SQRT_2 * rmax + 5.0).ceil() as usize).min(if x_major { HEIGHT } else { WIDTH });
        total = total.saturating_add(major.saturating_mul(per));
    }
    total
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn unit(&mut self) -> f32 {
        ((self.next() >> 40) as f32) * (1.0 / 16_777_216.0)
    }
}

fn pick_site(sites: &[Site], rng: &mut Rng) -> Option<usize> {
    let total: f32 = sites.iter().map(|s| s.weight).sum();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let mut target = rng.unit() * total;
    for (i, site) in sites.iter().enumerate() {
        target -= site.weight;
        if target <= 0.0 {
            return Some(i);
        }
    }
    Some(sites.len() - 1)
}

fn add_drips(sites: &[Site], drip: f32, rng: &mut Rng, prims: &mut Vec<Prim>) {
    let wanted = ((drip * 12.0).round() as usize).clamp(1, MAX_DRIPS);
    let mut picked: Vec<Site> = Vec::with_capacity(wanted);
    for _ in 0..wanted {
        for _ in 0..32 {
            let Some(index) = pick_site(sites, rng) else { break };
            let site = sites[index];
            if site.y > HF - 8.0 {
                continue;
            }
            let radius = picked.iter().fold(0.0f32, |m, s| m.max(s.r)).max(site.r);
            let min_gap = radius * 1.9 + 8.0;
            if picked
                .iter()
                .any(|s| ((s.x - site.x).powi(2) + (s.y - site.y).powi(2)).sqrt() < min_gap)
            {
                continue;
            }
            picked.push(site);
            break;
        }
    }
    for site in picked {
        let r = site.r.max(0.8);
        let u_len = rng.unit();
        let len = r * (1.3 + 6.2 * drip * (0.35 + 0.65 * u_len));
        let neck = (r * (0.28 + 0.10 * rng.unit())).max(1.1);
        let bulb = (r * (0.68 + 0.26 * rng.unit())).max(2.4);
        let x = site.x.clamp(bulb + 1.5, WF - bulb - 1.5);
        let room = HF - 2.0 - bulb - site.y;
        if room < 4.0 {
            continue;
        }
        let len = len.min(room);
        let yb = (site.y + len - bulb).max(site.y + 0.25);
        let start_r = (r * 0.66).clamp(neck * 1.2, neck * 2.2);
        prims.push(Prim::capsule(x, site.y, x, yb, start_r, neck));
        prims.push(Prim::circle(x, yb, bulb));
    }
}

fn add_speckles(sites: &[Site], drip: f32, rng: &mut Rng, prims: &mut Vec<Prim>) {
    let wanted = ((drip * 64.0).round() as usize).clamp(1, MAX_SPECKLES);
    for i in 0..wanted {
        let Some(index) = pick_site(sites, rng) else { break };
        let site = sites[index];
        let angle = rng.unit() * TAU;
        let cluster = rng.unit();
        let mut dist = site.r * (1.02 + 0.24 * rng.unit()) + 1.2 + cluster * cluster * (7.0 + 22.0 * drip);
        if rng.unit() < 0.16 {
            dist += 10.0 + 18.0 * drip * rng.unit();
        }
        let u = rng.unit();
        let mut r = 0.65 + 3.4 * u * u * (0.55 + 0.45 * drip) + 2.2 * drip * u.powi(6);
        if i % 7 == 3 {
            // A few heavier satellite drops keep the splatter from reading as uniform dust.
            r = r.max(1.7 + 2.4 * drip * rng.unit());
        }
        let r = r.min(6.0);
        let mut d = dist;
        for _ in 0..4 {
            let x = site.x + angle.cos() * d;
            let y = site.y + angle.sin() * d;
            if x > 1.0 && x < WF - 1.0 && y > 1.0 && y < HF - 1.0 {
                prims.push(Prim::circle(x, y, r));
                break;
            }
            d *= 0.55;
        }
    }
}

fn splat(p: &Prim, field: &mut [Field]) {
    let dx = p.x1 - p.x0;
    let dy = p.y1 - p.y0;
    let len2 = dx * dx + dy * dy;
    let len = len2.sqrt();
    let rmax = p.r0.max(p.r1).max(0.25);
    if dx.abs() >= dy.abs() {
        let xmin = p.x0.min(p.x1);
        let xmax = p.x0.max(p.x1);
        let lo = (xmin - rmax - 1.0).floor().max(0.0);
        let hi = (xmax + rmax + 1.0).ceil().min((WIDTH - 1) as f32);
        if lo > hi {
            return;
        }
        let sec = if len > 1e-3 && dx.abs() > 1e-6 {
            (len / dx.abs()).min(SQRT_2 + 0.001)
        } else {
            1.0
        };
        for xi in lo as i32..=hi as i32 {
            let x = xi as f32 + 0.5;
            let (yc, half) = if len > 1e-3 && x >= xmin && x <= xmax {
                let t = ((x - p.x0) / dx).clamp(0.0, 1.0);
                (p.y0 + dy * t, rmax * sec + 1.0)
            } else {
                let use0 = len <= 1e-3 || (x - p.x0).abs() <= (x - p.x1).abs();
                let (ex, ey, er) = if use0 { (p.x0, p.y0, p.r0) } else { (p.x1, p.y1, p.r1) };
                let off = x - ex;
                if off.abs() > er + 1.0 {
                    continue;
                }
                (ey, (er * er - off * off).max(0.0).sqrt() + 1.0)
            };
            let ylo = (yc - half).floor().max(0.0);
            let yhi = (yc + half).ceil().min((HEIGHT - 1) as f32);
            if ylo > yhi {
                continue;
            }
            for yi in ylo as i32..=yhi as i32 {
                stamp(field, xi as usize, yi as usize, p, dx, dy, len2);
            }
        }
    } else {
        let ymin = p.y0.min(p.y1);
        let ymax = p.y0.max(p.y1);
        let lo = (ymin - rmax - 1.0).floor().max(0.0);
        let hi = (ymax + rmax + 1.0).ceil().min((HEIGHT - 1) as f32);
        if lo > hi {
            return;
        }
        let sec = (len / dy.abs()).min(SQRT_2 + 0.001);
        for yi in lo as i32..=hi as i32 {
            let y = yi as f32 + 0.5;
            let (xc, half) = if len > 1e-3 && y >= ymin && y <= ymax {
                let t = ((y - p.y0) / dy).clamp(0.0, 1.0);
                (p.x0 + dx * t, rmax * sec + 1.0)
            } else {
                let use0 = len <= 1e-3 || (y - p.y0).abs() <= (y - p.y1).abs();
                let (ex, ey, er) = if use0 { (p.x0, p.y0, p.r0) } else { (p.x1, p.y1, p.r1) };
                let off = y - ey;
                if off.abs() > er + 1.0 {
                    continue;
                }
                (ex, (er * er - off * off).max(0.0).sqrt() + 1.0)
            };
            let xlo = (xc - half).floor().max(0.0);
            let xhi = (xc + half).ceil().min((WIDTH - 1) as f32);
            if xlo > xhi {
                continue;
            }
            for xi in xlo as i32..=xhi as i32 {
                stamp(field, xi as usize, yi as usize, p, dx, dy, len2);
            }
        }
    }
}

#[inline(always)]
fn stamp(field: &mut [Field], xi: usize, yi: usize, p: &Prim, dx: f32, dy: f32, len2: f32) {
    let (x, y) = (xi as f32 + 0.5, yi as f32 + 0.5);
    let t = if len2 > 1e-12 {
        (((x - p.x0) * dx + (y - p.y0) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = p.x0 + dx * t;
    let cy = p.y0 + dy * t;
    let ddx = x - cx;
    let ddy = y - cy;
    let dist = (ddx * ddx + ddy * ddy).sqrt();
    let r = p.r0 + (p.r1 - p.r0) * t;
    let sdf = dist - r;
    if sdf >= 0.5 {
        return;
    }
    let f = &mut field[yi * WIDTH + xi];
    let cov = (0.5 - sdf).clamp(0.0, 1.0);
    if cov > f.cov {
        f.cov = cov;
    }
    if sdf < 0.0 {
        // Raised liquid dome: steep at the outline (dark rim) and broad across the crest.
        let depth = -sdf;
        let height = (depth * (2.0 * r - depth)).max(0.0).sqrt();
        if height > f.height {
            f.height = height;
        }
    }
}

fn smooth_heights(field: &mut [Field]) {
    let n = WIDTH * HEIGHT;
    let mut tmp = vec![0.0f32; n];
    for y in 0..HEIGHT {
        let row = y * WIDTH;
        for x in 0..WIDTH {
            let i = row + x;
            let l = if x > 0 { field[i - 1].height } else { 0.0 };
            let r = if x + 1 < WIDTH { field[i + 1].height } else { 0.0 };
            tmp[i] = 0.25 * l + 0.5 * field[i].height + 0.25 * r;
        }
    }
    for y in 0..HEIGHT {
        let row = y * WIDTH;
        for x in 0..WIDTH {
            let i = row + x;
            let u = if y > 0 { tmp[i - WIDTH] } else { 0.0 };
            let d = if y + 1 < HEIGHT { tmp[i + WIDTH] } else { 0.0 };
            field[i].height = 0.25 * u + 0.5 * tmp[i] + 0.25 * d;
        }
    }
}

fn pack_fields(field: &[Field], base_r: f32) -> Vec<u32> {
    let inv_base = 1.0 / base_r.max(0.25);
    let mut packed = vec![0u32; WIDTH * HEIGHT];
    for y in 0..HEIGHT {
        let row = y * WIDTH;
        for x in 0..WIDTH {
            let i = row + x;
            let f = &field[i];
            let cov = (f.cov.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            if cov == 0 {
                continue;
            }
            let l = if x > 0 { field[i - 1].height } else { 0.0 };
            let r = if x + 1 < WIDTH { field[i + 1].height } else { 0.0 };
            let u = if y > 0 { field[i - WIDTH].height } else { 0.0 };
            let d = if y + 1 < HEIGHT { field[i + WIDTH].height } else { 0.0 };
            let gx = (r - l) * 0.5;
            let gy = (d - u) * 0.5;
            let inv = 1.0 / (1.0 + gx * gx + gy * gy).sqrt();
            let nx = -gx * inv;
            let ny = -gy * inv;
            let nz = inv;

            let ndl = (nx * LX + ny * LY + nz * LZ).clamp(0.0, 1.0);
            let diffuse = (0.16 * ndl).clamp(0.0, 1.0);
            let nh = (nx * HX + ny * HY + nz * HZ).clamp(0.0, 1.0);
            let nh2 = (nx * H2X + ny * H2Y + nz * H2Z).clamp(0.0, 1.0);
            let specular = (0.86 * nh.powi(44) + 0.03 * nh.powi(8) + 0.08 * nh2.powi(36)).clamp(0.0, 1.0);

            let h = ((f.height * inv_base).clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
            let s = (specular * 255.0 + 0.5) as u32;
            let dq = (diffuse * 255.0 + 0.5) as u32;
            packed[i] = cov | (h << 8) | (s << 16) | (dq << 24);
        }
    }
    packed
}

/// CPU mirror of the fixed GPU kernel: decode the packed fields and apply the shader
/// coefficients. Quantised inputs make this bit-for-bit consistent with the packed image.
fn shade_cpu(packed: &[u32], color_gloss: [f32; 4], coeff: [f32; 4]) -> Vec<u8> {
    let base = [color_gloss[0], color_gloss[1], color_gloss[2]];
    let gloss = color_gloss[3];
    let mut out = vec![0u8; packed.len() * 4];
    for (i, &p) in packed.iter().enumerate() {
        let cov = (p & 0xFF) as u8;
        if cov == 0 {
            continue;
        }
        let h = ((p >> 8) & 0xFF) as f32 / 255.0;
        let s = ((p >> 16) & 0xFF) as f32 / 255.0;
        let d = ((p >> 24) & 0xFF) as f32 / 255.0;
        let brightness = coeff[0] + coeff[1] * h + coeff[2] * d + (s * gloss) * coeff[3];
        let lo = brightness.min(1.0);
        let hi = (brightness - 1.0).max(0.0);
        let rgb = i * 4;
        for c in 0..3 {
            let value = (base[c] * lo + hi).clamp(0.0, 1.0);
            // WGSL round() ties to even, same as round_ties_even, so CPU == GPU byte for byte.
            out[rgb + c] = (value * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
        }
        out[rgb + 3] = cov;
    }
    out
}

/// Encode the tight bounding box of non-transparent pixels plus a 4px transparent margin.
/// The full 896x320 rgba stays in Texture for the preview; the PNG is what other hosts embed.
fn encode_png_cropped(rgba: &[u8]) -> Result<Vec<u8>, Fault> {
    let mut min_x = WIDTH;
    let mut min_y = HEIGHT;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;
    for y in 0..HEIGHT {
        let row = y * WIDTH * 4;
        for x in 0..WIDTH {
            if rgba[row + x * 4 + 3] != 0 {
                found = true;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if !found {
        return Err(Fault::Protocol);
    }
    const PAD: usize = 4;
    let x0 = min_x.saturating_sub(PAD);
    let y0 = min_y.saturating_sub(PAD);
    let x1 = (max_x + PAD).min(WIDTH - 1);
    let y1 = (max_y + PAD).min(HEIGHT - 1);
    let cw = x1 - x0 + 1;
    let ch = y1 - y0 + 1;
    let mut cropped = Vec::with_capacity(cw * ch * 4);
    for y in y0..=y1 {
        let start = (y * WIDTH + x0) * 4;
        cropped.extend_from_slice(&rgba[start..start + cw * 4]);
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, cw as u32, ch as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fastest);
        let mut writer = encoder.write_header().map_err(|_| Fault::Unavailable)?;
        writer.write_image_data(&cropped).map_err(|_| Fault::Unavailable)?;
        writer.finish().map_err(|_| Fault::Unavailable)?;
    }
    Ok(out)
}
