//! Pressure paths extracted from the medial axes of five OFL faces (licences
//! in faces/). The face data already contains pen lifts and local distance to
//! the outline: no text shaper, contour tracing or glyph raster at typing time.
use crate::{Drawing, Point, Stroke, Style};
use unicode_normalization::UnicodeNormalization;

mod autograph;

// Kaushan Script, Dancing Script, Architects Daughter, Caveat and Playball.
// These are renamed derivatives, not system fonts. Coordinates are in eighths
// of a design unit (100 units per cap), y down relative to the baseline.
const FACES: [&[u8]; 5] = [
    include_bytes!("../faces/rush.ink"),
    include_bytes!("../faces/loop.ink"),
    include_bytes!("../faces/draft.ink"),
    include_bytes!("../faces/note.ink"),
    include_bytes!("../faces/flourish.ink"),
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

fn lookup(style: Style, c: char) -> Option<(f32, &'static [u8])> {
    glyph(FACES[style as usize], c).or_else(|| glyph(FACES[Style::Cursive as usize], c))
}

pub fn supported(text: &str) -> bool {
    text.chars().take(65).count() <= 64 && text.nfc().all(|c| lookup(Style::Cursive, c).is_some())
}

pub fn write(text: &str, style: Style) -> Drawing {
    let text = text.trim();
    if text.is_empty() || !supported(text) {
        return Drawing::default();
    }
    if style == Style::Slash
        && let Some(mark) = autograph::prefix(text)
    {
        return mark;
    }
    let (shear, tracking, weight, rise) = match style {
        Style::Slash => (0.21, 1.2, 0.94, 0.040),
        Style::Cursive => (0.04, 0.0, 1.02, 0.013),
        Style::Print => (0., 3.0, 0.88, 0.0),
        Style::Loose => (0., 0.5, 0.94, 0.018),
        Style::Vintage => (0.02, 1.1, 0.92, 0.01),
    };
    let mut pen = 0.;
    let mut drawing = Drawing::default();
    let mut bounds = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    let mut clock = 0.;
    let mut last_cap = false;
    for (i, c) in text.nfc().enumerate() {
        let Some((advance, data)) = lookup(style, c) else {
            continue;
        };
        let cap = c.is_uppercase();
        if cap && last_cap {
            pen += if style == Style::Vintage { 23.0 } else { 8.0 };
        }
        last_cap = cap;
        let phase = i as f32 * 1.736;
        let drift = phase.sin() * if style == Style::Loose { 2.5 } else { 0.75 };
        let pace = (1.0 + 0.08 * phase.cos()) / 875.;
        let mut path = Stroke::new();
        for bytes in data.as_chunks::<4>().0 {
            let word = u32::from_le_bytes(*bytes);
            if word >> 31 != 0 && !path.is_empty() {
                drawing.strokes.push(std::mem::take(&mut path));
                clock += 0.012;
            }
            let v = ((word >> 12 & 4095) as f32 - 2048.) / 8.;
            let x = pen + ((word & 4095) as f32 - 1024.) / 8. - v * shear;
            let y = v + drift - pen * rise;
            let radius = (((word >> 24) & 127) as f32 * weight / 8.).max(0.64);
            bounds = [
                bounds[0].min(x - radius),
                bounds[1].min(y - radius),
                bounds[2].max(x + radius),
                bounds[3].max(y + radius),
            ];
            if let Some(q) = path.last() {
                clock += (x - q.x).hypot(y - q.y) * pace * (0.91 + 0.025 * radius);
            }
            path.push(Point {
                x,
                y,
                radius,
                time: clock,
            });
        }
        if !path.is_empty() {
            drawing.strokes.push(path);
        }
        drawing.duration = clock;
        clock += if c.is_whitespace() { 0.09 } else { 0.026 };
        pen += advance + tracking;
    }
    if drawing.strokes.is_empty() {
        return Drawing::default();
    }
    let [left, top, right, bottom] = bounds;
    // Preserve the origin of the existing prefix until the word would overflow.
    let scale = 0.92f32
        .min(406. / (right - left))
        .min(116. / (bottom - top));
    let baseline =
        (76. - 0.5 * (bottom + top) * scale).clamp(13. - top * scale, 142. - bottom * scale);
    let speed = (5.0 / drawing.duration.max(0.01)).min(1.);
    for p in drawing.strokes.iter_mut().flatten() {
        p.x = 21. + (p.x - left) * scale;
        p.y = baseline + p.y * scale;
        p.radius = (p.radius * scale).max(0.36);
        p.time *= speed;
    }
    drawing.duration *= speed;
    drawing
}
