//! Handwritten centerline strokes: parsing glyphs, laying out a name and timing the pen.

use crate::{Drawing, Point, Stroke, Style};
use unicode_normalization::UnicodeNormalization;

mod cursive;
mod loose;
mod print;
mod slash;
mod vintage;

const TAU: f32 = std::f32::consts::TAU;
const WIDTH: f32 = 448.0;
const HEIGHT: f32 = 160.0;
const BASELINE: f32 = 112.0;
const LEFT: f32 = 26.0;
const RIGHT: f32 = 20.0;
const TOP: f32 = 16.0;
const BOTTOM: f32 = 14.0;
const BASE_SCALE: f32 = 0.86;

const REPLACEMENT: &str =
    "M 8 -82 L 48 -82 L 48 -6 L 8 -6 L 8 -82 M 34 -68 L 26 -38 M 26 -22 L 27 -22.6";

fn fallback_glyph(c: char) -> Option<(&'static str, f32)> {
    let g = match c {
        '0' => (
            "M 34 0 C 8 0 2 -34 8 -62 C 14 -92 42 -96 52 -72 C 60 -48 58 -12 34 0",
            60.0,
        ),
        '1' => ("M 14 -68 L 30 -88 L 30 0 M 12 0 L 48 0", 56.0),
        '2' => (
            "M 10 -70 C 14 -94 52 -96 54 -70 C 56 -48 28 -26 10 0 L 58 0",
            58.0,
        ),
        '3' => (
            "M 12 -78 C 24 -96 54 -94 54 -72 C 54 -54 36 -50 26 -50 C 46 -50 60 -36 56 -18 C 50 2 22 0 10 -14",
            58.0,
        ),
        '4' => ("M 42 0 L 42 -90 L 8 -28 L 60 -28", 62.0),
        '5' => (
            "M 52 -88 L 18 -88 L 14 -52 Q 34 -62 52 -46 C 62 -30 50 -4 28 -2 C 18 -2 8 -8 6 -16",
            58.0,
        ),
        '6' => (
            "M 46 -84 C 26 -96 8 -66 10 -36 C 12 -2 52 2 56 -26 C 58 -50 26 -58 10 -34",
            58.0,
        ),
        '7' => ("M 8 -88 L 56 -88 L 26 0", 56.0),
        '8' => (
            "M 32 -48 C 8 -48 8 -88 32 -90 C 56 -88 58 -52 32 -48 C 4 -42 2 2 32 0 C 62 2 60 -44 32 -48",
            58.0,
        ),
        '9' => (
            "M 52 -58 C 48 -86 14 -86 12 -58 C 10 -32 48 -34 52 -58 C 54 -28 46 2 20 0",
            58.0,
        ),
        '.' => ("M 10 -2 L 11.2 -2.8", 24.0),
        ',' => ("M 11 -2 C 12 4 9 9 4 12", 26.0),
        ';' => ("M 11 -2 C 12 4 9 9 4 12 M 11 -26 L 12 -26.6", 26.0),
        ':' => ("M 10 -2 L 11 -2.6 M 10 -28 L 11 -28.6", 24.0),
        '!' => ("M 12 -90 L 12 -24 M 12 -2 L 13 -2.6", 26.0),
        '?' => (
            "M 8 -72 C 10 -98 48 -98 48 -72 C 48 -52 28 -46 26 -24 M 26 -2 L 27 -2.6",
            56.0,
        ),
        '\'' => ("M 10 -92 L 8 -72", 22.0),
        '"' => ("M 10 -92 L 8 -72 M 22 -92 L 20 -72", 34.0),
        '\u{0060}' => ("M 8 -92 L 18 -78", 24.0),
        '-' => ("M 8 -36 L 38 -36", 48.0),
        '–' => ("M 6 -38 L 48 -38", 60.0),
        '—' => ("M 4 -38 L 68 -38", 78.0),
        '_' => ("M 0 6 L 54 6", 58.0),
        '(' => ("M 26 -92 C 4 -58 4 -12 26 18", 34.0),
        ')' => ("M 8 -92 C 30 -58 30 -12 8 18", 34.0),
        '[' => ("M 28 -92 L 10 -92 L 10 14 L 28 14", 34.0),
        ']' => ("M 8 -92 L 26 -92 L 26 14 L 8 14", 34.0),
        '/' => ("M 8 8 L 40 -94", 50.0),
        '\\' => ("M 8 -94 L 40 8", 50.0),
        '&' => (
            "M 54 -8 C 30 -26 8 -54 14 -76 C 18 -94 44 -92 42 -72 C 40 -54 8 -38 12 -16 C 16 2 42 2 56 -16",
            64.0,
        ),
        '@' => (
            "M 46 -42 C 38 -50 24 -44 24 -30 C 24 -16 42 -16 46 -30 M 46 -44 C 48 -32 44 -22 52 -22 C 68 -22 76 -60 58 -80 C 36 -102 6 -78 8 -48 C 10 -16 44 2 64 -12",
            74.0,
        ),
        '#' => (
            "M 18 -86 L 10 -8 M 42 -88 L 34 -8 M 4 -58 L 52 -58 M 2 -30 L 50 -30",
            60.0,
        ),
        '%' => (
            "M 46 -88 C 32 -92 28 -70 40 -68 C 52 -66 54 -86 46 -88 M 48 -82 L 10 -8 M 12 -12 C 4 -12 4 4 12 4 C 20 4 20 -12 12 -12",
            64.0,
        ),
        '$' => (
            "M 54 -78 C 44 -96 10 -94 12 -72 C 14 -50 54 -52 54 -28 C 54 -4 20 0 8 -16 M 32 -96 L 32 10",
            60.0,
        ),
        '€' => (
            "M 52 -78 C 42 -94 14 -92 10 -60 C 6 -24 28 0 52 -14 M 4 -54 L 44 -54 M 2 -34 L 40 -34",
            62.0,
        ),
        '£' => (
            "M 52 -82 C 42 -98 16 -92 16 -64 L 16 0 M 6 -36 L 44 -36 M 4 0 L 56 0",
            60.0,
        ),
        '¥' => (
            "M 10 -90 L 32 -48 L 54 -90 M 32 -48 L 32 0 M 10 -30 L 54 -30 M 10 -14 L 54 -14",
            62.0,
        ),
        '¢' => (
            "M 44 -58 C 34 -70 14 -64 12 -40 C 10 -16 26 -2 42 -10 M 28 -70 L 28 10",
            50.0,
        ),
        '+' => ("M 8 -40 L 48 -40 M 28 -76 L 28 -4", 56.0),
        '=' => ("M 8 -54 L 48 -54 M 8 -28 L 48 -28", 56.0),
        '<' => ("M 46 -76 L 10 -40 L 46 -4", 54.0),
        '>' => ("M 10 -76 L 46 -40 L 10 -4", 54.0),
        '*' => (
            "M 28 -76 L 28 -28 M 10 -64 L 46 -40 M 46 -64 L 10 -40",
            54.0,
        ),
        '~' => ("M 4 -40 Q 16 -58 28 -40 Q 40 -22 52 -40", 56.0),
        '^' => ("M 8 -72 L 26 -94 L 44 -72", 52.0),
        '|' => ("M 14 -96 L 14 12", 26.0),
        '·' => ("M 14 -44 L 15 -44.6", 30.0),
        '…' => ("M 8 -2 L 9 -2.6 M 26 -2 L 27 -2.6 M 44 -2 L 45 -2.6", 62.0),
        '‘' => ("M 12 -92 C 14 -82 12 -74 8 -68", 22.0),
        '’' => ("M 8 -68 C 14 -74 14 -84 10 -92", 22.0),
        '“' => (
            "M 12 -92 C 12 -82 10 -76 6 -70 M 28 -92 C 28 -82 26 -76 22 -70",
            38.0,
        ),
        '”' => (
            "M 8 -70 C 14 -76 14 -86 10 -92 M 24 -70 C 30 -76 30 -86 26 -92",
            38.0,
        ),
        '°' => ("M 14 -84 C 22 -84 22 -68 14 -68 C 6 -68 6 -84 14 -84", 34.0),
        '¡' => ("M 12 14 L 12 -50 M 12 -72 L 13 -72.6", 28.0),
        '¿' => (
            "M 24 -70 L 25 -70.6 M 8 -16 C 8 -40 28 -44 28 -66 C 28 -88 8 -94 2 -80",
            54.0,
        ),
        '×' => ("M 10 -68 L 44 -24 M 44 -68 L 10 -24", 54.0),
        '÷' => (
            "M 8 -46 L 46 -46 M 27 -76 L 28 -76.6 M 27 -16 L 28 -16.6",
            54.0,
        ),
        _ => return None,
    };
    Some(g)
}

