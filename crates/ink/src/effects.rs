//! Liquid bleed for the blood material: wet beads, capillary gravity drips
//! and spatter flung off fast strokes. Every shape is a deterministic
//! function of the fitted path and the contact clock, independent of frame rate.

use crate::{Drawing, Point, SETTLE, Segment};

const W: f32 = 448.0;
const H: f32 = 160.0;
const EDGE: f32 = 3.5;
const TAU: f32 = core::f32::consts::TAU;

const SALT_DRIP: u32 = 0x51ed_2701;
const SALT_DRIP_SHAPE: u32 = 0x1b87_3593;
const SALT_DRIP_PHASE: u32 = 0x2c1b_3c6d;
const SALT_DRIP_WAVE: u32 = 0x3d80_1f5a;
const SALT_BEAD: u32 = 0x2f1b_4c59;
const SALT_END: u32 = 0x6a09_e667;
const SALT_SPLAT: u32 = 0x7a11_0f57;
const SALT_SPLAT_BURST: u32 = 0x5be0_cd19;

#[derive(Clone, Copy)]
struct Node {
    x: f32,
    y: f32,
    r: f32,
}

/// Add the blood material's animated beads, gravity drips and spatter to
/// the frame's stroke segments.
pub fn liquid(drawing: &Drawing, seed: u32, time: f32, segments: &mut Vec<Segment>) {
    if !time.is_finite() {
        return;
    }
    let mut film = Film::default();
    for stroke in &drawing.strokes {
        if stroke.len() >= 2 {
            stroke_effects(seed, stroke, time, segments, &mut film);
        }
    }
    for outlet in film.outlets {
        let p = outlet.contact;
        drip(
            segments,
            &p,
            time,
            outlet.seed,
            fresh_at(p.time, time),
            outlet.excess,
        );
    }
}

