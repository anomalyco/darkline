//! Pressure paths extracted from the medial axes of five OFL faces (licences
//! in the package). The face data already contains pen lifts and local distance to
//! the outline: no text shaper, contour tracing or glyph raster at typing time.
use crate::{Drawing, Point, Stroke, Style};
use unicode_normalization::UnicodeNormalization;

// Mr Dafoe, Dancing Script, Alex Brush, Allura and Playball.
// These are renamed derivatives, not system fonts. Coordinates are in eighths
// of a design unit (100 units per cap), y down relative to the baseline.
const FACES: [&[u8]; 5] = [
    include_bytes!("../../plugins/examples/handwriting/rush.ink"),
    include_bytes!("../../plugins/examples/handwriting/loop.ink"),
    include_bytes!("../../plugins/examples/handwriting/draft.ink"),
    include_bytes!("../../plugins/examples/handwriting/note.ink"),
    include_bytes!("../../plugins/examples/handwriting/flourish.ink"),
];

fn glyph(face: &[u8], ch: char) -> Option<(f32, &[u8])> {
    let code = match ch {
        '’' | '‘' => '\'',
        '“' | '”' => '"',
        '–' | '—' => '-',
        c if c.is_whitespace() => ' ',
        c => c,
    } as usize;
    if !(32..384).contains(&code) {
        return None;
    }
    // Offset table in 32-bit words, including a sentinel after the final glyph.
    let (table, data) = face.split_at((384 - 32 + 1) * 2);
    let offset = |i| u16::from_le_bytes([table[i], table[i + 1]]) as usize * 4;
    let index = (code - 32) * 2;
    let record = data.get(offset(index)..offset(index + 2))?;
    let (width, path) = record.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*width) as f32 / 8., path))
}

fn lookup<'a>(faces: &[&'a [u8]; 5], style: Style, c: char) -> Option<(f32, &'a [u8])> {
    glyph(faces[style as usize], c).or_else(|| glyph(faces[Style::Cursive as usize], c))
}

pub fn supported(text: &str) -> bool {
    text.chars().take(65).count() <= 64
        && text
            .nfc()
            .all(|c| lookup(&FACES, Style::Cursive, c).is_some())
}

/// The slope of the stems is measured before adding the writing hand's slant.
/// Working in upright coordinates keeps a tall loop from pushing its neighbour away.
struct Hand {
    stem: f32,
    shear: f32,
    weight: f32,
    hair: f32,
    rise: f32,
    flick: f32,
}

impl Hand {
    fn new(style: Style) -> Self {
        let (stem, shear, weight, hair, rise, flick) = match style {
            Style::Slash => (0.85, -0.12, 0.93, 2.10, 0.045, 0.18),
            Style::Cursive => (0.30, 0.06, 1.02, 1.36, 0.014, 0.12),
            Style::Print => (0.75, 0.04, 1.05, 1.10, 0.024, 0.17),
            Style::Loose => (0.58, -0.20, 0.87, 1.05, 0.035, 0.14),
            Style::Vintage => (0.41, 0.01, 0.97, 1.68, 0.008, 0.10),
        };
        Self {
            stem,
            shear,
            weight,
            hair,
            rise,
            flick,
        }
    }
}

#[derive(Clone, Copy)]
struct Anchor {
    p: Point,
    tangent: [f32; 2],
}

impl Anchor {
    fn translated(mut self, x: f32) -> Self {
        self.p.x += x;
        self
    }