fn glyph_data(style: Style, c: char) -> (&'static str, f32, bool) {
    let module = match style {
        Style::Slash => slash::glyph(c),
        Style::Cursive => cursive::glyph(c),
        Style::Print => print::glyph(c),
        Style::Loose => loose::glyph(c),
        Style::Vintage => vintage::glyph(c),
    };
    if let Some((path, advance)) = module {
        return (path, advance, false);
    }
    if let Some((path, advance)) = fallback_glyph(c) {
        return (path, advance, true);
    }
    (REPLACEMENT, 58.0, true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pressure {
    Slash,
    Cursive,
    Print,
    Loose,
    Vintage,
}

#[derive(Clone, Copy)]
struct Ink {
    pressure: Pressure,
    connected: bool,
    fallback_shear: f32,
    fallback_x: f32,
    slant: f32,
    scale_wobble: f32,
    tilt: f32,
    bounce: f32,
    tracking: f32,
    space: f32,
    lift: f32,
    space_pause: f32,
    punct_pause: f32,
    speed: f32,
    rhythm: f32,
    rmin: f32,
    rmax: f32,
    dot: f32,
    end_taper: f32,
}

fn ink(style: Style) -> Ink {
    match style {
        Style::Slash => Ink {
            pressure: Pressure::Slash,
            connected: true,
            fallback_shear: 0.34,
            fallback_x: 1.0,
            slant: 0.022,
            scale_wobble: 0.035,
            tilt: 0.0,
            bounce: 0.0,
            tracking: 0.0,
            space: 27.0,
            lift: 0.028,
            space_pause: 0.24,
            punct_pause: 0.10,
            speed: 820.0,
            rhythm: 0.22,
            rmin: 1.6,
            rmax: 6.65,
            dot: 4.25,
            end_taper: 0.68,
        },
        Style::Cursive => Ink {
            pressure: Pressure::Cursive,
            connected: true,
            fallback_shear: 0.10,
            fallback_x: 1.08,
            slant: 0.022,
            scale_wobble: 0.04,
            tilt: 0.0,
            bounce: 0.0,
            tracking: 0.0,
            space: 29.0,
            lift: 0.026,
            space_pause: 0.21,
            punct_pause: 0.09,
            speed: 760.0,
            rhythm: 0.18,
            rmin: 1.25,
            rmax: 4.8,
            dot: 3.35,
            end_taper: 0.46,
        },
        Style::Print => Ink {
            pressure: Pressure::Print,
            connected: false,
            fallback_shear: 0.035,
            fallback_x: 1.16,
            slant: 0.035,
            scale_wobble: 0.05,
            tilt: 0.018,
            bounce: 1.1,
            tracking: 3.2,
            space: 27.0,
            lift: 0.052,
            space_pause: 0.17,
            punct_pause: 0.08,
            speed: 900.0,
            rhythm: 0.11,
            rmin: 2.0,
            rmax: 3.8,
            dot: 2.3,
            end_taper: 0.62,
        },
        Style::Loose => Ink {
            pressure: Pressure::Loose,
            connected: false,
            fallback_shear: 0.09,
            fallback_x: 1.15,
            slant: 0.075,
            scale_wobble: 0.085,
            tilt: 0.045,
            bounce: 2.5,
            tracking: 1.6,
            space: 29.0,
            lift: 0.048,
            space_pause: 0.19,
            punct_pause: 0.09,
            speed: 860.0,
            rhythm: 0.20,
            rmin: 1.45,
            rmax: 6.1,
            dot: 4.3,
            end_taper: 0.46,
        },
        Style::Vintage => Ink {
            pressure: Pressure::Vintage,
            connected: true,
            fallback_shear: 0.32,
            fallback_x: 1.0,
            slant: 0.016,
            scale_wobble: 0.03,
            tilt: 0.0,
            bounce: 0.0,
            tracking: 0.0,
            space: 30.0,
            lift: 0.032,
            space_pause: 0.25,
            punct_pause: 0.10,
            speed: 680.0,
            rhythm: 0.17,
            rmin: 0.9,
            rmax: 5.6,
            dot: 3.0,
            end_taper: 0.68,
        },
    }
}

fn hash(seed: u32, n: u32) -> f32 {
    let mut x = seed ^ n.wrapping_mul(0x9e37_79b9);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2c1b_3c6d);
    x ^= x >> 12;
    x = x.wrapping_mul(0x297a_2d39);
    x ^= x >> 15;
    (x >> 8) as f32 * (1.0 / 16_777_216.0)
}

fn text_seed(text: &str, style: Style) -> u32 {
    let mut h = 0x811c_9dc5u32;
    // Appending a letter must not reseed the previous glyphs.
    for b in text.bytes().take(1) {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    h ^ (style as u32).wrapping_mul(0x9e37_79b1)
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn wave(u: f32, phase: f32) -> f32 {
    0.5 + 0.25 * (u * TAU * 1.7 + phase).sin() + 0.25 * (u * TAU * 3.1 + phase * 1.9).sin()
}

fn unit(dx: f32, dy: f32) -> (f32, f32) {
    let len = (dx * dx + dy * dy).sqrt();
    if len > 1e-5 {
        (dx / len, dy / len)
    } else {
        (1.0, 0.0)
    }
}

fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    (dx * dx + dy * dy).sqrt()
}

fn take_num(tokens: &mut std::str::SplitAsciiWhitespace<'_>) -> f32 {
    tokens
        .next()
        .and_then(|t| t.parse::<f32>().ok())
        .unwrap_or(0.0)
}

fn take_point(tokens: &mut std::str::SplitAsciiWhitespace<'_>) -> (f32, f32) {
    let x = take_num(tokens);
    let y = take_num(tokens);
    (x, y)
}

// Strict uppercase path grammar: M/L/Q/C only, whitespace between every token.
fn parse_path(src: &str) -> Vec<Vec<(f32, f32)>> {
    let mut tokens = src.split_ascii_whitespace();
    let mut subs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let mut last = (0.0f32, 0.0f32);
    while let Some(cmd) = tokens.next() {
        match cmd {
            "M" => {
                if !cur.is_empty() {
                    subs.push(std::mem::take(&mut cur));
                }
                let p = take_point(&mut tokens);
                cur.push(p);
                last = p;
            }
            "L" => {
                if cur.is_empty() {
                    continue;
                }
                let p = take_point(&mut tokens);
                let d = dist(last, p);
                let steps = ((d / 2.0).ceil() as usize).clamp(1, 16);
                for k in 1..=steps {
                    let t = k as f32 / steps as f32;
                    cur.push((last.0 + (p.0 - last.0) * t, last.1 + (p.1 - last.1) * t));
                }
                last = p;
            }
            "Q" => {
                if cur.is_empty() {
                    continue;
                }
                let c = take_point(&mut tokens);
                let p = take_point(&mut tokens);
                let d = dist(last, c) + dist(c, p);
                let steps = ((d / 2.2).ceil() as usize).clamp(3, 18);
                for k in 1..=steps {
                    let t = k as f32 / steps as f32;
                    let u = 1.0 - t;
                    cur.push((
                        u * u * last.0 + 2.0 * u * t * c.0 + t * t * p.0,
                        u * u * last.1 + 2.0 * u * t * c.1 + t * t * p.1,
                    ));
                }
                last = p;
            }
            "C" => {
                if cur.is_empty() {
                    continue;
                }
                let c1 = take_point(&mut tokens);
                let c2 = take_point(&mut tokens);
                let p = take_point(&mut tokens);
                let d = dist(last, c1) + dist(c1, c2) + dist(c2, p);
                let steps = ((d / 2.0).ceil() as usize).clamp(4, 26);
                for k in 1..=steps {
                    let t = k as f32 / steps as f32;
                    let u = 1.0 - t;
                    let a = u * u * u;
                    let b = 3.0 * u * u * t;
                    let c3 = 3.0 * u * t * t;
                    let d3 = t * t * t;
                    cur.push((
                        a * last.0 + b * c1.0 + c3 * c2.0 + d3 * p.0,
                        a * last.1 + b * c1.1 + c3 * c2.1 + d3 * p.1,
                    ));
                }
                last = p;
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        subs.push(cur);
    }
    subs
}

fn translit(c: char) -> Option<&'static str> {
    Some(match c {
        'ß' => "ss",
        'æ' => "ae",
        'Æ' => "AE",
        'œ' => "oe",
        'Œ' => "OE",
        'ø' => "o",
        'Ø' => "O",
        'ł' => "l",
        'Ł' => "L",
        'đ' | 'ð' => "d",
        'Đ' | 'Ð' => "D",
        'þ' => "th",
        'Þ' => "Th",
        'ı' => "i",
        'ħ' => "h",
        'Ħ' => "H",
        'ŋ' => "n",
        'Ŋ' => "N",
        'ŧ' => "t",
        'Ŧ' => "T",
        'ƒ' => "f",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬀ' => "ff",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        _ => return None,
    })
}

fn is_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff | 0x20d0..=0x20ff | 0xfe20..=0xfe2f
    )
}

fn mark_path(c: char) -> Option<(&'static str, bool)> {
    Some(match c {
        '\u{0300}' => ("M -7 -12 Q 0 -5 8 0", false),
        '\u{0301}' => ("M -8 0 Q -1 -5 7 -12", false),
        '\u{0302}' => ("M -9 0 Q -2 -4 0 -11 Q 2 -4 9 0", false),
        '\u{0303}' => ("M -10 0 C -7 -8 -3 -8 0 -4 C 3 0 7 0 10 -8", false),
        '\u{0304}' => ("M -8 -5 L 8 -5", false),
        '\u{0306}' => ("M -8 -8 Q 0 2 8 -8", false),
        '\u{0307}' => ("M 0 -4 L 0.8 -3.2", false),
        '\u{0308}' => ("M -7 -2 L -6.2 -2.8 M 7 -2 L 7.8 -2.8", false),
        '\u{030a}' => ("M 0 -2 C 5 -2 5 -12 0 -12 C -5 -12 -5 -2 0 -2", false),
        '\u{030b}' => ("M -7 -6 Q -4 -10 -2 -14 M 4 -6 Q 7 -10 9 -14", false),
        '\u{030c}' => ("M -9 -11 L 0 0 L 9 -11", false),
        '\u{031b}' => ("M 0 0 Q 6 -2 10 -8", false),
        '\u{0323}' => ("M 0 8 L 0.8 8.8", true),
        '\u{0326}' => ("M 2 4 C 3 8 1 11 -2 12", true),
        '\u{0327}' => ("M 3 0 C 4 6 2 10 -3 12 C -6 12 -6 8 -3 7", true),
        '\u{0328}' => ("M 3 0 C 5 6 2 10 -4 12", true),
        '\u{0331}' => ("M -8 6 L 8 6", true),
        _ => return None,
    })
}

fn base_supported(c: char) -> bool {
    c.is_ascii_alphabetic() || fallback_glyph(c).is_some()
}

enum Unit {
    Space,
    Glyph { ch: char, marks: Vec<char> },
}

fn push_base(units: &mut Vec<Unit>, ok: &mut bool, c: char) {
    if !base_supported(c) {
        *ok = false;
    }
    units.push(Unit::Glyph {
        ch: c,
        marks: Vec::new(),
    });
}

fn normalize_text(text: &str) -> (Vec<Unit>, bool) {
    let mut units: Vec<Unit> = Vec::new();
    let mut ok = true;
    for c in text.nfd() {
        if c.is_whitespace() {
            if !units.is_empty() && !matches!(units.last(), Some(Unit::Space)) {
                units.push(Unit::Space);
            }
        } else if is_mark(c) {
            if let Some(Unit::Glyph { marks, .. }) = units.last_mut() {
                if mark_path(c).is_some() {
                    marks.push(c);
                } else {
                    ok = false;
                }
            } else {
                ok = false;
            }
        } else if let Some(expanded) = translit(c) {
            for bc in expanded.chars() {
                push_base(&mut units, &mut ok, bc);
            }
        } else {
            push_base(&mut units, &mut ok, c);
        }
    }
    if matches!(units.last(), Some(Unit::Space)) {
        units.pop();
    }
    (units, ok)
}

/// Whether every character in text can be drawn without silently dropping anything.
pub fn supported(text: &str) -> bool {
    text.chars().count() <= 64 && normalize_text(text).1
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Main,
    Extra,
    Dot,
    Bar,
    Mark,
}

struct ShapeStroke {
    pts: Vec<(f32, f32)>,
    role: Role,
}

struct Shape {
    adv: f32,
    strokes: Vec<ShapeStroke>,
}

impl Shape {
    fn has_dot(&self) -> bool {
        self.strokes.iter().any(|s| s.role == Role::Dot)
    }

    fn bar_bounds(&self) -> Option<(f32, f32)> {
        let bar = self.strokes.iter().find(|s| s.role == Role::Bar)?;
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        for &(x, _) in &bar.pts {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
        }
        Some((min_x, max_x))
    }
}

fn classify_extra(pts: &[(f32, f32)], adv: f32) -> Role {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &(x, y) in pts {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let mut len = 0.0;
    for w in pts.windows(2) {
        len += dist(w[0], w[1]);
    }
    let w = max_x - min_x;
    let h = max_y - min_y;
    if len < 3.8 && w < 4.5 && h < 4.5 {
        Role::Dot
    } else if w > adv * 0.35 && h < 24.0 {
        Role::Bar
    } else {
        Role::Extra
    }
}

fn build_fallback_box(adv: f32) -> Shape {
    let mut subs = parse_path(REPLACEMENT).into_iter();
    let main = subs
        .next()
        .unwrap_or_else(|| vec![(8.0, -80.0), (48.0, -80.0)]);
    let mut strokes = vec![ShapeStroke {
        pts: main,
        role: Role::Main,
    }];
    if let Some(extra) = subs.next() {
        strokes.push(ShapeStroke {
            pts: extra,
            role: Role::Extra,
        });
    }
    Shape { adv, strokes }
}

fn build_shape(style: Style, ink: Ink, c: char, marks: &[char]) -> Shape {
    let (src, raw_adv, is_fallback) = glyph_data(style, c);
    let (fx, shear) = if is_fallback {
        (ink.fallback_x, ink.fallback_shear)
    } else {
        (1.0, 0.0)
    };
    let adv = raw_adv * fx;
    let map = |x: f32, y: f32| -> (f32, f32) {
        let x = x * fx;
        (x - shear * y, y)
    };
    let mut strokes: Vec<ShapeStroke> = Vec::new();
    for sub in parse_path(src) {
        if sub.is_empty() {
            continue;
        }
        let pts: Vec<(f32, f32)> = sub.into_iter().map(|(x, y)| map(x, y)).collect();
        let role = if strokes.is_empty() {
            Role::Main
        } else {
            classify_extra(&pts, adv)
        };
        strokes.push(ShapeStroke { pts, role });
    }
    if strokes.is_empty() {
        return build_fallback_box(adv);
    }
    let mut min_y = f32::INFINITY;
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for s in &strokes {
        for &(x, y) in &s.pts {
            min_y = min_y.min(y);
            min_x = min_x.min(x);
            max_x = max_x.max(x);
        }
    }
    let cx = ((min_x + max_x) * 0.5).clamp(adv * 0.28, adv * 0.72);
    let mut above = 0u32;
    let mut below = 0u32;
    for &mark in marks {
        let Some((msrc, is_below)) = mark_path(mark) else {
            continue;
        };
        let shift_y = if is_below {
            let y = 2.0 + below as f32 * 3.0;
            below += 1;
            y
        } else {
            let y = min_y - 4.0 - above as f32 * 13.0;
            above += 1;
            y
        };
        for sub in parse_path(msrc) {
            if sub.is_empty() {
                continue;
            }
            let pts = sub
                .into_iter()
                .map(|(x, y)| (x + cx, y + shift_y))
                .collect();
            strokes.push(ShapeStroke {
                pts,
                role: Role::Mark,
            });
        }
    }
    Shape { adv, strokes }
}

#[derive(Clone, Copy)]
struct Variant {
    shear: f32,
    yscale: f32,
    tilt: f32,
    dx: f32,
    dy: f32,
    speed: f32,
    phase: f32,
}

impl Variant {
    fn point(self, x0: f32, x: f32, y: f32) -> (f32, f32) {
        let xs = x - self.shear * y;
        let ys = y * self.yscale;
        let (sin, cos) = self.tilt.sin_cos();
        (
            x0 + self.dx + xs * cos - ys * sin,
            self.dy + xs * sin + ys * cos,
        )
    }
}

fn variant(ink: Ink, seed: u32, index: u32) -> Variant {
    let r = |k: u32| hash(seed, index.wrapping_mul(53).wrapping_add(k)) * 2.0 - 1.0;
    let tilt = if ink.connected { 0.0 } else { r(4) * ink.tilt };
    let dx = if ink.connected { 0.0 } else { r(5) * 0.9 };
    let dy = if ink.connected {
        0.0
    } else {
        r(6) * ink.bounce
    };
    Variant {
        shear: r(1) * ink.slant,
        yscale: 1.0 + r(2) * ink.scale_wobble,
        tilt,
        dx,
        dy,
        speed: 1.0 + r(3) * 0.13,
        phase: hash(seed, index.wrapping_mul(71) + 17) * TAU,
    }
}

struct Pending {
    ch: char,
    shape: Shape,
    variant: Variant,
    x: f32,
}

#[derive(Clone, Copy)]
enum Node {
    Space,
    Glyph(usize),
}

fn kerning(a: char, b: char) -> f32 {
    match (a, b) {
        ('A', 'V') => -7.0,
        ('A', 'W') => -6.0,
        ('A', 'Y') => -6.0,
        ('A', 'T') => -4.0,
        ('L', 'T' | 'V' | 'Y') => -4.0,
        ('L', 'W') => -3.0,
        ('T', 'o') => -5.0,
        ('T', 'a' | 'e') => -4.0,
        ('T', 'r') => -3.0,
        ('Y', 'o') => -5.0,
        ('Y', 'a' | 'e') => -4.0,
        ('V', 'a' | 'o' | 'e') => -3.0,
        ('W', 'a' | 'o') => -3.0,
        ('P', 'a' | 'o' | 'e') => -3.0,
        ('F', 'a') => -3.0,
        ('F', 'o') => -2.0,
        ('r' | 'y', '.' | ',') => -3.0,
        ('o', 'o') => -2.0,
        ('e', 'e') => -1.0,
        _ => 0.0,
    }
}

fn ligature_kern(a: char, b: char, connected: bool) -> f32 {
    if connected {
        return 0.0;
    }
    match (a, b) {
        ('f', 'i' | 'l') => -5.0,
        ('f', 'f') => -3.0,
        ('t', 't') => -2.0,
        _ => 0.0,
    }
}

fn raw_bar_max(g: &Pending) -> Option<f32> {
    let bar = g.shape.strokes.iter().find(|s| s.role == Role::Bar)?;
    let mut max_x = f32::NEG_INFINITY;
    for &(x, y) in &bar.pts {
        let p = g.variant.point(g.x, x, y);
        max_x = max_x.max(p.0);
    }
    Some(max_x)
}

struct RawStroke {
    pts: Vec<(f32, f32)>,
    role: Role,
}

fn main_ends(raw: &[RawStroke]) -> Option<((f32, f32), (f32, f32))> {
    let main = raw.iter().find(|s| s.role == Role::Main)?;
    Some((*main.pts.first()?, *main.pts.last()?))
}

#[derive(Clone, Copy)]
struct Canvas {
    ink: Ink,
    ox: f32,
    scale: f32,
    seed: u32,
}

struct StrokeInput<'a> {
    glyph: &'a Pending,
    raw: &'a RawStroke,
    start: f32,
    seam_start: bool,
    seam_end: bool,
    seed: u32,
}

fn role_speed(role: Role) -> f32 {
    match role {
        Role::Main => 1.0,
        Role::Extra => 1.05,
        Role::Bar => 18.0 / 16.0,
        Role::Mark => 0.9,
        Role::Dot => 1.0,
    }
}

fn role_scale(role: Role) -> f32 {
    match role {
        Role::Main => 1.0,
        Role::Extra => 0.86,
        Role::Bar => 0.92,
        Role::Mark => 0.88,
        Role::Dot => 1.0,
    }
}

fn build_stroke(canvas: Canvas, input: StrokeInput<'_>) -> Stroke {
    let pts: Vec<(f32, f32)> = input
        .raw
        .pts
        .iter()
        .map(|&(x, y)| {
            (
                canvas.ox + x * canvas.scale,
                BASELINE + y * canvas.scale
                    - if matches!(canvas.ink.pressure, Pressure::Slash) {
                        0.045 * (x * canvas.scale).clamp(0., 385.)
                    } else {
                        0.
                    },
            )
        })
        .collect();
    let mut cum = Vec::with_capacity(pts.len());
    cum.push(0.0f32);
    let mut total = 0.0f32;
    for w in pts.windows(2) {
        total += dist(w[0], w[1]);
        cum.push(total);
    }
    let total = total.max(1e-4);
    let is_dot = input.raw.role == Role::Dot || total < 3.1;
    let phase = input.glyph.variant.phase;
    if is_dot {
        let dur = 0.050 + 0.028 * hash(canvas.seed, input.seed);
        let r = (canvas.ink.dot
            * (canvas.scale / BASE_SCALE).min(1.0)
            * (0.88 + 0.24 * hash(canvas.seed, input.seed ^ 0x77)))
        .clamp(0.4, 4.9);
        return pts
            .iter()
            .enumerate()
            .map(|(i, &(x, y))| {
                let u = if pts.len() <= 1 {
                    0.0
                } else {
                    i as f32 / (pts.len() - 1) as f32
                };
                Point {
                    x,
                    y,
                    radius: r,
                    time: input.start + u * dur,
                }
            })
            .collect();
    }
    let base_speed = canvas.ink.speed * input.glyph.variant.speed * role_speed(input.raw.role);
    let speed_shape = 0.85 + 0.3 * phase.sin().abs();
    let mut ratios = Vec::with_capacity(pts.len());
    ratios.push(0.0f32);
    let mut eff = 0.0f32;
    for i in 0..pts.len() - 1 {
        let ds = cum[i + 1] - cum[i];
        let u = (cum[i] + cum[i + 1]) * 0.5 / total;
        let mod_v = 1.0
            + canvas.ink.rhythm
                * (0.55 * (TAU * speed_shape * u + phase).sin()
                    + 0.35 * (TAU * 2.1 * u + phase * 1.7).sin());
        let v = (base_speed * mod_v).max(base_speed * 0.45);
        eff += ds / v;
        ratios.push(eff);
    }
    let min_d = match input.raw.role {
        Role::Main => 0.075,
        Role::Bar => 0.060,
        Role::Mark => 0.052,
        Role::Extra | Role::Dot => 0.060,
    };
    let dur = eff.max(min_d);
    let scale_t = if eff > 1e-6 { dur / eff } else { 0.0 };
    let r_span = canvas.ink.rmax - canvas.ink.rmin;
    let start_len = (total * 0.20).min(6.5);
    let end_len = (total * 0.26).min(8.5);
    let mut stroke = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        let p = pts[i];
        let prev = pts[i.saturating_sub(1)];
        let next = pts[(i + 1).min(pts.len() - 1)];
        let (tx, ty) = unit(next.0 - prev.0, next.1 - prev.1);
        let down = (0.5 + 0.5 * ty).clamp(0.0, 1.0);
        let swell = if i > 0 && i + 1 < pts.len() {
            let (ax, ay) = unit(p.0 - prev.0, p.1 - prev.1);
            let (bx, by) = unit(next.0 - p.0, next.1 - p.1);
            (1.0 - (ax * bx + ay * by).clamp(-1.0, 1.0)) * 0.5
        } else {
            0.0
        };
        let u = cum[i] / total;
        let n = wave(u, phase);
        let pr = match canvas.ink.pressure {
            Pressure::Slash => {
                let theta = ty.atan2(tx);
                let nib = (theta + 0.8).sin().abs();
                0.06 + 0.76 * down.powf(1.15) + 0.12 * nib + 0.10 * swell + 0.06 * (n - 0.5)
            }
            Pressure::Cursive => 0.18 + 0.62 * down + 0.07 * swell + 0.06 * (n - 0.5),
            Pressure::Print => 0.30 + 0.36 * down + 0.22 * n + 0.08 * swell,
            Pressure::Loose => 0.18 + 0.60 * down + 0.12 * swell + 0.10 * (n - 0.5),
            Pressure::Vintage => 0.04 + 0.88 * down.powf(1.35) + 0.04 * swell + 0.04 * (n - 0.5),
        }
        .clamp(0.0, 1.0);
        let mut r = canvas.ink.rmin + r_span * pr;
        if input.raw.role != Role::Main {
            r *= role_scale(input.raw.role);
        }
        if !input.seam_start {
            let t = (cum[i] / start_len).clamp(0.0, 1.0);
            r *= 0.55 + 0.45 * smooth(t);
        }
        if !input.seam_end {
            let t = ((total - cum[i]) / end_len).clamp(0.0, 1.0);
            r *= canvas.ink.end_taper + (1.0 - canvas.ink.end_taper) * smooth(t);
        }
        let radius = (r * (canvas.scale / BASE_SCALE).min(1.0)).clamp(0.28, 6.6);
        stroke.push(Point {
            x: p.0,
            y: p.1,
            radius,
            time: input.start + ratios[i] * scale_t,
        });
    }
    stroke
}