fn stress(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

// Rebuild the small contact grid in pen order, so a pause, seek or skipped
// frame cannot alter which outlet released first. Integrate swept volume
// (cross-section × distance), not the number of samples or the frame rate.
#[derive(Default)]
struct Film {
    cells: Vec<f32>,
    lowest: f32,
    sprays: Vec<[f32; 2]>,
    outlets: Vec<Outlet>,
}

struct Outlet {
    contact: Point,
    seed: u32,
    excess: f32,
}

impl Film {
    fn feed(&mut self, p: &Point, prev: &Point, bottom: bool, seed: u32, time: f32) {
        const STRIDE: usize = 59;
        if self.cells.is_empty() {
            self.cells.resize(STRIDE * 23, 0.0);
        }
        let x = (p.x / 8.0) as usize + 1;
        let y = (p.y / 8.0) as usize + 1;
        let ds = (p.x - prev.x).hypot(p.y - prev.y);
        let r = (p.radius + prev.radius) * 0.5;
        self.cells[y * STRIDE + x] += r * r * ds;
        self.lowest = self.lowest.max(p.y);
        if !bottom || p.y < self.lowest - 36.0 || p.y > 147.0 || p.radius < 1.38 {
            return;
        }
        let catchment =
            || (y - 1..=y + 1).flat_map(|row| (x - 1..=x + 1).map(move |col| row * STRIDE + col));
        let volume: f32 = catchment().map(|i| self.cells[i]).sum();
        // Thick ink accelerates as the nib reverses, but a final lift
        // takes the excess with it. Grain perturbs the pinning threshold.
        let capacity = 232.0 + 466.0 * unit(stress(seed ^ SALT_DRIP));
        if volume <= capacity {
            return;
        }
        // Adjacent contact cells empty into the same pinned neck. Once
        // opened it cannot move sideways when the next pen pass arrives.
        for i in catchment() {
            self.cells[i] *= 0.18;
        }
        let excess = ((volume - capacity) / 400.0).min(1.6);
        if let Some(outlet) = self.outlets.iter_mut().find(|o| {
            ((o.contact.x - p.x) / 24.0).powi(2) + ((o.contact.y - p.y) / 25.0).powi(2) < 1.0
        }) {
            // A second pass feeds the hanging drop over the capillary travel
            // time; never snap its head to the new contact or reset its clock.
            let travel = ((time - p.time) / 0.48).clamp(0.0, 1.0);
            outlet.excess = (outlet.excess + excess * travel).min(2.4);
        } else {
            self.outlets.push(Outlet {
                contact: *p,
                seed,
                excess,
            });
        }
    }
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

fn cell_roll(take: u32, p: &Point, size: f32, salt: u32) -> u32 {
    let cx = (p.x / size).floor() as i32 as u32;
    let cy = (p.y / size).floor() as i32 as u32;
    let a = cx.wrapping_mul(0x9e37_79b9);
    let b = cy.wrapping_mul(0x85eb_ca6b);
    stress(a ^ b ^ take ^ salt)
}

fn fresh_at(birth: f32, time: f32) -> f32 {
    (1.0 - (time - birth) / SETTLE).clamp(0.0, 1.0)
}

fn valid(p: &Point) -> bool {
    p.x.is_finite() && p.y.is_finite() && p.radius.is_finite() && p.time.is_finite()
}

fn dir(dx: f32, dy: f32) -> (f32, f32) {
    let m = (dx * dx + dy * dy).sqrt();
    if m > 1e-4 {
        (dx / m, dy / m)
    } else {
        (1.0, 0.0)
    }
}

fn clear_of(last: Option<(f32, f32)>, x: f32, y: f32, gap: f32) -> bool {
    last.is_none_or(|(lx, ly)| {
        let dx = x - lx;
        let dy = y - ly;
        dx * dx + dy * dy > gap * gap
    })
}

fn speed_at(p: &Point, prev: Option<&Point>) -> f32 {
    let Some(q) = prev else {
        return 0.0;
    };
    let dt = (p.time - q.time).max(0.001);
    let dx = p.x - q.x;
    let dy = p.y - q.y;
    (dx * dx + dy * dy).sqrt() / dt
}

fn local_bottom(stroke: &[Point], pi: usize) -> bool {
    let p = &stroke[pi];
    let lo = pi.saturating_sub(4);
    let hi = (pi + 4).min(stroke.len() - 1);
    let mut lower = false;
    for (j, q) in stroke.iter().enumerate().take(hi + 1).skip(lo) {
        if j == pi || !q.y.is_finite() {
            continue;
        }
        if q.y > p.y + 0.2 {
            return false;
        }
        if q.y < p.y - 0.6 {
            lower = true;
        }
    }
    lower
}

fn emit(out: &mut Vec<Segment>, a: Node, b: Node, fresh: f32) {
    if !fresh.is_finite() {
        return;
    }
    let finite = a.x.is_finite()
        && a.y.is_finite()
        && a.r.is_finite()
        && b.x.is_finite()
        && b.y.is_finite()
        && b.r.is_finite();
    if !finite {
        return;
    }
    let ra = a.r.max(0.0);
    let rb = b.r.max(0.0);
    let max_r = ra.max(rb);
    if (ra <= 0.0 && rb <= 0.0) || max_r * 2.0 + EDGE * 2.0 > H {
        return;
    }
    let ax = a.x.clamp(EDGE + ra, W - EDGE - ra);
    let ay = a.y.clamp(EDGE + ra, H - EDGE - ra);
    let bx = b.x.clamp(EDGE + rb, W - EDGE - rb);
    let by = b.y.clamp(EDGE + rb, H - EDGE - rb);
    let f = fresh.clamp(0.0, 1.0);
    out.push(Segment {
        a: [ax, ay, ra, f],
        b: [bx, by, rb, f],
    });
}

fn stroke_effects(take: u32, stroke: &[Point], time: f32, out: &mut Vec<Segment>, film: &mut Film) {
    let mut last_bead: Option<(f32, f32)> = None;
    let mut splattered = false;

    for (pi, p) in stroke.iter().enumerate() {
        if !valid(p) || p.radius <= 0.0 {
            continue;
        }
        if !(0.0..=W).contains(&p.x) || !(0.0..=H).contains(&p.y) {
            continue;
        }
        let prev = pi
            .checked_sub(1)
            .and_then(|j| stroke.get(j))
            .filter(|q| valid(q));
        let started = p.time <= time;
        let fresh = fresh_at(p.time, time);
        let seed = cell_roll(take, p, 1.5, 0);
        let speed = speed_at(p, prev);
        let last = pi + 1 == stroke.len();

        // A bead where heavy ink pools in the middle of a stroke.
        if pi > 0
            && !last
            && p.radius >= 1.7
            && clear_of(last_bead, p.x, p.y, 15.0)
            && let Some(q) = prev
            && unit(cell_roll(take, p, 10.0, SALT_BEAD)) < 0.18
        {
            last_bead = Some((p.x, p.y));
            if started {
                let (tx, ty) = dir(p.x - q.x, p.y - q.y);
                let br = (p.radius * 1.03 + 0.08).min(p.radius + 1.0);
                let half = (p.radius * 0.55).clamp(0.8, 3.2);
                let a = Node {
                    x: p.x - tx * half,
                    y: p.y - ty * half,
                    r: br,
                };
                let b = Node {
                    x: p.x + tx * half,
                    y: p.y + ty * half,
                    r: br,
                };
                emit(out, a, b, fresh);
            }
        }

        // A rounded pool where the pen lifts.
        if started
            && last
            && p.radius >= 2.2
            && unit(stress(seed ^ SALT_END)) < 0.55
            && let Some(q) = prev
        {
            let (tx, ty) = dir(p.x - q.x, p.y - q.y);
            let br = (p.radius * 1.035 + 0.06).min(p.radius + 1.15);
            let half = br * 0.28;
            let a = Node {
                x: p.x - tx * half,
                y: p.y - ty * half,
                r: br,
            };
            let b = Node {
                x: p.x + tx * half,
                y: p.y + ty * half,
                r: br,
            };
            emit(out, a, b, fresh);
        }

        // Gravity pulls a Carreau-thinning thread down from pooled ink.
        let dwell = pi > 0 && speed < 16.0;
        let pooled = !last && ((pi > 0 && local_bottom(stroke, pi)) || (dwell && p.radius >= 1.5));
        if started && let Some(q) = prev {
            film.feed(p, q, pooled, seed, time);
        }

        // A sparse burst of droplets flung off a fast pass.
        if (!splattered || last && speed > 530.)
            && p.radius >= 1.65
            && speed >= 210.0
            && started
            && film.sprays.len() < 3
            && film
                .sprays
                .iter()
                .all(|[x, y]| (p.x - x).hypot(p.y - y) > 61.)
            && let Some(q) = prev
            && (last || unit(cell_roll(take, p, 14.0, SALT_SPLAT)) < 0.24)
            && splatter(out, p, q, time, seed, fresh)
        {
            film.sprays.push([p.x, p.y]);
            splattered = true;
        }
    }
}

fn drip(out: &mut Vec<Segment>, p: &Point, time: f32, seed: u32, fresh: f32, excess: f32) {
    let shape = unit(stress(seed ^ SALT_DRIP_SHAPE));
    let phase = unit(stress(seed ^ SALT_DRIP_PHASE));
    let wave = unit(stress(seed ^ SALT_DRIP_WAVE));

    let stem = (p.radius * 0.16 + 0.39).clamp(0.62, 1.32);
    let bulb = (p.radius * 0.37 + 1.2 + 0.65 * shape).clamp(1.75, 3.9);
    let sway = 0.5 + wave * 0.7;
    let floor = H - EDGE - bulb * 1.38 - 1.5;
    let room = floor - p.y;
    if room < 6.0 {
        return;
    }

    let delay = 0.10 + phase * 0.20;
    // Film speed scales as h² / viscosity. Use the Carreau–Yasuda (a=2)
    // approximation at the neck's shear rate; a thin pinned rivulet creeps,
    // a larger pool releases quickly. Units: seconds and Pa·s.
    let shear = 12.0 * stem * stem;
    let mu = 0.0035 + (0.056 - 0.0035) * (1.0 + (3.313 * shear).powi(2)).powf(-0.3216);
    let mobility = (stem * stem * 0.009 / mu).clamp(0.45, 2.6);
    let grow = ((0.95 + shape * 0.18) / mobility.sqrt()).min(SETTLE - 0.10 - delay);
    let u = ((time - p.time - delay) / grow).clamp(0.0, 1.0);
    let target = (9.0 + shape.powf(1.5) * 11.0 + p.radius * 1.15 + excess * 5.2)
        .min(room)
        .min(34.0);
    if u > 0.0 {
        let e = u * u * (3.0 - 2.0 * u);
        let length = target * e;
        let top_x = p.x.clamp(EDGE + 0.8, W - EDGE - 0.8);
        let start_y = p.y - 0.4;
        let tip_y = start_y + length;
        let before = (p.radius * 0.82).min(bulb);
        let bulb_now = before + (bulb - before) * e;
        let stem_end = stem * (1.0 - 0.22 * e);
        let start_r = stem * 1.12;
        let wiggle = phase * TAU;
        let n = 12;
        let x_at = |f: f32, rad: f32| {
            let s = sway * (f * 4.2 + wiggle).sin() * f * (1.0 - 0.35 * f);
            (top_x + s).clamp(EDGE + rad + 0.25, W - EDGE - rad - 0.25)
        };

        let mut a = Node {
            x: x_at(0.0, start_r),
            y: start_y,
            r: start_r,
        };
        for j in 1..=n {
            let f = j as f32 / n as f32;
            // The pinned shoulder pinches into a thread; the thread broadens
            // again where it feeds the suspended drop.
            let r = start_r
                + (stem_end - start_r) * f
                + 0.71 * p.radius * (1. - f).powi(7)
                + (bulb_now - stem_end) * f.powi(8);
            let b = Node {
                x: x_at(f, r),
                y: start_y + length * f,
                r,
            };
            emit(out, a, b, fresh);
            a = b;
        }

        let tip_sway = sway * (4.2 + wiggle).sin() * 0.65;
        let bx = (top_x + tip_sway).clamp(EDGE + bulb_now + 0.3, W - EDGE - bulb_now - 0.3);
        let half = bulb_now * 0.09;
        let cap = Node {
            x: bx,
            y: tip_y - half,
            r: bulb_now,
        };
        let hang = Node {
            x: bx,
            y: tip_y + half,
            r: bulb_now,
        };
        emit(out, cap, hang, fresh);
    }
}

fn splatter(
    out: &mut Vec<Segment>,
    p: &Point,
    prev: &Point,
    time: f32,
    seed: u32,
    fresh: f32,
) -> bool {
    let (tx, ty) = dir(p.x - prev.x, p.y - prev.y);
    let burst = stress(seed ^ SALT_SPLAT_BURST);
    let count = 9 + ((burst >> 8) % 6) as usize;

    for k in 0..count {
        let h = stress(burst ^ (k as u32 + 1).wrapping_mul(0x9e37_79b9));
        let a = unit(stress(h ^ 0x51ed_2701));
        let d = unit(stress(h ^ 0x2545_f491));
        let r = unit(stress(h ^ 0x6a09_e667));
        let s = unit(stress(h ^ 0xbb67_ae85));

        let ang = (a * 2.0 - 1.0) * 2.35;
        let (sin, cos) = ang.sin_cos();
        let (ux, uy) = (tx * cos - ty * sin, tx * sin + ty * cos);
        let dist = 6.0 + d.powf(1.35) * 27.0;
        // Keep satellites smaller than a full stop or a dot on an i.
        let rad = if k % 8 == 0 {
            0.55 + r * 0.62
        } else {
            0.24 + r * 0.42
        };
        let jitter_x = (s - 0.5) * 1.6;
        let sag = 1.0 + unit(stress(h ^ 0x3c6e_f372)) * 4.2;
        let rest_x = (p.x + ux * dist + jitter_x).clamp(EDGE + rad + 0.25, W - EDGE - rad - 0.25);
        let rest_y = (p.y + uy * dist + sag).clamp(EDGE + rad + 0.25, H - EDGE - rad - 0.25);
        if rest_y < 22. || rest_y < p.y - 11. {
            continue;
        }
        let ox = p.x.clamp(EDGE + rad, W - EDGE - rad);
        let oy = p.y.clamp(EDGE + rad, H - EDGE - rad);

        let start = p.time + 0.015 + r * 0.05 + k as f32 * 0.009;
        if time <= start {
            continue;
        }
        let u = ((time - start) / (0.11 + s * 0.11)).clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - u).powi(3);
        let lift = (0.6 + d * 1.8) * 4.0 * u * (1.0 - u);
        let node = Node {
            x: ox + (rest_x - ox) * e,
            y: oy + (rest_y - oy) * e - lift,
            r: rad,
        };
        emit(out, node, node, fresh);
    }
    true
}