    // Retire the thin lead-in/out before splicing two glyphs. In a font with
    // built-in joins those tips already overlap, often at different heights.
    // Preserve the body and all internal junctions, including closed loops.
    fn trim(&mut self, paths: &mut [Stroke], exit: bool, hair: f32) {
        let limit = if exit { 34. } else { 14. };
        let direction = if exit { 1. } else { -1. };
        for path in paths {
            let at_tip = |p: &Point| p.x == self.p.x && p.y == self.p.y;
            if path.len() < 5 || !(at_tip(&path[0]) || at_tip(path.last().unwrap())) {
                continue;
            }
            if at_tip(&path[0]) {
                path.reverse();
            }
            let mut distance = 0.;
            while path.len() > 3 {
                let n = path.len();
                let tip = path[n - 1];
                let prev = path[n - 2];
                let dx = tip.x - prev.x;
                let dy = tip.y - prev.y;
                distance += dx.hypot(dy);
                if distance > limit
                    || (exit && (tip.y > -18. || prev.y > -9.))
                    || (!exit && tip.y < -30.)
                    || tip.radius > hair * 1.85
                    || dx * direction < 0.
                    || dy * direction > 0.
                {
                    break;
                }
                path.pop();
                self.p = prev;
                let q = path[n - 3];
                let vx = (prev.x - q.x) * direction;
                let vy = (prev.y - q.y) * direction;
                let len = vx.hypot(vy).max(0.01);
                self.tangent = [vx / len, vy / len];
            }
            break;
        }
    }
}

struct Letter {
    paths: Vec<Stroke>,
    advance: f32,
    // Facing edges of the ink, not of the type's advance box.
    rows: [[f32; 2]; 64],
    entry: Anchor,
    exit: Anchor,
}

impl Letter {
    fn read(data: &[u8], advance: f32, hand: &Hand, drift: f32, high: bool) -> Self {
        let mut paths = Vec::<Stroke>::new();
        for bytes in data.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*bytes);
            if word >> 31 != 0 || paths.is_empty() {
                paths.push(Vec::new());
            }
            let v = ((word >> 12 & 4095) as f32 - 2048.) / 8.;
            paths.last_mut().unwrap().push(Point {
                x: ((word & 4095) as f32 - 1024.) / 8. - v * hand.shear,
                y: v + drift,
                radius: ((word >> 24) & 127) as f32 * hand.weight / 8.,
                time: 0.,
            });
        }
        let mut rows = [[f32::INFINITY, f32::NEG_INFINITY]; 64];
        let mut anchors = [Anchor {
            p: paths[0][0],
            tangent: [1., 0.],
        }; 2];
        let mut best = [f32::NEG_INFINITY; 2];
        for path in &mut paths {
            // Keep the authored contrast. A broad nib sheds pressure along
            // the rising diagonal, independently of the skeleton's traversal.
            for i in 0..path.len() {
                let a = path[i.saturating_sub(1)];
                let b = path[(i + 1).min(path.len() - 1)];
                let dx = b.x - a.x;
                let dy = b.y - a.y;
                let length = (dx * dx + dy * dy).sqrt().max(0.01);
                let angle = (0.82 * dy - 0.57 * dx).abs() / length;
                let mut p = path[i];
                p.radius = (p.radius * (0.92 + 0.12 * angle)).max(hand.hair * 0.73);
                path[i] = p;
                let row = |y: f32| ((y * 0.25 + 40.) as usize).min(63);
                for span in &mut rows[row(p.y - p.radius)..=row(p.y + p.radius)] {
                    span[0] = span[0].min(p.x - p.radius);
                    span[1] = span[1].max(p.x + p.radius);
                }
                // Search the joining band, never an accent, bar or descender.
                // A real outgoing tip wins over the side of a nearby bowl.
                let upright = p.x + (hand.stem + hand.shear) * p.y;
                for side in 0..2 {
                    let target = if side == 0 {
                        -24.
                    } else if high {
                        -34.
                    } else {
                        -12.
                    };
                    let tip = i == 0 || i + 1 == path.len();
                    let outside = ((p.y + 18.).abs() - 29.).max(0.);
                    let outgoing = (i == 0 && dx < 0.) || (i + 1 == path.len() && dx > 0.);
                    let lead = tip && (side == 1) == outgoing && path.len() > 3;
                    // Keep a swash running below the next letter out of the join.
                    let swash =
                        (upright - advance * 0.84).max(0.) * (p.y + 14.).clamp(0., 14.) * 0.18;
                    let score = if side == 0 { -upright } else { upright - swash }
                        - 0.010 * (p.y - target).powi(2)
                        - 4. * outside
                        - 0.60 * (p.y - 0.5).max(0.).powi(2)
                        + if lead && p.radius < hand.hair * 2. {
                            10.
                        } else {
                            0.
                        };
                    if score > best[side] {
                        best[side] = score;
                        let sign = if dx < 0. { -1. } else { 1. };
                        anchors[side] = Anchor {
                            p,
                            tangent: [sign * dx / length, sign * dy / length],
                        };
                    }
                }
            }
        }
        let [entry, exit] = anchors;
        Self {
            paths,
            advance,
            rows,
            entry,
            exit,
        }
    }

    fn step(&self, next: &Self, cap: bool, join: bool) -> f32 {
        let contact = self
            .rows
            .iter()
            .zip(next.rows.iter())
            .map(|(a, b)| a[1] - b[0])
            .fold(f32::NEG_INFINITY, f32::max);
        if join {
            // Tuck capitals into the open band below their crossbars.
            let gap = if cap { 2.4 } else { -1.9 };
            (contact + gap).max(self.advance * if cap { 0.58 } else { 0.80 })
        } else {
            (contact + 6.).max(self.advance)
        }
    }
}