fn is_pause_char(c: char) -> bool {
    matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '…')
}

/// Draw text in the chosen hand as timed pen strokes inside the 448 x 160 pad.
pub fn write(text: &str, style: Style) -> Drawing {
    if text.chars().count() > 64 {
        return Drawing::default();
    }
    let ink = ink(style);
    let (units, _) = normalize_text(text);
    if units.is_empty() {
        return Drawing::default();
    }
    let seed = text_seed(text, style);
    let mut glyphs: Vec<Pending> = Vec::new();
    let mut tokens: Vec<Node> = Vec::new();
    for unit in &units {
        match unit {
            Unit::Space => tokens.push(Node::Space),
            Unit::Glyph { ch, marks } => {
                let index = glyphs.len() as u32;
                let shape = build_shape(style, ink, *ch, marks);
                let v = variant(ink, seed, index);
                glyphs.push(Pending {
                    ch: *ch,
                    shape,
                    variant: v,
                    x: 0.0,
                });
                tokens.push(Node::Glyph(glyphs.len() - 1));
            }
        }
    }
    if glyphs.is_empty() {
        return Drawing::default();
    }

    let mut cursor_x = 0.0f32;
    let mut prev_ch: Option<char> = None;
    for node in &tokens {
        match *node {
            Node::Space => {
                cursor_x += ink.space;
                prev_ch = None;
            }
            Node::Glyph(i) => {
                let g = &mut glyphs[i];
                let gap = prev_ch.map_or(0.0, |p| {
                    ink.tracking + kerning(p, g.ch) + ligature_kern(p, g.ch, ink.connected)
                });
                let x = if ink.connected {
                    cursor_x
                } else {
                    cursor_x + gap + g.variant.dx
                };
                g.x = x;
                cursor_x = x + g.shape.adv;
                prev_ch = Some(g.ch);
            }
        }
    }

    let n = glyphs.len();
    let mut extend_to: Vec<Option<f32>> = vec![None; n];
    let mut skip_dot = vec![false; n];
    let mut skip_bar = vec![false; n];
    let mut pair_scale = vec![1.0f32; n];
    for pair in tokens.windows(2) {
        let (Node::Glyph(a), Node::Glyph(b)) = (&pair[0], &pair[1]) else {
            continue;
        };
        let (a, b) = (*a, *b);
        let ca = glyphs[a].ch;
        let cb = glyphs[b].ch;
        match (ca, cb) {
            ('t', 't') | ('f', 'f') => {
                if let Some(bmax) = raw_bar_max(&glyphs[b])
                    && glyphs[a].shape.bar_bounds().is_some()
                {
                    let target = bmax + 0.6;
                    extend_to[a] = Some(extend_to[a].map_or(target, |t| t.max(target)));
                    skip_bar[b] = true;
                }
            }
            ('t', 'h' | 'i') => {
                if glyphs[a].shape.bar_bounds().is_some() {
                    let target = glyphs[b].x + glyphs[b].variant.dx + 0.36 * glyphs[b].shape.adv;
                    extend_to[a] = Some(extend_to[a].map_or(target, |t| t.max(target)));
                }
            }
            ('f', 'i' | 'l') => {
                if glyphs[a].shape.bar_bounds().is_some() {
                    let target = glyphs[b].x + glyphs[b].variant.dx + 0.58 * glyphs[b].shape.adv;
                    extend_to[a] = Some(extend_to[a].map_or(target, |t| t.max(target)));
                }
                if ca == 'f' && cb == 'i' && !ink.connected && glyphs[b].shape.has_dot() {
                    skip_dot[b] = true;
                }
            }
            ('l', 'l') | ('e', 'e') | ('o', 'o') | ('s', 's') if ink.connected => {
                pair_scale[b] = 0.965;
            }
            _ => {}
        }
    }
    for (i, g) in glyphs.iter_mut().enumerate() {
        g.variant.yscale *= pair_scale[i];
    }

    let mut raw_glyphs: Vec<Vec<RawStroke>> = Vec::with_capacity(n);
    for (i, g) in glyphs.iter().enumerate() {
        let mut raw: Vec<RawStroke> = Vec::new();
        let mut extend = extend_to[i];
        for stroke in &g.shape.strokes {
            if skip_dot[i] && stroke.role == Role::Dot {
                continue;
            }
            if skip_bar[i] && stroke.role == Role::Bar {
                continue;
            }
            let mut pts: Vec<(f32, f32)> = stroke
                .pts
                .iter()
                .map(|&(x, y)| g.variant.point(g.x, x, y))
                .collect();
            if stroke.role == Role::Bar
                && let Some(target) = extend.take()
            {
                let mut min_x = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                for &(x, _) in &pts {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                }
                if target > max_x && max_x > min_x + 0.1 {
                    let f = (target - min_x) / (max_x - min_x);
                    for p in &mut pts {
                        p.0 = min_x + (p.0 - min_x) * f;
                    }
                }
            }
            if pts.len() == 1 {
                pts.push(pts[0]);
            }
            raw.push(RawStroke {
                pts,
                role: stroke.role,
            });
        }
        raw_glyphs.push(raw);
    }

    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for g in &raw_glyphs {
        for s in g {
            for &(x, y) in &s.pts {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if !min_x.is_finite() {
        return Drawing::default();
    }
    let avail_w = WIDTH - LEFT - RIGHT;
    let avail_top = BASELINE - TOP;
    let avail_bottom = HEIGHT - BOTTOM - BASELINE;
    let raw_w = (max_x - min_x).max(1.0);
    let mut scale = BASE_SCALE
        .min(avail_w / raw_w)
        .min(avail_top / (-min_y).max(1.0));
    if max_y > 0.0 {
        scale = scale.min(avail_bottom / max_y);
    }
    let scale = scale.max(0.001);
    // Keep existing strokes anchored when more characters arrive. Only a name
    // that would run off the pad changes the scale of the written prefix.
    let ox = LEFT - min_x * scale;
    let canvas = Canvas {
        ink,
        ox,
        scale,
        seed,
    };

    let mut out: Vec<Stroke> = Vec::new();
    let mut t = 0.0f32;
    let mut first = true;
    let mut pending_pause = 0.0f32;
    let mut seam_candidate: Option<(f32, f32)> = None;
    let mut prev_clean = false;
    for (ti, node) in tokens.iter().enumerate() {
        match *node {
            Node::Space => {
                pending_pause += ink.space_pause * (0.85 + 0.3 * hash(seed, 0x51 + ti as u32));
                seam_candidate = None;
                prev_clean = false;
            }
            Node::Glyph(gi) => {
                let g = &glyphs[gi];
                let raw = &raw_glyphs[gi];
                let ends = main_ends(raw);
                let clean = raw.len() == 1;
                let next_start = match tokens.get(ti + 1) {
                    Some(Node::Glyph(ni)) => main_ends(&raw_glyphs[*ni]).map(|(f, _)| f),
                    _ => None,
                };
                for (si, rs) in raw.iter().enumerate() {
                    let is_main = rs.role == Role::Main;
                    let first_pt = rs.pts[0];
                    let last_pt = *rs.pts.last().unwrap_or(&first_pt);
                    let seed_id = gi as u32 * 37 + si as u32 * 11 + 5;
                    let lift = ink.lift
                        * if rs.role == Role::Dot {
                            0.5
                        } else {
                            0.8 + 0.4 * hash(seed, seed_id)
                        };
                    let (gap, seam_start) = if first {
                        (0.0, false)
                    } else if is_main && si == 0 {
                        let joins = seam_candidate.is_some_and(|c| {
                            pending_pause < 1e-5
                                && (c.0 - first_pt.0).abs() < 0.7
                                && (c.1 - first_pt.1).abs() < 0.7
                        });
                        if joins {
                            (if prev_clean { 0.0 } else { lift }, true)
                        } else {
                            (pending_pause + lift, false)
                        }
                    } else {
                        (pending_pause + lift, false)
                    };
                    if is_main && si == 0 {
                        pending_pause = 0.0;
                    }
                    let start = if first { 0.0 } else { t + gap };
                    first = false;
                    let seam_end = is_main
                        && si == 0
                        && ink.connected
                        && next_start.is_some_and(|ns| {
                            (ns.0 - last_pt.0).abs() < 0.7 && (ns.1 - last_pt.1).abs() < 0.7
                        });
                    let stroke = build_stroke(
                        canvas,
                        StrokeInput {
                            glyph: g,
                            raw: rs,
                            start,
                            seam_start,
                            seam_end,
                            seed: seed_id,
                        },
                    );
                    if let Some(last) = stroke.last() {
                        t = last.time;
                    }
                    out.push(stroke);
                }
                seam_candidate = if ink.connected {
                    ends.map(|(_, last)| last)
                } else {
                    None
                };
                prev_clean = clean;
                if is_pause_char(g.ch) {
                    pending_pause += ink.punct_pause * (0.8 + 0.4 * hash(seed, 0x900 + gi as u32));
                }
            }
        }
    }
    Drawing {
        strokes: out,
        duration: t,
    }
}