/// Hermite bridge, expressed as a cubic with the two measured tangents.
/// At a branch the thin ends sit inside the existing ink; max union must
/// not acquire the full radius of both stems along the intervening span.
fn bridge(a: Anchor, b: Anchor, hair: f32, terminal: bool) -> Stroke {
    let dx = b.p.x - a.p.x;
    let dy = b.p.y - a.p.y;
    let len = dx.hypot(dy);
    let handle = (0.38 * len).min(30.).min(dx.max(1.) * 0.66);
    let n = (len * 0.46).ceil().clamp(4., 48.) as usize;
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1. - t;
            let curve = |p: f32, q: f32, k: usize| {
                p + (q - p) * t * t * (3. - 2. * t)
                    + 3. * u * t * handle * (u * a.tangent[k] - t * b.tangent[k])
            };
            // Ease from the pressure at a trimmed tip, but stay inside
            // the footprint of either stem at a branch.
            let from = a.p.radius.min(hair * 1.48);
            let to = if terminal {
                hair * 0.26
            } else {
                b.p.radius.min(hair * 1.48)
            };
            let pressure =
                from * u * u + 2. * hair * u * t * if terminal { 1.1 } else { 0.61 } + to * t * t;
            Point {
                x: curve(a.p.x, b.p.x, 0),
                y: curve(a.p.y, b.p.y, 1),
                radius: pressure,
                time: 0.,
            }
        })
        .collect()
}

pub fn write(text: &str, style: Style) -> Drawing {
    write_registered(&FACES, text, style)
}

/// Bind only the five pressure tables whose metrics the fast shaper knows.
/// A package may rename its files, but a different byte stream cannot reuse
/// the trusted shaper's unchecked offset table.
pub fn registered(faces: &[&[u8]; 5]) -> bool {
    faces == &FACES
}

pub fn shape(faces: &[&[u8]; 5], text: &str, style: Style) -> Drawing {
    if !registered(faces) {
        return Drawing::default();
    }
    write_registered(faces, text, style)
}

fn write_registered(faces: &[&[u8]; 5], text: &str, style: Style) -> Drawing {
    let text = text.trim();
    if text.is_empty() || !supported(text) {
        return Drawing::default();
    }
    let hand = Hand::new(style);
    let mut pen = 0.;
    let mut strokes = Vec::new();
    let mut previous: Option<(char, Letter)> = None;
    let mut letters = text.nfc().enumerate().peekable();
    while let Some((i, c)) = letters.next() {
        let Some((advance, data)) = lookup(faces, style, c) else {
            continue;
        };
        if data.is_empty() {
            if let Some((_, last)) = previous.take() {
                pen += last.advance;
            }
            pen += advance.clamp(45., 60.);
            continue;
        }
        let drift = (i as f32 * 1.736).sin() * if style == Style::Loose { 2.5 } else { 0.85 };
        let high = matches!(
            std::iter::once(c).nfd().next(),
            Some('o' | 'v' | 'w' | 'b' | 'r')
        );
        let mut next = Letter::read(data, advance, &hand, drift, high);
        // Replace a lead-out only if a bridge or the final sweep takes
        // its place. Internal word ends retain their original pen lift.
        let outgoing = c.is_lowercase() && letters.peek().is_none_or(|(_, c)| c.is_lowercase());
        if outgoing {
            next.exit.trim(&mut next.paths, true, hand.hair);
        }
        let join = c.is_lowercase() && previous.as_ref().is_some_and(|(ch, _)| ch.is_alphabetic());
        let at = |p: &Point, a: Anchor| p.x == a.p.x && p.y == a.p.y;
        if let Some((ch, last)) = previous {
            let exit = last.exit.translated(pen);
            pen += last.step(&next, ch.is_uppercase(), join);
            if join {
                next.entry.trim(&mut next.paths, false, hand.hair);
                strokes.push(bridge(exit, next.entry.translated(pen), hand.hair, false));
                if let Some(i) = next.paths.iter().position(|path| {
                    at(&path[0], next.entry) || at(path.last().unwrap(), next.entry)
                }) {
                    next.paths[..=i].rotate_right(1);
                }
            }
        }
        for mut line in std::mem::take(&mut next.paths) {
            let start = &line[0];
            let end = line.last().unwrap();
            // Follow the entry strand first. Otherwise orient a stem from
            // its head, even when the slant puts that head on the right.
            let reverse = if join && (at(start, next.entry) || at(end, next.entry)) {
                at(end, next.entry)
            } else if outgoing && (at(start, next.exit) || at(end, next.exit)) {
                at(start, next.exit)
            } else if (start.y - end.y).abs() > 32. {
                start.y > end.y
            } else {
                start.x > end.x
            };
            if reverse {
                line.reverse();
            }
            for p in &mut line {
                p.x += pen;
            }
            strokes.push(line);
        }
        previous = Some((c, next));
    }
    let body = strokes.len();
    if let Some((ch, last)) = previous
        && ch.is_lowercase()
    {
        let start = last.exit.translated(pen);
        let length = ((pen + last.advance) * hand.flick).clamp(18., 74.);
        let mut end = start;
        end.p.x += length;
        end.p.y -= length * 0.50;
        end.tangent = [0.98, -0.20];
        strokes.push(bridge(start, end, hand.hair * 1.15, true));
    }
    fit(strokes, hand.rise, body)
}

fn fit(mut strokes: Vec<Stroke>, rise: f32, body: usize) -> Drawing {
    if strokes.is_empty() {
        return Drawing::default();
    }
    let mut clock = 0.;
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for path in &mut strokes {
        let mut last: Option<Point> = None;
        for p in path {
            p.y -= p.x * rise;
            bounds[0] = bounds[0].min(p.x - p.radius);
            bounds[1] = bounds[1].min(p.y - p.radius);
            bounds[2] = bounds[2].max(p.x + p.radius);
            bounds[3] = bounds[3].max(p.y + p.radius);
            if let Some(q) = last {
                clock += (p.x - q.x).hypot(p.y - q.y) * (0.87 + 0.032 * p.radius) / 910.;
            }
            p.time = clock;
            last = Some(*p);
        }
        clock += 0.012;
    }
    let [left, top, right, bottom] = bounds;
    let scale = 1.45_f32
        .min(408. / (right - left))
        .min(119. / (bottom - top));
    let duration = strokes.last().unwrap().last().unwrap().time;
    let speed = (5. / duration).min(1.);
    for p in strokes.iter_mut().flatten() {
        p.x = (p.x - (left + right) * 0.5) * scale;
        p.y = (p.y - (top + bottom) * 0.5) * scale;
        p.radius = (p.radius * scale).max(0.36);
        p.time *= speed;
    }
    // Include the printable hairline floor in the final extent as well.
    let mut extent = [0_f32; 4];
    for p in strokes.iter().flatten() {
        extent[0] = extent[0].min(p.x - p.radius);
        extent[1] = extent[1].min(p.y - p.radius);
        extent[2] = extent[2].max(p.x + p.radius);
        extent[3] = extent[3].max(p.y + p.radius);
    }
    for p in strokes.iter_mut().flatten() {
        p.x += 224. - 0.5 * (extent[0] + extent[2]);
        p.y += 80. - 0.5 * (extent[1] + extent[3]);
    }
    Drawing {
        strokes,
        duration: duration * speed,
        body,
    }
}
