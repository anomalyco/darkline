//! Markup annotations: highlight, underline and strike-through on text, notes, freehand ink,
//! rectangles and arrows. They're written as standard PDF annotations with an appearance stream,
//! so every reader draws them as they look here, and read back, changed and removed. Page space
//! throughout (points from the displayed page's top-left, y down), as everywhere in the editor.

use super::fonts::{FontSpec, StandardFont};
use super::scripts::Setter;
use super::{EditDoc, PageGeom, rect_of, rect_obj, real};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{decode_text, encode_text, invalid};
use kurbo::{Affine, Point};
use reader_core::Result;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Shape {
    /// Text marks: one page-space rectangle per line of marked text.
    Highlight(Vec<[f64; 4]>),
    Underline(Vec<[f64; 4]>),
    StrikeOut(Vec<[f64; 4]>),
    /// A note's icon, by its top-left corner (the note's text is the markup's `contents`).
    Note([f64; 2]),
    /// Freehand strokes.
    Ink(Vec<Vec<[f64; 2]>>),
    /// A rectangle's outline.
    Square([f64; 4]),
    /// An arrow from its tail to its head.
    Arrow([f64; 2], [f64; 2]),
    /// Freehand strokes with a pen's pressure: x, y and pressure 0..1 per point, the line's width
    /// there the markup's times it (a pencil's or stylus's). Written as ink, its pressures kept
    /// beside the standard `/InkList` so they read back.
    PressureInk(Vec<Vec<[f64; 3]>>),
    /// A text box: the markup's `contents` set in `rect`, wrapped at its width, `size` points
    /// high, in the markup's colour, with fallback faces for letters its font lacks.
    /// `align`: 0 left, 1 centre, 2 right (`/Q`); `border_color` and `fill_color` draw its frame
    /// and its background. `fit`: the text is set to fit `rect`, at `size` or as much smaller as
    /// its lines need to fit its width and height (`text_box_fit`).
    FreeText {
        rect: [f64; 4],
        size: f64,
        #[serde(default)]
        align: Option<u8>,
        #[serde(default)]
        border_color: Option<[f64; 3]>,
        #[serde(default)]
        fill_color: Option<[f64; 3]>,
        /// The font its text is set in; none is Helvetica.
        #[serde(default)]
        font: Option<FontSpec>,
        #[serde(default)]
        fit: bool,
    },
    /// A squiggly underline over each line of marked text.
    Squiggly(Vec<[f64; 4]>),
    /// An ellipse inscribed in the rectangle.
    Circle([f64; 4]),
    /// A line from `from` to `to`, with an ending at either end.
    Line { from: [f64; 2], to: [f64; 2], start_end: LineEnding, end_end: LineEnding },
    /// A closed polygon.
    Polygon(Vec<[f64; 2]>),
    /// An open polyline.
    PolyLine(Vec<[f64; 2]>),
    /// An insertion caret (`/Caret`), an inverted V at its rectangle's top.
    Caret([f64; 4]),
}

/// Points along the ellipse inscribed in `r`, for one turned: with 128 of them each side bows
/// 0.045 points from the curve on an ellipse 300 points across (r(1 − cos(π/128))), under a
/// fifth of a pixel at 400%.
fn ellipse_points(r: &[f64; 4]) -> Vec<[f64; 2]> {
    let (c, h) = ([(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0], [(r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0]);
    (0..128).map(|i| (i as f64 * std::f64::consts::TAU / 128.0).sin_cos()).map(|(sn, cs)| [c[0] + h[0] * cs, c[1] + h[1] * sn]).collect()
}

/// What a line's end draws (`/LE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineEnding {
    #[default]
    None,
    OpenArrow,
    ClosedArrow,
    Square,
    Circle,
    Diamond,
    Butt,
    Slash,
}

impl LineEnding {
    /// One of the names the PDF spec gives, or `none`.
    pub fn parse(s: &str) -> Option<LineEnding> {
        Some(match s.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
            "none" => LineEnding::None,
            "openarrow" => LineEnding::OpenArrow,
            "closedarrow" | "arrow" => LineEnding::ClosedArrow,
            "square" => LineEnding::Square,
            "circle" => LineEnding::Circle,
            "diamond" => LineEnding::Diamond,
            "butt" => LineEnding::Butt,
            "slash" => LineEnding::Slash,
            _ => return None,
        })
    }

    fn name(self) -> &'static [u8] {
        match self {
            LineEnding::None => b"None",
            LineEnding::OpenArrow => b"OpenArrow",
            LineEnding::ClosedArrow => b"ClosedArrow",
            LineEnding::Square => b"Square",
            LineEnding::Circle => b"Circle",
            LineEnding::Diamond => b"Diamond",
            LineEnding::Butt => b"Butt",
            LineEnding::Slash => b"Slash",
        }
    }
}

impl Shape {
    /// The shape moved by `d` (page space); none for text marks, which belong to their text.
    pub fn shifted(&self, d: [f64; 2]) -> Option<Shape> {
        let p = |q: &[f64; 2]| [q[0] + d[0], q[1] + d[1]];
        let r = |q: &[f64; 4]| [q[0] + d[0], q[1] + d[1], q[2] + d[0], q[3] + d[1]];
        Some(match self {
            Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Squiggly(_) => return None,
            Shape::Note(at) => Shape::Note(p(at)),
            Shape::Ink(st) => Shape::Ink(st.iter().map(|s| s.iter().map(p).collect()).collect()),
            Shape::Square(q) => Shape::Square(r(q)),
            Shape::Circle(q) => Shape::Circle(r(q)),
            Shape::Caret(q) => Shape::Caret(r(q)),
            Shape::Arrow(a, b) => Shape::Arrow(p(a), p(b)),
            Shape::Line { from, to, start_end, end_end } => Shape::Line { from: p(from), to: p(to), start_end: *start_end, end_end: *end_end },
            Shape::Polygon(pts) => Shape::Polygon(pts.iter().map(p).collect()),
            Shape::PolyLine(pts) => Shape::PolyLine(pts.iter().map(p).collect()),
            Shape::PressureInk(st) => Shape::PressureInk(st.iter().map(|s| s.iter().map(|q| [q[0] + d[0], q[1] + d[1], q[2]]).collect()).collect()),
            Shape::FreeText { rect, size, align, border_color, fill_color, font, fit } => {
                Shape::FreeText { rect: r(rect), size: *size, align: *align, border_color: *border_color, fill_color: *fill_color, font: font.clone(), fit: *fit }
            }
        })
    }

    /// The rectangle round a drawing's points, its line's width apart; none for what has no points
    /// to turn or stretch: text marks, notes, text boxes, carets.
    pub fn extent(&self) -> Option<[f64; 4]> {
        let pts: Vec<[f64; 2]> = match self {
            Shape::Ink(st) => st.iter().flatten().copied().collect(),
            Shape::PressureInk(st) => st.iter().flatten().map(|q| [q[0], q[1]]).collect(),
            Shape::Square(r) | Shape::Circle(r) => vec![[r[0], r[1]], [r[2], r[3]]],
            Shape::Arrow(a, b) | Shape::Line { from: a, to: b, .. } => vec![*a, *b],
            Shape::Polygon(p) | Shape::PolyLine(p) => p.clone(),
            _ => return None,
        };
        if pts.is_empty() || pts.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
            return None;
        }
        Some(pts.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, p| [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]))
    }

    /// The shape turned `deg` degrees clockwise as shown (page space, y down) about the middle of
    /// its points: a rectangle becomes the polygon of its corners and an ellipse a polygon along
    /// it, as a `/Square` or `/Circle` can't turn. None for what has no points to turn: text
    /// marks, notes, text boxes, carets.
    pub fn rotated(&self, deg: f64) -> Option<Shape> {
        if !deg.is_finite() {
            return None;
        }
        let b = self.extent()?;
        if deg % 360.0 == 0.0 {
            return Some(self.clone());
        }
        let c = [(b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0];
        let (sn, cs) = deg.to_radians().sin_cos();
        let t = |p: &[f64; 2]| {
            let (dx, dy) = (p[0] - c[0], p[1] - c[1]);
            [c[0] + dx * cs - dy * sn, c[1] + dx * sn + dy * cs]
        };
        Some(match self {
            Shape::Ink(st) => Shape::Ink(st.iter().map(|s| s.iter().map(t).collect()).collect()),
            Shape::PressureInk(st) => Shape::PressureInk(st.iter().map(|s| s.iter().map(|q| {
                let p = t(&[q[0], q[1]]);
                [p[0], p[1], q[2]]
            }).collect()).collect()),
            Shape::Square(r) => Shape::Polygon([[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]].iter().map(t).collect()),
            Shape::Circle(r) => Shape::Polygon(ellipse_points(r).iter().map(t).collect()),
            Shape::Polygon(p) => Shape::Polygon(p.iter().map(t).collect()),
            Shape::PolyLine(p) => Shape::PolyLine(p.iter().map(t).collect()),
            other => {
                let [a, b] = other.ends()?;
                other.with_ends(t(&a), t(&b))?
            }
        })
    }

    /// A line's or an arrow's ends: its start (an arrow's tail) and its end.
    pub fn ends(&self) -> Option<[[f64; 2]; 2]> {
        match self {
            Shape::Arrow(a, b) | Shape::Line { from: a, to: b, .. } => Some([*a, *b]),
            _ => None,
        }
    }

    /// A line or an arrow with its ends at `a` and `b`, its endings kept.
    pub fn with_ends(&self, a: [f64; 2], b: [f64; 2]) -> Option<Shape> {
        match self {
            Shape::Arrow(..) => Some(Shape::Arrow(a, b)),
            Shape::Line { start_end, end_end, .. } => Some(Shape::Line { from: a, to: b, start_end: *start_end, end_end: *end_end }),
            _ => None,
        }
    }

    /// The shape stretched from rectangle `from` to `to` (page space): its points mapped across;
    /// none for text marks and notes (a note's icon keeps its size: it moves to `to`'s corner).
    pub fn fitted(&self, from: [f64; 4], to: [f64; 4]) -> Option<Shape> {
        let (fw, fh) = ((from[2] - from[0]).max(1e-6), (from[3] - from[1]).max(1e-6));
        let (sx, sy) = ((to[2] - to[0]) / fw, (to[3] - to[1]) / fh);
        let m = |q: &[f64; 2]| [to[0] + (q[0] - from[0]) * sx, to[1] + (q[1] - from[1]) * sy];
        let r = |q: &[f64; 4]| {
            let (a, b) = (m(&[q[0], q[1]]), m(&[q[2], q[3]]));
            [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
        };
        Some(match self {
            Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Squiggly(_) | Shape::Note(_) => return None,
            Shape::Ink(st) => Shape::Ink(st.iter().map(|s| s.iter().map(m).collect()).collect()),
            Shape::Square(q) => Shape::Square(r(q)),
            Shape::Circle(q) => Shape::Circle(r(q)),
            Shape::Caret(q) => Shape::Caret(r(q)),
            Shape::Arrow(a, b) => Shape::Arrow(m(a), m(b)),
            Shape::Line { from, to, start_end, end_end } => Shape::Line { from: m(from), to: m(to), start_end: *start_end, end_end: *end_end },
            Shape::Polygon(pts) => Shape::Polygon(pts.iter().map(m).collect()),
            Shape::PolyLine(pts) => Shape::PolyLine(pts.iter().map(m).collect()),
            Shape::PressureInk(st) => Shape::PressureInk(st.iter().map(|s| s.iter().map(|q| {
                let p = m(&[q[0], q[1]]);
                [p[0], p[1], q[2]]
            }).collect()).collect()),
            Shape::FreeText { rect, size, align, border_color, fill_color, font, fit } => {
                Shape::FreeText { rect: r(rect), size: *size, align: *align, border_color: *border_color, fill_color: *fill_color, font: font.clone(), fit: *fit }
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Markup {
    pub shape: Shape,
    /// RGB, 0..1.
    pub color: [f64; 3],
    /// 0..1: highlights are usually translucent, the rest opaque.
    pub opacity: f64,
    /// Line width in points, for ink, rectangles and arrows (text marks take theirs from the
    /// text's height).
    pub width: f64,
    pub contents: Option<String>,
    /// The interior colour of squares, circles, polygons and lines (`/IC`), RGB 0..1.
    #[serde(default)]
    pub fill_color: Option<[f64; 3]>,
    /// A dash pattern in points (`/BS /D`), empty for a solid line.
    #[serde(default)]
    pub dash: Vec<f64>,
    /// `/T`: who made it.
    #[serde(default)]
    pub author: Option<String>,
    /// `/Subj`: its subject.
    #[serde(default)]
    pub subject: Option<String>,
    /// `/IRT`: the annotation this one replies to, with `/RT /R`.
    #[serde(default)]
    pub in_reply_to: Option<Ref>,
    /// `/F`'s flags; left out, an edit keeps the flags the annotation has (4: print).
    #[serde(default)]
    pub flags: Option<u32>,
    /// `/OC`: the layer it belongs to.
    #[serde(default)]
    pub ocg: Option<Ref>,
    /// `/Open`: a note's popup starts open.
    #[serde(default)]
    pub open: bool,
    /// Where it goes in the page's annotation list, when adding it.
    #[serde(default)]
    pub insert_at: Option<usize>,
    /// Measurement settings and label, when this markup measures something.
    #[serde(default)]
    pub measure: Option<reader_core::measure::MeasureData>,
    /// Review status.
    #[serde(default)]
    pub status: reader_core::measure::AnnotStatus,
}

impl Default for Markup {
    fn default() -> Self {
        Self {
            shape: Shape::Note([0.0, 0.0]),
            color: [0.0; 3],
            opacity: 1.0,
            width: 1.0,
            contents: None,
            fill_color: None,
            dash: Vec::new(),
            author: None,
            subject: None,
            in_reply_to: None,
            flags: None,
            ocg: None,
            open: false,
            insert_at: None,
            measure: None,
            status: reader_core::measure::AnnotStatus::None,
        }
    }
}

/// An annotation on a page, as the editor sees it.
#[derive(Clone, Debug)]
pub struct PageAnnot {
    pub annot: Ref,
    pub subtype: String,
    /// Its rectangle, in page space.
    pub rect: [f64; 4],
    /// What it is, for the kinds the editor makes (any other kind can only be removed).
    pub markup: Option<Markup>,
}

impl PageAnnot {
    /// A visual signature placed here is a stamp named by `stamp`, outside the stamp library.
    pub fn is_signature(&self, d: &EditDoc) -> bool {
        self.subtype == "Stamp"
            && super::stamps::placed(d, self.annot).is_none()
            && d.get_dict(self.annot).is_some_and(|a| matches!(d.dget(&a, b"NM"), Some(Obj::Str(s)) if decode_text(&s).starts_with("reader-")))
    }
}

/// A free-text annotation can declare a callout by intent or by its leader line.
pub fn is_callout(d: &EditDoc, annot: Ref) -> bool {
    d.get_dict(annot).is_some_and(|a| a.has(b"CL") || d.dget(&a, b"IT").is_some_and(|it| it.as_name() == Some(b"FreeTextCallout")))
}

/// A note icon's side, in points.
pub const NOTE: f64 = 20.0;

/// A unique name (`/NM`) and the current time as a PDF date, for a new annotation's operation.
/// They live in the operation, so undo and redo rebuild the same objects.
pub fn stamp() -> (String, String) {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    (format!("reader-{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>()), super::pages::now_pdf_date())
}

/// A PDF date string from one a caller gave: `D:20240102030405Z` stays as it is, and an ISO
/// date or date-time (`2024-01-02`, `2024-01-02T03:04:05Z`, `2024-01-02 03:04:05+01:00`) becomes
/// one. Text that isn't a date is written as it came, so a caller's own date format survives.
pub fn pdf_date(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() || t.starts_with("D:") {
        return t.to_string();
    }
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() < 4 {
        return t.to_string();
    }
    let num = |from: usize, len: usize| -> Option<u32> { t.get(from..from + len).and_then(|x| x.parse().ok()) };
    let sep = t.get(4..5).map(str::to_string).unwrap_or_default();
    if !matches!(sep.as_str(), "-" | "." | "/" | "") {
        return t.to_string();
    }
    let year = num(0, 4);
    let month = num(5, 2).or_else(|| num(4, 2));
    let day = num(8, 2).or_else(|| num(6, 2));
    let (Some(y), Some(m), Some(d)) = (year, month, day) else { return t.to_string() };
    let mut out = format!("D:{y:04}{m:02}{d:02}");
    if let Some(at) = t.find(['T', ' ']) {
        let rest = &t[at + 1..];
        if let Some(h) = rest.get(0..2).and_then(|x| x.parse::<u32>().ok()) {
            let mi = rest.get(3..5).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
            let se = rest.get(6..8).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
            out.push_str(&format!("{h:02}{mi:02}{se:02}"));
        }
        if rest.ends_with('Z') {
            out.push('Z');
        } else if let Some(i) = rest.find(['+', '-']) {
            let zone = &rest[i..];
            let sign = &zone[..1];
            let zh = zone.get(1..3).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
            let zm = zone.get(4..6).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
            out.push_str(&format!("{sign}{zh:02}'{zm:02}'"));
        }
    }
    out
}

/// The bits of an annotation's `/F` (ISO 32000-1 Table 165), by the names reports use.
pub const ANNOT_FLAGS: [(&str, u32); 10] = [
    ("invisible", 1),
    ("hidden", 2),
    ("print", 4),
    ("no_zoom", 8),
    ("no_rotate", 16),
    ("no_view", 32),
    ("read_only", 64),
    ("locked", 128),
    ("toggle_no_view", 256),
    ("locked_contents", 512),
];

/// `/F` from flag names (`hidden,print`, `hidden print`, `hidden|print`), a number, or both.
pub fn parse_annot_flags(s: &str) -> Result<u32> {
    let mut out = 0u32;
    for part in s.split([',', ' ', '|', '+', ';']).map(str::trim).filter(|p| !p.is_empty()) {
        if let Ok(n) = part.parse::<u32>() {
            out |= n;
            continue;
        }
        let key = part.to_ascii_lowercase().replace('-', "_");
        let bit = ANNOT_FLAGS.iter().find(|(name, _)| *name == key).map(|(_, b)| *b).ok_or_else(|| {
            invalid(format!("no annotation flag `{part}`: {}", ANNOT_FLAGS.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ")))
        })?;
        out |= bit;
    }
    Ok(out)
}

/// The names of `/F`'s set bits.
pub fn flag_names(f: u32) -> Vec<&'static str> {
    ANNOT_FLAGS.iter().filter(|(_, b)| f & *b != 0).map(|(n, _)| *n).collect()
}

/// A standard font's resource name in an annotation's appearance, so text boxes on one
/// annotation's resources don't collide (`Helv` is the default, and what a reader without the
/// named font falls back to).
fn standard_resource(f: StandardFont) -> &'static str {
    use StandardFont as F;
    match f {
        F::Helvetica => "Helv",
        F::HelveticaBold => "HeBo",
        F::HelveticaOblique => "HeOb",
        F::HelveticaBoldOblique => "HeBO",
        F::TimesRoman => "TiRo",
        F::TimesBold => "TiBo",
        F::TimesItalic => "TiIt",
        F::TimesBoldItalic => "TiBI",
        F::Courier => "Cour",
        F::CourierBold => "CoBo",
        F::CourierOblique => "CoOb",
        F::CourierBoldOblique => "CoBO",
        F::Symbol => "Symb",
        F::ZapfDingbats => "Zapf",
    }
}

fn standard_by_resource(name: &str) -> Option<StandardFont> {
    use StandardFont as F;
    Some(match name {
        "Helv" => F::Helvetica,
        "HeBo" => F::HelveticaBold,
        "HeOb" => F::HelveticaOblique,
        "HeBO" => F::HelveticaBoldOblique,
        "TiRo" => F::TimesRoman,
        "TiBo" => F::TimesBold,
        "TiIt" => F::TimesItalic,
        "TiBI" => F::TimesBoldItalic,
        "Cour" => F::Courier,
        "CoBo" => F::CourierBold,
        "CoOb" => F::CourierOblique,
        "CoBO" => F::CourierBoldOblique,
        "Symb" => F::Symbol,
        "Zapf" => F::ZapfDingbats,
        _ => return None,
    })
}

/// A standard font's code for a character (Symbol's and ZapfDingbats' own encodings are the
/// character's code).
pub(super) fn standard_code(f: StandardFont, c: char) -> Option<u8> {
    if f.own_encoding() {
        ('\u{20}'..='\u{ff}').contains(&c).then_some(c as u8)
    } else {
        super::stamp::win_ansi_code(c)
    }
}

/// A standard font's width for a code, or 556 for one it lacks.
fn standard_width(f: StandardFont, c: u8) -> f64 {
    let w = f.width(c);
    if w > 0.0 { w } else { 556.0 }
}

/// Offer a text box's font face to its setter (a font file's, or a system family's).
fn seed_text_font(set: &mut Setter, font: &FontSpec) -> Result<()> {
    match font {
        FontSpec::Standard(_) => Ok(()),
        FontSpec::Embedded { bytes, index, .. } => {
            let data: std::sync::Arc<dyn AsRef<[u8]> + Send + Sync> = bytes.clone();
            if set.seed(data, *index) {
                Ok(())
            } else {
                Err(unsupported("that font can't be embedded: its licence forbids it, or it has no outlines"))
            }
        }
        FontSpec::System(name) => {
            let (data, index) = super::fonts::system_face(name)
                .ok_or_else(|| unsupported(&format!("no font family {name:?} is installed here, or this build has no system fonts: give a font file instead")))?;
            if set.seed(data, index) {
                Ok(())
            } else {
                Err(unsupported(&format!("the system font {name:?} can't be embedded")))
            }
        }
    }
}

/// Helvetica is the default, so an explicit choice and a reopened box compare alike.
pub fn normalize_text_box_font(font: Option<FontSpec>) -> Option<FontSpec> {
    font.filter(|f| *f != FontSpec::Standard(StandardFont::Helvetica))
}

/// Can this face be used in a new annotation, including its embedding permissions?
pub fn text_box_font_available(font: &FontSpec) -> bool {
    use super::scripts::Face;
    match font {
        FontSpec::Standard(_) => true,
        FontSpec::System(name) => super::fonts::system_face(name).is_some_and(|(data, index)| Face::new(data, index, true).is_some()),
        FontSpec::Embedded { bytes, index, .. } => Face::new(bytes.clone(), *index, true).is_some(),
    }
}

pub fn text_box_font_label(font: Option<&FontSpec>) -> String {
    use StandardFont as F;
    match font {
        None | Some(FontSpec::Standard(F::Helvetica)) => "Helvetica".into(),
        Some(FontSpec::Standard(F::HelveticaBold)) => "Helvetica Bold".into(),
        Some(FontSpec::Standard(F::HelveticaOblique)) => "Helvetica Italic".into(),
        Some(FontSpec::Standard(F::HelveticaBoldOblique)) => "Helvetica Bold Italic".into(),
        Some(FontSpec::Standard(F::TimesRoman)) => "Times".into(),
        Some(FontSpec::Standard(F::TimesBold)) => "Times Bold".into(),
        Some(FontSpec::Standard(F::TimesItalic)) => "Times Italic".into(),
        Some(FontSpec::Standard(F::TimesBoldItalic)) => "Times Bold Italic".into(),
        Some(FontSpec::Standard(F::Courier)) => "Courier".into(),
        Some(FontSpec::Standard(F::CourierBold)) => "Courier Bold".into(),
        Some(FontSpec::Standard(F::CourierOblique)) => "Courier Italic".into(),
        Some(FontSpec::Standard(F::CourierBoldOblique)) => "Courier Bold Italic".into(),
        Some(f) => f.describe(),
    }
}

fn installed_family(name: &str) -> Option<FontSpec> {
    let font = FontSpec::System(reader_core::fonts::canonical_family(name)?);
    text_box_font_available(&font).then_some(font)
}

fn add_family(out: &mut Vec<Option<FontSpec>>, font: FontSpec) {
    let font = normalize_text_box_font(Some(font));
    if !out.iter().any(|other| match (other, &font) {
        (Some(FontSpec::System(a)), Some(FontSpec::System(b))) => a.eq_ignore_ascii_case(b),
        _ => *other == font,
    }) {
        out.push(font);
    }
}

/// The three standard prose families, followed by common document fonts installed here.
pub fn common_text_box_fonts() -> Vec<Option<FontSpec>> {
    let mut out = vec![None, Some(FontSpec::Standard(StandardFont::TimesRoman)), Some(FontSpec::Standard(StandardFont::Courier))];
    for name in ["Arial", "Times New Roman", "Georgia", "Palatino", "Garamond", "Verdana", "Calibri", "Cambria", "Courier New", "Menlo", "Consolas"] {
        if let Some(font) = installed_family(name) {
            add_family(&mut out, font);
        }
    }
    out
}

fn strip_subset_tag(name: &str) -> &str {
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => rest,
        _ => name,
    }
}

fn font_descriptor(d: &EditDoc, font: &Dict) -> Option<Dict> {
    d.dget(font, b"FontDescriptor")
        .or_else(|| {
            let descendants = d.dget(font, b"DescendantFonts")?;
            let first = d.resolve(descendants.as_array()?.first()?);
            d.dget(first.as_dict()?, b"FontDescriptor")
        })
        .and_then(|o| o.as_dict().cloned())
}

fn descriptor_family(d: &EditDoc, font: &Dict) -> Option<String> {
    let descriptor = font_descriptor(d, font)?;
    match d.dget(&descriptor, b"FontFamily")? {
        Obj::Str(s) => Some(decode_text(&s)).filter(|n| !n.trim().is_empty()),
        Obj::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
        _ => None,
    }
}

/// Identity and style read from an embedded TrueType/OpenType `FontFile2` or `FontFile3` stream.
/// Producers such as Microsoft Print To PDF give CID fonts synthetic names (`/CIDFont+F1`), omit
/// `/FontFamily` and `/FontWeight`, and set misleading `/Flags`; the embedded font's own `name`,
/// `OS/2`, `head` and `post` tables carry the real family, weight, slant and class.
#[derive(Clone, Debug, Default)]
pub(crate) struct EmbeddedFontMeta {
    pub names: Vec<String>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub mono: Option<bool>,
    pub serif: Option<bool>,
}

/// Bounded per-page cache of decoded SFNT `FontFile2`/`FontFile3` metadata so reused Form XObjects
/// decode each indirect font stream once and an adversarial page with hundreds of distinct embedded
/// fonts cannot stall hover or font-menu population.
#[derive(Default)]
pub(crate) struct EmbeddedFontCache {
    by_ref: HashMap<Ref, Option<Rc<EmbeddedFontMeta>>>,
    decodes: usize,
    decoded_bytes: usize,
}

impl EmbeddedFontCache {
    const MAX_DECODES: usize = 64;
    const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
    const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

    fn cache_none(by_ref: &mut HashMap<Ref, Option<Rc<EmbeddedFontMeta>>>, file: &Obj) {
        if let Some(r) = file.as_ref() {
            by_ref.insert(r, None);
        }
    }

    pub(crate) fn meta_for_obj(&mut self, d: &EditDoc, file: &Obj) -> Option<Rc<EmbeddedFontMeta>> {
        if let Some(r) = file.as_ref()
            && let Some(cached) = self.by_ref.get(&r)
        {
            return cached.clone();
        }
        let resolved = d.resolve(file);
        let Obj::Stream(stream) = resolved else {
            Self::cache_none(&mut self.by_ref, file);
            return None;
        };
        let subtype = d.dget(&stream.dict, b"Subtype");
        if let Some(name) = subtype.as_ref().and_then(Obj::as_name)
            && name != b"OpenType"
        {
            Self::cache_none(&mut self.by_ref, file);
            return None;
        }
        if self.decodes >= Self::MAX_DECODES {
            return None;
        }
        let remaining = Self::MAX_TOTAL_BYTES.saturating_sub(self.decoded_bytes);
        let cap = remaining.min(Self::MAX_FONT_BYTES);
        if cap == 0 {
            return None;
        }
        self.decodes += 1;
        let meta = match d.stream_decoded_bounded(&stream, cap) {
            Some(bytes) => {
                self.decoded_bytes = self.decoded_bytes.saturating_add(bytes.len());
                embedded_font_meta_from_bytes(&bytes).map(Rc::new)
            }
            None => {
                self.decoded_bytes = self.decoded_bytes.saturating_add(cap);
                None
            }
        };
        if let Some(r) = file.as_ref() {
            self.by_ref.insert(r, meta.clone());
        }
        meta
    }

    pub(crate) fn meta_for_font(&mut self, d: &EditDoc, font: &Dict) -> Option<Rc<EmbeddedFontMeta>> {
        let descriptor = font_descriptor(d, font)?;
        let file = descriptor.get(b"FontFile2").or_else(|| descriptor.get(b"FontFile3"))?;
        self.meta_for_obj(d, file)
    }
}

/// Match whole ASCII words (delimited by non-alphanumeric separators) to avoid substring false
/// positives such as `"code"` inside `"Unicode"` or `"demi"` inside `"Academic"`.
pub(crate) fn has_word(text: &str, words: &[&str]) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .any(|tok| words.iter().any(|w| tok.eq_ignore_ascii_case(w)))
}

/// Read `name`, `OS/2`, `head` and `post` metadata from an embedded SFNT font program.
fn embedded_font_meta_from_bytes(bytes: &[u8]) -> Option<EmbeddedFontMeta> {
    use skrifa::MetadataProvider;
    use skrifa::raw::TableProvider;
    use skrifa::raw::tables::{head::MacStyle, os2::SelectionFlags};
    use skrifa::string::StringId;

    const MAX_NAME_CHARS: usize = 256;
    let sfnt = skrifa::FontRef::new(bytes).ok()?;

    let mut names = Vec::new();
    let mut push_name = |raw: &str| {
        let clean = strip_subset_tag(raw.trim()).trim();
        if clean.is_empty() {
            return;
        }
        if !names.iter().any(|n: &String| n.eq_ignore_ascii_case(clean)) {
            names.push(clean.to_string());
        }
        let fam = super::chain::family_of(clean);
        let fam = fam.trim();
        if !fam.is_empty() && !names.iter().any(|n: &String| n.eq_ignore_ascii_case(fam)) {
            names.push(fam.to_string());
        }
    };
    let mut style_strings = Vec::new();
    for id in [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME, StringId::WWS_FAMILY_NAME, StringId::FULL_NAME, StringId::POSTSCRIPT_NAME] {
        if let Some(s) = sfnt.localized_strings(id).english_or_first() {
            let text: String = s.chars().take(MAX_NAME_CHARS).collect();
            push_name(&text);
            // For PostScript names (`Arial-BoldMT`), only the suffix after `-` describes style;
            // checking the family prefix would match words like `Blackadder` or `Academic`.
            if id == StringId::POSTSCRIPT_NAME
                && let Some((_, suffix)) = strip_subset_tag(text.trim()).split_once('-')
                && !suffix.trim().is_empty()
            {
                style_strings.push(suffix.to_string());
            }
        }
    }
    for id in [StringId::TYPOGRAPHIC_SUBFAMILY_NAME, StringId::SUBFAMILY_NAME] {
        if let Some(s) = sfnt.localized_strings(id).english_or_first() {
            let text: String = s.chars().take(MAX_NAME_CHARS).collect();
            if !text.trim().is_empty() {
                style_strings.push(text);
            }
        }
    }

    let os2 = sfnt.os2().ok();
    let head = sfnt.head().ok();
    let post = sfnt.post().ok();

    let table_bold = match (&os2, &head) {
        (Some(o), h) => Some(o.us_weight_class() >= 600 || o.fs_selection().contains(SelectionFlags::BOLD) || h.as_ref().is_some_and(|h| h.mac_style().contains(MacStyle::BOLD))),
        (None, Some(h)) => Some(h.mac_style().contains(MacStyle::BOLD)),
        (None, None) => None,
    };
    let subfamily_bold = style_strings.iter().any(|s| {
        let lower = s.to_ascii_lowercase();
        has_word(s, &["bold", "black", "heavy", "semibold", "demibold", "demi", "extrabold", "ultrabold"])
            || ["bold", "semibold", "demibold", "extrabold", "ultrabold"].iter().any(|w| lower.contains(w))
    });
    let bold = if subfamily_bold { Some(true) } else { table_bold };

    let post_italic = post.as_ref().is_some_and(|p| p.italic_angle().to_f64().abs() > 0.5);
    let table_italic = match (&os2, &head) {
        (Some(o), h) => Some(o.fs_selection().contains(SelectionFlags::ITALIC) || o.fs_selection().contains(SelectionFlags::OBLIQUE) || h.as_ref().is_some_and(|h| h.mac_style().contains(MacStyle::ITALIC)) || post_italic),
        (None, Some(h)) => Some(h.mac_style().contains(MacStyle::ITALIC) || post_italic),
        (None, None) => post.as_ref().map(|_| post_italic),
    };
    let subfamily_italic = style_strings.iter().any(|s| {
        let lower = s.to_ascii_lowercase();
        lower.contains("italic") || lower.contains("oblique")
    });
    let italic = if subfamily_italic { Some(true) } else { table_italic };

    let has_any = |items: &[String], words: &[&str]| {
        items.iter().any(|s| {
            let lower = s.to_ascii_lowercase();
            words.iter().any(|w| lower.contains(w))
        })
    };

    let panose = os2.as_ref().map(|o| o.panose_10()).filter(|p| p.len() == 10);
    let mono = if post.as_ref().is_some_and(|p| p.is_fixed_pitch() != 0)
        || panose.is_some_and(|p| p[0] == 2 && p[3] == 9)
        || has_any(&names, &["courier", "mono", "consolas", "menlo", "inconsolata", "fira code", "source code", "jetbrains"])
    {
        Some(true)
    } else if post.is_some() && panose.is_some_and(|p| p[0] == 2 && !matches!(p[3], 0 | 9)) {
        Some(false)
    } else {
        None
    };

    // Trust OS/2 class and PANOSE first; fall back to unambiguous family keywords when OS/2 is
    // absent or unclassified (0).
    let os2_serif = os2.as_ref().and_then(|o| match (o.s_family_class() >> 8) as u8 {
        1..=5 | 7 => Some(true),
        8 => Some(false),
        _ => panose.and_then(|p| {
            if p[0] != 2 {
                return None;
            }
            match p[1] {
                2..=10 => Some(true),
                11..=15 => Some(false),
                _ => None,
            }
        }),
    });
    let serif = os2_serif.or_else(|| {
        let sans_name = has_any(&names, &["sans", "helvetica", "arial", "calibri", "verdana", "tahoma", "segoe", "trebuchet", "roboto", "grotesk", "gothic"])
            || names.iter().any(|n| n.eq_ignore_ascii_case("inter"));
        let serif_name = has_any(&names, &["times", "roman", "serif", "georgia", "garamond", "minion", "cambria", "palatino", "caslon", "baskerville", "libertine", "caladea"]);
        if sans_name {
            Some(false)
        } else if serif_name {
            Some(true)
        } else {
            None
        }
    });

    if names.is_empty() && bold.is_none() && italic.is_none() && mono.is_none() && serif.is_none() {
        return None;
    }
    Some(EmbeddedFontMeta { names, bold, italic, mono, serif })
}

fn standard_variant(base: StandardFont, bold: bool, italic: bool) -> StandardFont {
    use StandardFont as F;
    match base {
        F::Helvetica | F::HelveticaBold | F::HelveticaOblique | F::HelveticaBoldOblique => match (bold, italic) {
            (false, false) => F::Helvetica,
            (true, false) => F::HelveticaBold,
            (false, true) => F::HelveticaOblique,
            (true, true) => F::HelveticaBoldOblique,
        },
        F::TimesRoman | F::TimesBold | F::TimesItalic | F::TimesBoldItalic => match (bold, italic) {
            (false, false) => F::TimesRoman,
            (true, false) => F::TimesBold,
            (false, true) => F::TimesItalic,
            (true, true) => F::TimesBoldItalic,
        },
        F::Courier | F::CourierBold | F::CourierOblique | F::CourierBoldOblique => match (bold, italic) {
            (false, false) => F::Courier,
            (true, false) => F::CourierBold,
            (false, true) => F::CourierOblique,
            (true, true) => F::CourierBoldOblique,
        },
        other => other,
    }
}

fn installed_styled_family(name: &str, bold: bool, italic: bool) -> Option<FontSpec> {
    let trimmed = name.trim();
    let canonical = reader_core::fonts::canonical_family(trimmed).or_else(|| {
        for suffix in [" Bold Italic", " Bold Oblique", " Italic Bold", " Oblique Bold", " Bold", " Italic", " Oblique", " Regular"] {
            if let Some(prefix) = super::fonts::strip_suffix_ascii_ci(trimmed, suffix) {
                let base = prefix.trim_end_matches([' ', '-', ',']);
                if let Some(c) = reader_core::fonts::canonical_family(base) {
                    return Some(c);
                }
            }
        }
        None
    })?;
    let font = FontSpec::System(super::fonts::styled_system_family(&canonical, bold, italic));
    text_box_font_available(&font).then_some(font)
}

fn match_styled_candidates(candidates: &[&str], style: super::chain::Style, fallback: &impl Fn() -> FontSpec) -> Option<FontSpec> {
    for &candidate in candidates {
        let key: String = candidate.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
        match key.as_str() {
            "symbol" | "zapfdingbats" | "zapfdingbat" => return Some(fallback()),
            "helvetica"
            | "helveticaregular"
            | "helveticabold"
            | "helveticaoblique"
            | "helveticaitalic"
            | "helveticaboldoblique"
            | "helveticabolditalic" => return Some(FontSpec::Standard(standard_variant(StandardFont::Helvetica, style.bold, style.italic))),
            "times" | "timesroman" | "timesbold" | "timesitalic" | "timesbolditalic" => {
                return Some(FontSpec::Standard(standard_variant(StandardFont::TimesRoman, style.bold, style.italic)));
            }
            "courier" | "courierbold" | "courieroblique" | "courierboldoblique" => {
                return Some(FontSpec::Standard(standard_variant(StandardFont::Courier, style.bold, style.italic)));
            }
            _ => {}
        }
    }
    if let Some(found) = candidates.iter().find_map(|&cand| installed_styled_family(cand, style.bold, style.italic)) {
        return Some(found);
    }
    if let Some(std_font) = candidates.iter().find_map(|&cand| StandardFont::from_name(cand))
        && !std_font.own_encoding()
    {
        return Some(FontSpec::Standard(standard_variant(std_font, style.bold, style.italic)));
    }
    None
}

/// Resolve a sampled page font (keeping its bold and italic weight/slant) to a usable `FontSpec`:
/// standard PDF families keep their exact standard variant, installed system fonts resolve with
/// weight/slant when embeddable, opaque PDF names (such as `CIDFont+F2`) fall back to the embedded
/// SFNT `name` table, and unknown/missing fonts fall back to the matching prose standard family
/// (mono / serif / sans) in the same weight and slant.
pub(crate) fn resolve_styled_font(d: &EditDoc, font: Option<&Dict>, name: &str, style: super::chain::Style, embedded: Option<&EmbeddedFontMeta>) -> FontSpec {
    let clean = strip_subset_tag(name);
    let family = super::chain::family_of(clean);
    let descriptor = font.and_then(|f| descriptor_family(d, f));
    let mut pdf_candidates: Vec<&str> = Vec::new();
    for cand in descriptor.as_deref().into_iter().chain([family.as_str(), clean]) {
        if !cand.is_empty() && !pdf_candidates.iter().any(|c| c.eq_ignore_ascii_case(cand)) {
            pdf_candidates.push(cand);
        }
    }
    let fallback_std = || {
        let base = if style.mono {
            StandardFont::Courier
        } else if style.serif {
            StandardFont::TimesRoman
        } else {
            StandardFont::Helvetica
        };
        FontSpec::Standard(standard_variant(base, style.bold, style.italic))
    };
    if let Some(found) = match_styled_candidates(&pdf_candidates, style, &fallback_std) {
        return found;
    }
    if let Some(meta) = embedded {
        let embedded_candidates: Vec<&str> = meta.names.iter().map(String::as_str).collect();
        if let Some(found) = match_styled_candidates(&embedded_candidates, style, &fallback_std) {
            return found;
        }
    }
    fallback_std()
}

fn match_document_family(candidates: &[&str]) -> Option<Option<FontSpec>> {
    // A standard font keeps its PDF metrics even on a system with a family of that name.
    // For aliases such as Arial the actual installed family takes precedence.
    for &candidate in candidates {
        let key: String = candidate.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
        match key.as_str() {
            "symbol" | "zapfdingbats" | "zapfdingbat" => return Some(None),
            "helvetica"
            | "helveticaregular"
            | "helveticabold"
            | "helveticaoblique"
            | "helveticaitalic"
            | "helveticaboldoblique"
            | "helveticabolditalic" => return Some(Some(FontSpec::Standard(StandardFont::Helvetica))),
            "times" | "timesroman" | "timesbold" | "timesitalic" | "timesbolditalic" => return Some(Some(FontSpec::Standard(StandardFont::TimesRoman))),
            "courier" | "courierbold" | "courieroblique" | "courierboldoblique" => return Some(Some(FontSpec::Standard(StandardFont::Courier))),
            _ => {}
        }
    }
    if let Some(font) = candidates.iter().find_map(|&c| installed_family(c)) {
        return Some(Some(font));
    }
    use StandardFont as F;
    let standard = candidates.iter().find_map(|&c| F::from_name(c))?;
    Some(Some(FontSpec::Standard(match standard {
        F::Helvetica | F::HelveticaBold | F::HelveticaOblique | F::HelveticaBoldOblique => F::Helvetica,
        F::TimesRoman | F::TimesBold | F::TimesItalic | F::TimesBoldItalic => F::TimesRoman,
        F::Courier | F::CourierBold | F::CourierOblique | F::CourierBoldOblique => F::Courier,
        F::Symbol | F::ZapfDingbats => return Some(None),
    })))
}

fn document_family(d: &EditDoc, font: &Dict, embedded_cache: &mut EmbeddedFontCache) -> Option<FontSpec> {
    let base = d.dget(font, b"BaseFont");
    let raw = base.as_ref().and_then(Obj::as_name).unwrap_or_default();
    let base_str = String::from_utf8_lossy(raw);
    let clean = strip_subset_tag(&base_str);
    let family = super::chain::family_of(clean);
    let descriptor = descriptor_family(d, font);
    let mut pdf_candidates: Vec<&str> = Vec::new();
    for cand in descriptor.as_deref().into_iter().chain([family.as_str(), clean]) {
        if !cand.is_empty() && !pdf_candidates.iter().any(|c| c.eq_ignore_ascii_case(cand)) {
            pdf_candidates.push(cand);
        }
    }
    if let Some(resolved) = match_document_family(&pdf_candidates) {
        return resolved;
    }
    let meta = embedded_cache.meta_for_font(d, font)?;
    let embedded_candidates: Vec<&str> = meta.names.iter().map(String::as_str).collect();
    match_document_family(&embedded_candidates).flatten()
}

/// Families usable for a text box, in resource order on the page and in its nested forms.
/// Each form and resource dictionary is read once, however deep, shared or (in a broken file)
/// cyclic, without recursion.
pub fn page_font_families(d: &EditDoc, page: usize) -> Vec<Option<FontSpec>> {
    let mut out = Vec::new();
    let Ok(page) = d.page(page) else { return out };
    let Some(res) = d.inherited(page, b"Resources") else { return out };
    let mut seen: HashSet<Ref> = res.as_ref().into_iter().collect();
    let mut seen_fonts: HashSet<Ref> = HashSet::new();
    let mut embedded_cache = EmbeddedFontCache::default();
    let Obj::Dict(resources) = d.resolve(&res) else { return out };
    let mut todo = vec![resources];
    while let Some(resources) = todo.pop() {
        if let Some(Obj::Dict(fonts)) = d.dget(&resources, b"Font") {
            for (_, value) in fonts.iter() {
                if value.as_ref().is_some_and(|r| !seen_fonts.insert(r)) {
                    continue;
                }
                if let Some(font) = d.resolve(value).as_dict().and_then(|f| document_family(d, f, &mut embedded_cache)) {
                    add_family(&mut out, font);
                }
            }
        }
        let Some(Obj::Dict(objects)) = d.dget(&resources, b"XObject") else { continue };
        // Pushed in reverse, so the forms are read in resource order.
        for (_, value) in objects.iter().collect::<Vec<_>>().into_iter().rev() {
            if value.as_ref().is_some_and(|r| !seen.insert(r)) {
                continue;
            }
            if let Some(form) = d.resolve(value).as_dict()
                && form.name(b"Subtype") == Some(b"Form")
                && form.get(b"Resources").and_then(Obj::as_ref).is_none_or(|r| seen.insert(r))
                && let Some(Obj::Dict(res)) = d.dget(form, b"Resources")
            {
                todo.push(res);
            }
        }
    }
    out
}

/// Use exactly the same codes, advances and fallback faces to fit, preview and save a box.
fn with_text_setter<T>(text: &str, font: Option<&FontSpec>, draw: impl FnOnce(&mut Setter, StandardFont, bool) -> Result<T>) -> Result<T> {
    let base_std = match font {
        Some(FontSpec::Standard(f)) => *f,
        _ => StandardFont::Helvetica,
    };
    let embedded = font.is_some_and(|f| !matches!(f, FontSpec::Standard(_)));
    let encode = |c: char| if embedded { None } else { standard_code(base_std, c) };
    let width = |c: u8| standard_width(base_std, c);
    let mut set = Setter::new(text, &encode, &width, None);
    if let Some(f) = font {
        seed_text_font(&mut set, f)?;
    }
    draw(&mut set, base_std, embedded)
}

fn subtype(s: &Shape) -> &'static [u8] {
    match s {
        Shape::Highlight(_) => b"Highlight",
        Shape::Underline(_) => b"Underline",
        Shape::StrikeOut(_) => b"StrikeOut",
        Shape::Squiggly(_) => b"Squiggly",
        Shape::Note(_) => b"Text",
        Shape::Ink(_) => b"Ink",
        Shape::Square(_) => b"Square",
        Shape::Circle(_) => b"Circle",
        Shape::Arrow(..) => b"Line",
        Shape::Line { .. } => b"Line",
        Shape::Polygon(_) => b"Polygon",
        Shape::PolyLine(_) => b"PolyLine",
        Shape::Caret(_) => b"Caret",
        Shape::PressureInk(_) => b"Ink",
        Shape::FreeText { .. } => b"FreeText",
    }
}

/// A pressure's share of the line's width: a light touch still draws.
fn pressed(p: f64) -> f64 {
    if p.is_finite() { p.clamp(0.1, 1.0) } else { 1.0 }
}

/// Space between a text box's edge and its text, in points.
const TEXT_PAD: f64 = 2.0;

/// `text` broken into lines at `size` points no wider than `width` (a word wider than the line is
/// broken where it must be), using the box's font and its fallback faces.
fn wrap(set: &mut Setter, text: &str, size: f64, width: f64) -> Result<Vec<String>> {
    let mut w = |s: &str| set.line(s).map(|l| l.width * size / 1000.0).map_err(no_font);
    let mut lines = Vec::new();
    for para in text.split('\n') {
        let mut line = String::new();
        for word in para.split(' ') {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if w(&cand)? <= width || line.is_empty() && w(word)? <= width {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // A word longer than the line, broken by characters.
            for c in word.chars() {
                if !line.is_empty() && w(&format!("{line}{c}"))? > width {
                    lines.push(std::mem::take(&mut line));
                }
                line.push(c);
            }
        }
        lines.push(line);
    }
    Ok(lines)
}

/// The least size a box's text is set at to fit it, in points: small, still readable. Text that
/// doesn't fit at it runs over the box rather than losing a character.
pub const FIT_MIN: f64 = 4.0;

/// The size `text` is set at in a box that fits `rect`: `size` when its lines fit the box's width
/// and height at it, else the largest tenth of a point below it, down to `FIT_MIN`, at which they
/// do (a tenth so the box shown as typed and the saved one agree to the point).
fn fit_size(set: &mut Setter, text: &str, rect: [f64; 4], size: f64) -> Result<f64> {
    let (w, h) = (rect[2] - rect[0] - 2.0 * TEXT_PAD, rect[3] - rect[1] - 2.0 * TEXT_PAD);
    let mut fits = |s: f64| -> Result<bool> {
        let lines = wrap(set, text, s, w)?;
        if lines.len() as f64 * s * 1.2 > h + 1e-6 {
            return Ok(false);
        }
        for l in &lines {
            if set.line(l).map_err(no_font)?.width * s / 1000.0 > w + 1e-6 {
                return Ok(false);
            }
        }
        Ok(true)
    };
    if size <= FIT_MIN || fits(size)? {
        return Ok(size);
    }
    // The tenths below it, from the least: none fitting, the least.
    let (least, most) = ((FIT_MIN * 10.0).ceil() as i64, (size * 10.0).ceil() as i64 - 1);
    if most < least || !fits(least as f64 / 10.0)? {
        return Ok(FIT_MIN);
    }
    // `lo` fits, `hi` doesn't (the size given, past the last tenth).
    let (mut lo, mut hi) = (least, most.saturating_add(1));
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if fits(mid as f64 / 10.0)? { lo = mid } else { hi = mid }
    }
    Ok(lo as f64 / 10.0)
}

/// The size `text` is set at in a text box that fits `rect` at `size` points or less (Helvetica,
/// as `text_box_preview` sets it). Fails on a character no font has, as saving would.
pub fn text_box_fit(text: &str, rect: [f64; 4], size: f64) -> Result<f64> {
    text_box_fit_with_font(text, rect, size, None)
}

pub fn text_box_fit_with_font(text: &str, rect: [f64; 4], size: f64, font: Option<&FontSpec>) -> Result<f64> {
    with_text_setter(text, font, |set, _, _| fit_size(set, text, rect, size))
}

/// A text box as it will be drawn, worked out while it's typed (`text_box_preview`).
#[derive(Clone, Debug, Default)]
pub struct TextBoxPreview {
    /// Each glyph's outline, in page space.
    pub glyphs: Vec<kurbo::BezPath>,
    pub lines: Vec<TextBoxLine>,
    /// How wide its widest line and how tall its lines are, its padding included (points): the
    /// box that just holds the text.
    pub width: f64,
    pub height: f64,
}

/// A line of a text box: the characters of the text it shows (`start..end`, a character range;
/// the space a line breaks at belongs to neither), its top and bottom (page space), and where
/// the caret goes before each of its characters and after the last (x, page space).
#[derive(Clone, Debug, Default)]
pub struct TextBoxLine {
    pub start: usize,
    pub end: usize,
    pub top: f64,
    pub bottom: f64,
    pub carets: Vec<f64>,
}

/// `text` set in a text box at `rect` (page space), `size` points high, as `appearance` draws
/// it: the same lines, glyphs and places, so a box typed in place looks the same once it's saved.
/// Fails on a character no font has, as saving would.
pub fn text_box_preview(text: &str, rect: [f64; 4], size: f64) -> Result<TextBoxPreview> {
    text_box_preview_with_font(text, rect, size, None)
}

pub fn text_box_preview_with_font(text: &str, rect: [f64; 4], size: f64, font: Option<&FontSpec>) -> Result<TextBoxPreview> {
    with_text_setter(text, font, |set, base_std, embedded| preview(set, text, rect, size, base_std, embedded))
}

fn preview(set: &mut Setter, text: &str, rect: [f64; 4], size: f64, base_std: StandardFont, embedded: bool) -> Result<TextBoxPreview> {
    let lines = wrap(set, text, size, rect[2] - rect[0] - 2.0 * TEXT_PAD)?;
    let cache = hayro_font::FontCache::new();
    let std_font = (!embedded).then(|| standard_font(&cache, base_std)).flatten();
    let base = |c: u8| match std_font.as_ref()?.glyph(std_font.as_ref()?.map_code(c as u32), c as u32) {
        hayro_font::FontGlyph::Outline(g) => Some(g.outline()),
        _ => None,
    };
    let em = size / 1000.0;
    let chars: Vec<char> = text.chars().collect();
    let mut p = TextBoxPreview { height: lines.len() as f64 * size * 1.2 + 2.0 * TEXT_PAD, ..Default::default() };
    let mut at = 0;
    let mut widest: f64 = 0.0;
    for (i, l) in lines.iter().enumerate() {
        // Where the line starts in the text: after the line break or the space it wrapped at.
        let n = l.chars().count();
        let starts = |k: usize| k + n <= chars.len() && chars[k..k + n].iter().copied().eq(l.chars());
        if i > 0 && (chars.get(at) == Some(&'\n') || !starts(at) && chars.get(at) == Some(&' ')) {
            at += 1;
        }
        let (x0, top) = (rect[0] + TEXT_PAD, rect[1] + TEXT_PAD + i as f64 * size * 1.2);
        let baseline = top + size * 0.8;
        let line = set.line(l).map_err(no_font)?;
        widest = widest.max(line.width * em);
        let placed = set.placed(&line, &base);
        let to_page = Affine::translate((x0, baseline)) * Affine::scale_non_uniform(em, -em);
        p.glyphs.extend(placed.iter().filter_map(|g| g.outline.as_ref().map(|o| to_page * o.clone())));
        // A caret before each character: where its glyph starts (a cluster's characters share
        // its advance); after the last, where the line ends.
        let mut carets = Vec::with_capacity(n + 1);
        for (k, g) in placed.iter().enumerate().filter(|(_, g)| g.chars > 0) {
            let next = placed[k + 1..].iter().find(|g| g.chars > 0).map_or(line.width, |g| g.x);
            carets.extend((0..g.chars).map(|j| x0 + (g.x + (next - g.x) * j as f64 / g.chars as f64) * em));
        }
        carets.truncate(n);
        while carets.len() < n {
            carets.push(x0 + line.width * em);
        }
        carets.push(x0 + line.width * em);
        p.lines.push(TextBoxLine { start: at, end: at + n, top, bottom: top + size * 1.2, carets });
        at += n;
    }
    p.width = widest + 2.0 * TEXT_PAD;
    Ok(p)
}

/// The characters of `text` no font on this system has for a text box, each once, in the order
/// they first come: what `text_box_preview` and saving refuse.
pub fn text_box_unset(text: &str) -> Vec<char> {
    text_box_unset_with_font(text, None)
}

/// An unavailable face is a font error from the preview, independent of the characters typed.
pub fn text_box_unset_with_font(text: &str, font: Option<&FontSpec>) -> Vec<char> {
    with_text_setter(text, font, |set, _, _| {
        let mut out = Vec::new();
        for c in text.chars().filter(|&c| c != '\n') {
            if !out.contains(&c) && !set.can(c) {
                out.push(c);
            }
        }
        Ok(out)
    })
    .unwrap_or_default()
}

// The renderer borrows the dictionary bytes for the lifetime of the cached font.
fn standard_font_dict_bytes(f: StandardFont) -> &'static [u8] {
    use StandardFont as F;
    match f {
        F::Helvetica => b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica/Encoding/WinAnsiEncoding>> BX",
        F::HelveticaBold => b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica-Bold/Encoding/WinAnsiEncoding>> BX",
        F::HelveticaOblique => b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica-Oblique/Encoding/WinAnsiEncoding>> BX",
        F::HelveticaBoldOblique => b"<</Type/Font/Subtype/Type1/BaseFont/Helvetica-BoldOblique/Encoding/WinAnsiEncoding>> BX",
        F::TimesRoman => b"<</Type/Font/Subtype/Type1/BaseFont/Times-Roman/Encoding/WinAnsiEncoding>> BX",
        F::TimesBold => b"<</Type/Font/Subtype/Type1/BaseFont/Times-Bold/Encoding/WinAnsiEncoding>> BX",
        F::TimesItalic => b"<</Type/Font/Subtype/Type1/BaseFont/Times-Italic/Encoding/WinAnsiEncoding>> BX",
        F::TimesBoldItalic => b"<</Type/Font/Subtype/Type1/BaseFont/Times-BoldItalic/Encoding/WinAnsiEncoding>> BX",
        F::Courier => b"<</Type/Font/Subtype/Type1/BaseFont/Courier/Encoding/WinAnsiEncoding>> BX",
        F::CourierBold => b"<</Type/Font/Subtype/Type1/BaseFont/Courier-Bold/Encoding/WinAnsiEncoding>> BX",
        F::CourierOblique => b"<</Type/Font/Subtype/Type1/BaseFont/Courier-Oblique/Encoding/WinAnsiEncoding>> BX",
        F::CourierBoldOblique => b"<</Type/Font/Subtype/Type1/BaseFont/Courier-BoldOblique/Encoding/WinAnsiEncoding>> BX",
        F::Symbol => b"<</Type/Font/Subtype/Type1/BaseFont/Symbol>> BX",
        F::ZapfDingbats => b"<</Type/Font/Subtype/Type1/BaseFont/ZapfDingbats>> BX",
    }
}

fn standard_font<'a>(cache: &hayro_font::FontCache<'a>, f: StandardFont) -> Option<hayro_font::Font<'a>> {
    let bytes = standard_font_dict_bytes(f);
    let mut ops = hayro_interpret::hayro_syntax::content::UntypedIter::new(bytes);
    let dict = match ops.next()?.operands().next()? {
        hayro_interpret::hayro_syntax::object::Object::Dict(d) => d,
        _ => return None,
    };
    cache.font(dict, &super::text::resolver(), &super::text::cmaps())
}

fn no_font(c: char) -> reader_core::Error {
    unsupported(&format!("no font on this system has {c:?} (U+{:04X}) for a text box", c as u32))
}

fn unsupported(why: &str) -> reader_core::Error {
    reader_core::Error::new(reader_core::ErrorKind::Unsupported, why)
}

fn head_len(w: f64) -> f64 {
    (w * 4.0).max(8.0)
}

/// The largest font size a measurement label uses (label_font_size clamps at 24 pt), assumed
/// when sizing an annotation's bounds without its page.
const MEASURE_BOUNDS_FONT: f64 = 24.0;

fn measure_text_width(text: &str, size: f64, font: StandardFont) -> f64 {
    text.chars()
        .map(|c| {
            let code = standard_code(font, c).unwrap_or(b'?');
            standard_width(font, code) * size / 1000.0
        })
        .sum()
}

fn measure_pill_size(lines: &[String], size: f64, font: StandardFont) -> (f64, f64) {
    let widest = lines
        .iter()
        .map(|line| {
            let estimated = line.chars().count() as f64 * size * 0.62;
            estimated.max(measure_text_width(line, size, font))
        })
        .fold(0.0, f64::max);
    let count = lines.len().max(1) as f64;
    (widest + 12.0, count * size * 1.25 + 8.0)
}

fn measure_box_center(pts: impl Iterator<Item = [f64; 2]>) -> Option<[f64; 2]> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    let mut any = false;
    for p in pts {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        any = true;
        lo = [lo[0].min(p[0]), lo[1].min(p[1])];
        hi = [hi[0].max(p[0]), hi[1].max(p[1])];
    }
    if !any || !lo[0].is_finite() || !lo[1].is_finite() || !hi[0].is_finite() || !hi[1].is_finite() {
        return None;
    }
    Some([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0])
}

fn measure_shape_center(shape: &Shape) -> Option<[f64; 2]> {
    let center = match shape {
        Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs) => {
            measure_box_center(rs.iter().flat_map(|r| [[r[0], r[1]], [r[2], r[3]]]))
        }
        Shape::Note(at) => Some([at[0] + NOTE / 2.0, at[1] + NOTE / 2.0]),
        Shape::Ink(strokes) => measure_box_center(strokes.iter().flatten().copied()),
        Shape::PressureInk(strokes) => measure_box_center(strokes.iter().flatten().map(|p| [p[0], p[1]])),
        Shape::Square(r) | Shape::Circle(r) | Shape::Caret(r) => Some([(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]),
        Shape::FreeText { rect, .. } => Some([(rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0]),
        Shape::Arrow(a, b) | Shape::Line { from: a, to: b, .. } => Some([(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]),
        Shape::Polygon(pts) => {
            if pts.len() >= 3 {
                Some(reader_core::measure::polygon_centroid(pts))
            } else {
                measure_box_center(pts.iter().copied())
            }
        }
        Shape::PolyLine(pts) => measure_box_center(pts.iter().copied()),
    };
    center.filter(|c| c[0].is_finite() && c[1].is_finite())
}

/// The point halfway along a polyline (or closed polygon) by arc length.
fn measure_arc_midpoint(pts: &[[f64; 2]], closed: bool) -> Option<[f64; 2]> {
    if pts.is_empty() || pts.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
        return None;
    }
    let mut segs = Vec::new();
    for w in pts.windows(2) {
        segs.push((w[0], w[1], reader_core::measure::segment_length(w[0], w[1])));
    }
    if closed && pts.len() >= 2 {
        let (a, b) = (pts[pts.len() - 1], pts[0]);
        segs.push((a, b, reader_core::measure::segment_length(a, b)));
    }
    let total: f64 = segs.iter().map(|(_, _, len)| *len).sum();
    if !total.is_finite() || total <= 0.0 {
        return Some(pts[0]);
    }
    let half = total / 2.0;
    let mut walked = 0.0;
    for (a, b, len) in segs {
        if walked + len >= half {
            let t = if len > 0.0 { ((half - walked) / len).clamp(0.0, 1.0) } else { 0.0 };
            return Some([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
        }
        walked += len;
    }
    pts.last().copied()
}

/// The page-space centre of a measurement's label pill (or count badge).
fn measure_label_center(shape: &Shape, kind: reader_core::measure::MeasureKind, size: f64, lines: usize) -> Option<[f64; 2]> {
    use reader_core::measure::MeasureKind;
    let above = lines.max(1) as f64 * size * 1.25 / 2.0 + 6.0;
    let center = match kind {
        MeasureKind::Length => {
            let mid = match shape.ends() {
                Some([a, b]) => [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0],
                None => measure_shape_center(shape)?,
            };
            [mid[0], mid[1] - above]
        }
        MeasureKind::Perimeter => match shape {
            Shape::PolyLine(pts) => {
                let mid = measure_arc_midpoint(pts, false)?;
                [mid[0], mid[1] - above]
            }
            Shape::Polygon(pts) => {
                let mid = measure_arc_midpoint(pts, true)?;
                [mid[0], mid[1] - above]
            }
            _ => measure_shape_center(shape)?,
        },
        MeasureKind::Area => match shape {
            Shape::Polygon(pts) if pts.len() >= 3 => {
                if pts.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                    return None;
                }
                let c = reader_core::measure::polygon_centroid(pts);
                let min_y = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
                let max_y = pts.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
                if max_y - min_y > 60.0 { [c[0], c[1] + (max_y - c[1]) * 0.28] } else { c }
            }
            _ => measure_shape_center(shape)?,
        },
        MeasureKind::Count => measure_shape_center(shape)?,
    };
    (center[0].is_finite() && center[1].is_finite()).then_some(center)
}

fn extend_measure_bounds(
    add: &mut impl FnMut([f64; 2]),
    m: &Markup,
    md: &reader_core::measure::MeasureData,
    page_scale: Option<&reader_core::measure::Scale>,
) {
    use reader_core::measure::MeasureKind;
    let size = MEASURE_BOUNDS_FONT;
    let lines = super::measure::pdf_label_lines(&m.shape, md, page_scale);
    match md.kind {
        MeasureKind::Count => {
            if let Some(c) = measure_label_center(&m.shape, md.kind, size, 1) {
                let r = size * 0.72 + 2.0;
                add([c[0] - r, c[1] - r]);
                add([c[0] + r, c[1] + r]);
            }
        }
        _ => {
            if let Some(c) = measure_label_center(&m.shape, md.kind, size, lines.len()) {
                let (w, h) = measure_pill_size(&lines, size, StandardFont::Helvetica);
                add([c[0] - w / 2.0, c[1] - h / 2.0]);
                add([c[0] + w / 2.0, c[1] + h / 2.0]);
            }
        }
    }
    if md.kind == MeasureKind::Length
        && let Some([a, b]) = m.shape.ends()
    {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        if len > 1e-6 {
            let (px, py) = (-dy / len, dx / len);
            let half = size * 0.65 / 2.0;
            for p in [a, b] {
                add([p[0] - px * half, p[1] - py * half]);
                add([p[0] + px * half, p[1] + py * half]);
            }
        }
    }
}

/// The page-space area a markup draws in.
pub fn bounds(m: &Markup) -> [f64; 4] {
    bounds_with_scale(m, None)
}

fn bounds_with_scale(m: &Markup, page_scale: Option<&reader_core::measure::Scale>) -> [f64; 4] {
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    let mut add = |p: [f64; 2]| {
        b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
    };
    let pad = match &m.shape {
        Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs) => {
            rs.iter().for_each(|r| {
                add([r[0], r[1]]);
                add([r[2], r[3]]);
            });
            1.0
        }
        Shape::Note(at) => {
            add(*at);
            add([at[0] + NOTE, at[1] + NOTE]);
            0.0
        }
        Shape::Ink(strokes) => {
            strokes.iter().flatten().for_each(|p| add(*p));
            m.width / 2.0 + 1.0
        }
        // Exactly half the line: the outline's middle is the shape (read back that way).
        Shape::Square(r) | Shape::Circle(r) | Shape::Caret(r) => {
            add([r[0], r[1]]);
            add([r[2], r[3]]);
            m.width / 2.0
        }
        Shape::Arrow(a, h) => {
            add(*a);
            add(*h);
            head_len(m.width) + m.width
        }
        Shape::Line { from, to, .. } => {
            add(*from);
            add(*to);
            head_len(m.width) + m.width
        }
        Shape::Polygon(pts) | Shape::PolyLine(pts) => {
            pts.iter().for_each(|p| add(*p));
            let closed = matches!(m.shape, Shape::Polygon(_));
            // Miter joins (0 j, PDF default miter limit 10) can extend past half the stroke width.
            let mut max_reach = m.width / 2.0;
            if pts.len() >= 3 && m.width > 0.0 {
                let n = pts.len();
                for i in 0..n {
                    if !closed && (i == 0 || i + 1 == n) {
                        continue;
                    }
                    let prev = pts[(i + n - 1) % n];
                    let curr = pts[i];
                    let next = pts[(i + 1) % n];
                    let (ax, ay) = (prev[0] - curr[0], prev[1] - curr[1]);
                    let (bx, by) = (next[0] - curr[0], next[1] - curr[1]);
                    let (la, lb) = (ax.hypot(ay), bx.hypot(by));
                    if la > 1e-6 && lb > 1e-6 {
                        let cos_t = ((ax * bx + ay * by) / (la * lb)).clamp(-1.0, 1.0);
                        let sin_half = ((1.0 - cos_t) / 2.0).max(0.0).sqrt();
                        if sin_half > 1e-6 {
                            let ratio = 1.0 / sin_half;
                            if ratio <= 10.0 {
                                max_reach = max_reach.max((m.width / 2.0) * ratio);
                            }
                        }
                    }
                }
            }
            max_reach + 1.0
        }
        Shape::PressureInk(strokes) => {
            strokes.iter().flatten().for_each(|p| add([p[0], p[1]]));
            m.width / 2.0 + 1.0
        }
        Shape::FreeText { rect, .. } => {
            add([rect[0], rect[1]]);
            add([rect[2], rect[3]]);
            0.0
        }
    };
    if let Some(md) = &m.measure {
        extend_measure_bounds(&mut add, m, md, page_scale);
    }
    [b[0] - pad, b[1] - pad, b[2] + pad, b[3] + pad]
}

fn empty(s: &Shape) -> bool {
    match s {
        Shape::Highlight(r) | Shape::Underline(r) | Shape::StrikeOut(r) | Shape::Squiggly(r) => r.is_empty(),
        Shape::Ink(s) => s.iter().all(|s| s.is_empty()),
        Shape::PressureInk(s) => s.iter().all(|s| s.is_empty()),
        Shape::FreeText { rect, size, .. } => !(rect[2] > rect[0] && rect[3] > rect[1] && *size > 0.0),
        Shape::Circle(r) | Shape::Caret(r) => !(r[2] > r[0] && r[3] > r[1]),
        Shape::Line { from, to, .. } => from[0] == to[0] && from[1] == to[1],
        Shape::Polygon(pts) => pts.len() < 3,
        Shape::PolyLine(pts) => pts.len() < 2,
        _ => false,
    }
}

/// The corners of a page-space rectangle, top-left, top-right, bottom-left, bottom-right (the
/// order writers use for QuadPoints).
fn corners(r: &[f64; 4]) -> [[f64; 2]; 4] {
    [[r[0], r[1]], [r[2], r[1]], [r[0], r[3]], [r[2], r[3]]]
}

/// What draws the markup, in user space (`u` maps page space to it), with `/G0` its opacity (and
/// its text box's font `base_font`, whose text reads upright as the page is shown).
fn appearance(
    m: &Markup,
    u: &dyn Fn([f64; 2]) -> [f64; 2],
    set: &mut Setter,
    base_font: &str,
    page_size: (f64, f64),
    page_scale: Option<&reader_core::measure::Scale>,
) -> Result<String> {
    let mut s = String::from("/G0 gs\n");
    let [r, g, b] = m.color;
    let p = |s: &mut String, q: [f64; 2], op: &str| {
        let q = u(q);
        let _ = writeln!(s, "{:.2} {:.2} {op}", q[0], q[1]);
    };
    let path = |s: &mut String, pts: &[[f64; 2]], close: bool| {
        for (i, q) in pts.iter().enumerate() {
            p(s, *q, if i == 0 { "m" } else { "l" });
        }
        if close {
            s.push_str("h\n");
        }
    };
    let count_badge_only = m.measure.as_ref().is_some_and(|md| md.kind == reader_core::measure::MeasureKind::Count);
    if !count_badge_only {
        match &m.shape {
            Shape::Highlight(rs) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} rg");
                for rect in rs {
                    let [tl, tr, bl, br] = corners(rect);
                    path(&mut s, &[tl, tr, br, bl], true);
                }
                s.push_str("f\n");
            }
            Shape::Underline(rs) | Shape::StrikeOut(rs) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG");
                for rect in rs {
                    let h = rect[3] - rect[1];
                    let y = if matches!(m.shape, Shape::Underline(_)) { rect[3] - h * 0.08 } else { (rect[1] + rect[3]) / 2.0 };
                    let _ = writeln!(s, "{:.2} w", (h / 14.0).max(0.75));
                    path(&mut s, &[[rect[0], y], [rect[2], y]], false);
                    s.push_str("S\n");
                }
            }
            Shape::Squiggly(rs) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG");
                for rect in rs {
                    let h = rect[3] - rect[1];
                    let _ = writeln!(s, "{:.2} w", (h / 14.0).max(0.75));
                    let amp = (h * 0.08).clamp(0.6, 1.5);
                    let y = rect[3] - h * 0.12;
                    let mut pts = Vec::new();
                    let mut x = rect[0];
                    let mut up = true;
                    while x < rect[2] {
                        pts.push([x, y + if up { amp } else { -amp }]);
                        x += 2.0;
                        up = !up;
                    }
                    pts.push([rect[2], y]);
                    path(&mut s, &pts, false);
                    s.push_str("S\n");
                }
            }
            Shape::Note(at) => {
                // A page with a folded corner and three lines of text.
                let [x, y] = *at;
                let n = NOTE;
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} rg 0.2 0.2 0.2 RG 0.6 w 1 j");
                path(&mut s, &[[x + 2.0, y + 1.0], [x + n - 6.0, y + 1.0], [x + n - 2.0, y + 5.0], [x + n - 2.0, y + n - 1.0], [x + 2.0, y + n - 1.0]], true);
                s.push_str("B\n");
                for k in 0..3 {
                    let ly = y + 7.0 + 3.5 * k as f64;
                    path(&mut s, &[[x + 5.0, ly], [x + n - 5.0, ly]], false);
                }
                s.push_str("S\n");
            }
            Shape::Ink(strokes) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 1 J 1 j", m.width);
                for st in strokes.iter().filter(|st| !st.is_empty()) {
                    // A single point is a dot: a zero-length round-capped segment.
                    let pts: Vec<[f64; 2]> = if st.len() == 1 { vec![st[0], st[0]] } else { st.clone() };
                    path(&mut s, &pts, false);
                }
                s.push_str("S\n");
            }
            Shape::Square(rect) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 0 j{}", m.width, dash(m));
                if let Some([fr, fg, fb]) = m.fill_color {
                    let _ = writeln!(s, "{fr:.3} {fg:.3} {fb:.3} rg");
                }
                let [tl, tr, bl, br] = corners(rect);
                path(&mut s, &[tl, tr, br, bl], true);
                s.push_str(if m.fill_color.is_some() { "B\n" } else { "S\n" });
            }
            Shape::Circle(rect) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 0 j{}", m.width, dash(m));
                if let Some([fr, fg, fb]) = m.fill_color {
                    let _ = writeln!(s, "{fr:.3} {fg:.3} {fb:.3} rg");
                }
                ellipse(&mut s, u, rect);
                s.push_str(if m.fill_color.is_some() { "B\n" } else { "S\n" });
            }
            Shape::Polygon(pts) => {
                let translucent_area = measure_area_fill(m);
                if translucent_area {
                    let _ = writeln!(s, "/G1 gs\n{r:.3} {g:.3} {b:.3} rg");
                    path(&mut s, pts, true);
                    s.push_str("f\n/G0 gs\n");
                }
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 0 j{}", m.width, dash(m));
                if let Some([fr, fg, fb]) = m.fill_color {
                    let _ = writeln!(s, "{fr:.3} {fg:.3} {fb:.3} rg");
                }
                path(&mut s, pts, true);
                if translucent_area {
                    s.push_str("S\n");
                } else {
                    s.push_str(if m.fill_color.is_some() { "B\n" } else { "S\n" });
                }
            }
            Shape::PolyLine(pts) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 0 j{}", m.width, dash(m));
                path(&mut s, pts, false);
                s.push_str("S\n");
            }
            Shape::Caret(rect) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 1 J", m.width);
                let (x0, y0, x1, y1) = (rect[0], rect[1], rect[2], rect[3]);
                let mid = (x0 + x1) / 2.0;
                path(&mut s, &[[x0, y1], [mid, y0], [x1, y1]], false);
                s.push_str("S\n");
            }
            Shape::Arrow(a, h) => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 1 J 1 j{}", m.width, dash(m));
                path(&mut s, &[*a, *h], false);
                let (dx, dy) = (a[0] - h[0], a[1] - h[1]);
                let len = (dx * dx + dy * dy).sqrt().max(1e-6);
                let (ux, uy) = (dx / len, dy / len);
                let l = head_len(m.width);
                let (c, sn) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
                let w1 = [h[0] + l * (ux * c - uy * sn), h[1] + l * (ux * sn + uy * c)];
                let w2 = [h[0] + l * (ux * c + uy * sn), h[1] + l * (-ux * sn + uy * c)];
                path(&mut s, &[w1, *h, w2], false);
                s.push_str("S\n");
            }
            Shape::Line { from, to, start_end, end_end } => {
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 1 J 1 j{}", m.width, dash(m));
                path(&mut s, &[*from, *to], false);
                s.push_str("S\n");
                let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                let len = (dx * dx + dy * dy).sqrt();
                if len > 1e-6 {
                    let dir = [dx / len, dy / len];
                    let l = head_len(m.width);
                    // Solid endings paint with the line's interior colour when it has one (/IC),
                    // else with its line colour (ISO 32000-1 12.5.6.7).
                    let [er, eg, eb] = m.fill_color.unwrap_or(m.color);
                    let _ = writeln!(s, "{er:.3} {eg:.3} {eb:.3} rg");
                    ending(&mut s, u, *from, [-dir[0], -dir[1]], *start_end, l);
                    ending(&mut s, u, *to, dir, *end_end, l);
                }
            }
            Shape::PressureInk(strokes) => {
                // Each segment its own width, round-capped so they join smoothly.
                let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG 1 J 1 j");
                for st in strokes.iter().filter(|st| !st.is_empty()) {
                    if st.len() == 1 {
                        let q = st[0];
                        let _ = writeln!(s, "{:.2} w", m.width * pressed(q[2]));
                        path(&mut s, &[[q[0], q[1]], [q[0], q[1]]], false);
                        s.push_str("S\n");
                    }
                    for seg in st.windows(2) {
                        let (a, c) = (seg[0], seg[1]);
                        let _ = writeln!(s, "{:.2} w", m.width * (pressed(a[2]) + pressed(c[2])) / 2.0);
                        path(&mut s, &[[a[0], a[1]], [c[0], c[1]]], false);
                        s.push_str("S\n");
                    }
                }
            }
            Shape::FreeText { rect, size, align, border_color, fill_color, fit, .. } => {
                let text = m.contents.as_deref().unwrap_or("");
                let size = &if *fit { fit_size(set, text, *rect, *size)? } else { *size };
                // Its background and frame first, then the words over them.
                if let Some([fr, fg, fb]) = fill_color {
                    let _ = writeln!(s, "{fr:.3} {fg:.3} {fb:.3} rg");
                    let [tl, tr, bl, br] = corners(rect);
                    path(&mut s, &[tl, tr, br, bl], true);
                    s.push_str("f\n");
                }
                if let Some([er, eg, eb]) = border_color {
                    let _ = writeln!(s, "{er:.3} {eg:.3} {eb:.3} RG 1 w");
                    let [tl, tr, bl, br] = corners(rect);
                    path(&mut s, &[tl, tr, br, bl], true);
                    s.push_str("S\n");
                }
                let avail = rect[2] - rect[0] - 2.0 * TEXT_PAD;
                let lines = wrap(set, text, *size, avail)?;
                // The text's directions in user space, from the page-space top-left.
                let base = [rect[0] + TEXT_PAD, rect[1] + TEXT_PAD + size * 0.8];
                let o = u(base);
                let x1 = u([base[0] + 1.0, base[1]]);
                let y1 = u([base[0], base[1] - 1.0]);
                let (a, bb) = (x1[0] - o[0], x1[1] - o[1]);
                let (c, d) = (y1[0] - o[0], y1[1] - o[1]);
                let _ = writeln!(s, "BT {r:.3} {g:.3} {b:.3} rg /{base_font} {size:.2} Tf {a:.4} {bb:.4} {c:.4} {d:.4} {:.2} {:.2} Tm", o[0], o[1]);
                for (i, l) in lines.iter().enumerate() {
                    let l = set.line(l).map_err(no_font)?;
                    // Aligned within the box's width: left, centred or right (/Q 0, 1, 2).
                    let w = l.width * size / 1000.0;
                    let dx = match align.unwrap_or(0) {
                        1 => ((avail - w) / 2.0).max(0.0),
                        2 => (avail - w).max(0.0),
                        _ => 0.0,
                    };
                    let y = base[1] + i as f64 * size * 1.2;
                    let o = u([base[0] + dx, y]);
                    let _ = writeln!(s, "{a:.4} {bb:.4} {c:.4} {d:.4} {:.2} {:.2} Tm", o[0], o[1]);
                    let _ = writeln!(s, "{}", set.show(&l, base_font, *size));
                }
                s.push_str("ET\n");
            }
        }
    }
    if let Some(md) = &m.measure {
        draw_measure(&mut s, m, md, u, page_size, page_scale);
    }
    Ok(s)
}

/// Whether an area measurement paints a subtle translucent interior of its own.
fn measure_area_fill(m: &Markup) -> bool {
    m.measure.as_ref().is_some_and(|md| md.kind == reader_core::measure::MeasureKind::Area) && m.fill_color.is_none()
}

/// A string as a WinAnsi hex string (`<...>`) for a standard font with WinAnsiEncoding.
fn encode_winansi_hex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2 + 2);
    out.push('<');
    for c in s.chars() {
        let code: u8 = standard_code(StandardFont::Helvetica, c).unwrap_or(b'?');
        let _ = write!(out, "{code:02X}");
    }
    out.push('>');
    out
}

/// Text set upright in displayed page space, from page-space baseline point (x, y).
fn measure_text_at(s: &mut String, u: &dyn Fn([f64; 2]) -> [f64; 2], text: &str, x: f64, y: f64, size: f64, _font: StandardFont) {
    if !x.is_finite() || !y.is_finite() || !size.is_finite() {
        return;
    }
    let o = u([x, y]);
    let x1 = u([x + 1.0, y]);
    let y1 = u([x, y - 1.0]);
    let (a, b) = (x1[0] - o[0], x1[1] - o[1]);
    let (c, d) = (y1[0] - o[0], y1[1] - o[1]);
    if ![o[0], o[1], a, b, c, d].iter().all(|v| v.is_finite()) {
        return;
    }
    let hex = encode_winansi_hex(text);
    let _ = writeln!(s, "BT /F0 {size:.2} Tf {a:.4} {b:.4} {c:.4} {d:.4} {:.2} {:.2} Tm {hex} Tj ET", o[0], o[1]);
}

fn measure_line(s: &mut String, u: &dyn Fn([f64; 2]) -> [f64; 2], a: [f64; 2], b: [f64; 2]) {
    if a.iter().chain(b.iter()).any(|v| !v.is_finite()) {
        return;
    }
    let p = u(a);
    let q = u(b);
    if ![p[0], p[1], q[0], q[1]].iter().all(|v| v.is_finite()) {
        return;
    }
    let _ = writeln!(s, "{:.2} {:.2} m {:.2} {:.2} l", p[0], p[1], q[0], q[1]);
}

fn measure_rounded_rect(s: &mut String, u: &dyn Fn([f64; 2]) -> [f64; 2], x0: f64, y0: f64, x1: f64, y1: f64, radius: f64) {
    if ![x0, y0, x1, y1, radius].iter().all(|v| v.is_finite()) {
        return;
    }
    let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    let k = 0.552_284_75 * r;
    let p = |q: [f64; 2]| u(q);
    let start = p([x0 + r, y0]);
    let _ = writeln!(s, "{:.2} {:.2} m", start[0], start[1]);
    let line = |s: &mut String, q: [f64; 2]| {
        let q = p(q);
        let _ = writeln!(s, "{:.2} {:.2} l", q[0], q[1]);
    };
    let curve = |s: &mut String, c1: [f64; 2], c2: [f64; 2], end: [f64; 2]| {
        let (c1, c2, end) = (p(c1), p(c2), p(end));
        let _ = writeln!(s, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", c1[0], c1[1], c2[0], c2[1], end[0], end[1]);
    };
    line(s, [x1 - r, y0]);
    curve(s, [x1 - r + k, y0], [x1, y0 + r - k], [x1, y0 + r]);
    line(s, [x1, y1 - r]);
    curve(s, [x1, y1 - r + k], [x1 - r + k, y1], [x1 - r, y1]);
    line(s, [x0 + r, y1]);
    curve(s, [x0 + r - k, y1], [x0, y1 - r + k], [x0, y1 - r]);
    line(s, [x0, y0 + r]);
    curve(s, [x0, y0 + r - k], [x0 + r - k, y0], [x0 + r, y0]);
    s.push_str("h\n");
}

fn draw_measure_pill(s: &mut String, m: &Markup, lines: &[String], size: f64, u: &dyn Fn([f64; 2]) -> [f64; 2], center: [f64; 2]) {
    if !center[0].is_finite() || !center[1].is_finite() || !size.is_finite() {
        return;
    }
    let [r, g, b] = m.color.map(|v| v.clamp(0.0, 1.0));
    let (w, h) = measure_pill_size(lines, size, StandardFont::Helvetica);
    let (x0, y0, x1, y1) = (center[0] - w / 2.0, center[1] - h / 2.0, center[0] + w / 2.0, center[1] + h / 2.0);
    if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return;
    }
    let _ = writeln!(s, "1 1 1 rg\n{r:.3} {g:.3} {b:.3} RG 1 w 1 J 1 j");
    measure_rounded_rect(s, u, x0, y0, x1, y1, size * 0.45);
    s.push_str("B\n");
    s.push_str("0.10 0.11 0.13 rg\n");
    let line_h = size * 1.25;
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let tw = measure_text_width(line, size, StandardFont::Helvetica);
        let bx = center[0] - tw / 2.0;
        let by = y0 + 4.0 + i as f64 * line_h + size * 0.8;
        measure_text_at(s, u, line, bx, by, size, StandardFont::Helvetica);
    }
}

fn draw_count_badge(s: &mut String, m: &Markup, md: &reader_core::measure::MeasureData, lines: &[String], size: f64, u: &dyn Fn([f64; 2]) -> [f64; 2], center: [f64; 2]) {
    if !center[0].is_finite() || !center[1].is_finite() || !size.is_finite() {
        return;
    }
    let [r, g, b] = m.color.map(|v| v.clamp(0.0, 1.0));
    let radius = size * 0.72;
    let rect = [center[0] - radius, center[1] - radius, center[0] + radius, center[1] + radius];
    let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} rg 1 1 1 RG 1.5 w");
    ellipse(s, u, &rect);
    s.push_str("B\n");
    let text = match md.count_index {
        Some(i) => i.to_string(),
        None => lines.first().cloned().unwrap_or_else(|| "1".to_string()),
    };
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum > 0.55 {
        s.push_str("0.10 0.11 0.13 rg\n");
    } else {
        s.push_str("1 1 1 rg\n");
    }
    let tw = measure_text_width(&text, size, StandardFont::HelveticaBold);
    measure_text_at(s, u, &text, center[0] - tw / 2.0, center[1] + size * 0.36, size, StandardFont::HelveticaBold);
}

fn draw_measure(
    s: &mut String,
    m: &Markup,
    md: &reader_core::measure::MeasureData,
    u: &dyn Fn([f64; 2]) -> [f64; 2],
    page_size: (f64, f64),
    page_scale: Option<&reader_core::measure::Scale>,
) {
    use reader_core::measure::MeasureKind;
    let size = reader_core::measure::label_font_size(page_size.0, page_size.1);
    let [r, g, b] = m.color.map(|v| v.clamp(0.0, 1.0));
    let lines = super::measure::pdf_label_lines(&m.shape, md, page_scale);
    s.push_str("q\n");
    if md.kind == MeasureKind::Length
        && let Some([p0, p1]) = m.shape.ends()
    {
        let (dx, dy) = (p1[0] - p0[0], p1[1] - p0[1]);
        let len = dx.hypot(dy);
        if len > 1e-6 {
            let (px, py) = (-dy / len, dx / len);
            let half = size * 0.65 / 2.0;
            let _ = writeln!(s, "{r:.3} {g:.3} {b:.3} RG {:.2} w 0 J", m.width.max(1.0));
            measure_line(s, u, [p0[0] - px * half, p0[1] - py * half], [p0[0] + px * half, p0[1] + py * half]);
            measure_line(s, u, [p1[0] - px * half, p1[1] - py * half], [p1[0] + px * half, p1[1] + py * half]);
            s.push_str("S\n");
        }
    }
    if let Some(center) = measure_label_center(&m.shape, md.kind, size, lines.len()).filter(|c| c[0].is_finite() && c[1].is_finite()) {
        if md.kind == MeasureKind::Count {
            draw_count_badge(s, m, md, &lines, size, u, center);
        } else {
            draw_measure_pill(s, m, &lines, size, u, center);
        }
    }
    s.push_str("Q\n");
}

/// A text box's default appearance: its font, `size` and colour.
fn free_text_da(font: &Option<FontSpec>, size: f64, color: [f64; 3]) -> Obj {
    let [r, g, b] = color.map(|c| c.clamp(0.0, 1.0));
    let name = match font {
        Some(FontSpec::Standard(f)) => standard_resource(*f),
        _ => "Helv",
    };
    Obj::Str(format!("/{name} {size:.2} Tf {r:.3} {g:.3} {b:.3} rg").into_bytes())
}

/// A dash pattern for a stroke's width line (`/BS /D`'s numbers), empty when solid.
fn dash(m: &Markup) -> String {
    // A dash array's numbers are positive: `[0 0] 0 d` is invalid.
    let d: Vec<String> = m.dash.iter().filter(|v| v.is_finite() && **v > 0.0).map(|v| format!("{:.2}", v.min(240.0))).collect();
    if d.is_empty() { String::new() } else { format!(" [{}] 0 d", d.join(" ")) }
}

/// An ellipse inscribed in `r` (page space), in user space as `u` maps it.
fn ellipse(s: &mut String, u: &dyn Fn([f64; 2]) -> [f64; 2], r: &[f64; 4]) {
    let (cx, cy) = ((r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0);
    let (rx, ry) = ((r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0);
    let k = 0.552_284_75;
    let p = |q: [f64; 2]| u(q);
    let start = p([cx + rx, cy]);
    let _ = writeln!(s, "{:.2} {:.2} m", start[0], start[1]);
    let mut seg = |c1: [f64; 2], c2: [f64; 2], end: [f64; 2]| {
        let (c1, c2, end) = (p(c1), p(c2), p(end));
        let _ = writeln!(s, "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} c", c1[0], c1[1], c2[0], c2[1], end[0], end[1]);
    };
    seg([cx + rx, cy + ry * k], [cx + rx * k, cy + ry], [cx, cy + ry]);
    seg([cx - rx * k, cy + ry], [cx - rx, cy + ry * k], [cx - rx, cy]);
    seg([cx - rx, cy - ry * k], [cx - rx * k, cy - ry], [cx, cy - ry]);
    seg([cx + rx * k, cy - ry], [cx + rx, cy - ry * k], [cx + rx, cy]);
    s.push_str("h\n");
}

/// A line's ending at `at`, pointing `dir` (a unit vector away from the line).
fn ending(s: &mut String, u: &dyn Fn([f64; 2]) -> [f64; 2], at: [f64; 2], dir: [f64; 2], e: LineEnding, len: f64) {
    if e == LineEnding::None {
        return;
    }
    let (dx, dy) = (dir[0], dir[1]);
    let (px, py) = (-dy, dx);
    let at_ = |a: f64, p: f64| [at[0] + dx * a + px * p, at[1] + dy * a + py * p];
    let mut line = |pts: &[[f64; 2]], close: bool, paint: &str| {
        for (i, q) in pts.iter().enumerate() {
            let q = u(*q);
            let _ = writeln!(s, "{:.2} {:.2} {}", q[0], q[1], if i == 0 { "m" } else { "l" });
        }
        if close {
            s.push_str("h\n");
        }
        s.push_str(paint);
        s.push('\n');
    };
    match e {
        LineEnding::OpenArrow => {
            line(&[at, at_(-len, len * 0.45)], false, "S");
            line(&[at, at_(-len, -len * 0.45)], false, "S");
        }
        LineEnding::ClosedArrow => line(&[at, at_(-len, len * 0.45), at_(-len, -len * 0.45)], true, "f"),
        LineEnding::Square => line(&[at_(len * 0.35, len * 0.35), at_(len * 0.35, -len * 0.35), at_(-len * 0.35, -len * 0.35), at_(-len * 0.35, len * 0.35)], true, "f"),
        LineEnding::Diamond => line(&[at_(len * 0.4, 0.0), at_(0.0, len * 0.4), at_(-len * 0.7, 0.0), at_(0.0, -len * 0.4)], true, "f"),
        LineEnding::Circle => {
            let r = len * 0.35;
            let b = [at[0] - r, at[1] - r, at[0] + r, at[1] + r];
            ellipse(s, u, &b);
            s.push_str("f\n");
        }
        LineEnding::Butt => line(&[at_(0.0, len * 0.4), at_(0.0, -len * 0.4)], false, "S"),
        LineEnding::Slash => line(&[at_(len * 0.3, len * 0.3), at_(-len * 0.3, -len * 0.3)], false, "S"),
        LineEnding::None => {}
    }
}

fn color_key(d: &EditDoc, a: &Dict, key: &[u8]) -> Option<[f64; 3]> {
    let v: Vec<f64> = d.dget(a, key)?.as_array()?.iter().filter_map(|x| d.resolve(x).as_f64()).collect();
    match v.as_slice() {
        [g] => Some([*g; 3]),
        [r, g, b] => Some([*r, *g, *b]),
        [c, m, y, k] => Some([(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)]),
        _ => None,
    }
}

fn color_of(d: &EditDoc, a: &Dict) -> Option<[f64; 3]> {
    color_key(d, a, b"C")
}

/// A text box's frame colour: ours (the standard ones have no `/C` of their own for a frame,
/// whose `/C` is the background).
const BORDER_COLOR: &[u8] = b"ReaderBorderColor";
/// A text box set to fit its rectangle: the size it was given, the most its text is set at.
const FIT_SIZE: &[u8] = b"ReaderFitSize";
// /DA names the fallback for an embedded face. Keep its family for the next edit.
const FONT_FAMILY: &[u8] = b"ReaderFontFamily";

fn numbers(d: &EditDoc, o: &Obj) -> Vec<f64> {
    d.resolve(o).as_array().map(|a| a.iter().filter_map(|x| d.resolve(x).as_f64()).collect()).unwrap_or_default()
}

/// The markup an annotation dictionary describes on `page`, when it is one the editor makes.
pub(crate) fn markup_of_annot(d: &EditDoc, page: Ref, a: &Dict) -> Option<Markup> {
    let g = PageGeom::of(d, page);
    markup_of(d, &g, a)
}

/// The markup an annotation is, for the kinds the editor makes.
fn markup_of(d: &EditDoc, g: &PageGeom, a: &Dict) -> Option<Markup> {
    let t = g.to_page();
    let pg = |x: f64, y: f64| {
        let q = t * Point::new(x, y);
        [q.x, q.y]
    };
    let quads = || -> Option<Vec<[f64; 4]>> {
        numbers(d, a.get(b"QuadPoints").unwrap_or(&Obj::Null))
            .as_chunks::<8>()
            .0
            .iter()
            .map(|c| {
                let ps = [pg(c[0], c[1]), pg(c[2], c[3]), pg(c[4], c[5]), pg(c[6], c[7])];
                if ps.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                    return None;
                }
                let xs = ps.map(|p| p[0]);
                let ys = ps.map(|p| p[1]);
                Some([xs.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max), ys.into_iter().fold(f64::NEG_INFINITY, f64::max)])
            })
            .collect()
    };
    let width = d.dget(a, b"BS").and_then(|bs| bs.as_dict().and_then(|b| d.dget(b, b"W")).and_then(|w| w.as_f64())).unwrap_or(1.0);
    let rect = rect_of(d, a.get(b"Rect")?).filter(|r| r.iter().all(|v| v.is_finite())).map(|r| g_rect(g, r)).filter(|r| r.iter().all(|v| v.is_finite()))?;
    let it = d.dget(a, b"IT").and_then(|o| o.as_name().map(|n| n.to_vec()));
    let line_dimension = it.as_deref().is_some_and(|n| {
        n == b"LineDimension" || n == b"PolyLineDimension" || n == b"PolygonDimension" || n == b"CountDimension"
    }) || d.dget(a, b"ReaderMeasure").is_some();
    let shape = match a.name(b"Subtype")? {
        b"Highlight" => Shape::Highlight(quads()?),
        b"Underline" => Shape::Underline(quads()?),
        b"StrikeOut" => Shape::StrikeOut(quads()?),
        b"Squiggly" => Shape::Squiggly(quads()?),
        b"Text" => Shape::Note([rect[0], rect[1]]),
        b"Ink" => {
            let strokes: Vec<Vec<[f64; 2]>> = d.dget(a, b"InkList")?
                .as_array()?
                .iter()
                .map(|st| {
                    numbers(d, st)
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| (c[0].is_finite() && c[1].is_finite()).then(|| pg(c[0], c[1])))
                        .collect::<Option<Vec<_>>>()
                })
                .collect::<Option<Vec<_>>>()?;
            // Pressures written beside the strokes (`PRESSURE`), when they still match them.
            let pressures: Vec<Vec<f64>> = d.dget(a, PRESSURE).and_then(|p| p.as_array().cloned()).map(|p| p.iter().map(|st| numbers(d, st)).collect()).unwrap_or_default();
            if pressures.len() == strokes.len()
                && strokes.iter().zip(&pressures).all(|(s, p)| s.len() == p.len())
                && pressures.iter().flatten().all(|w| w.is_finite())
            {
                Shape::PressureInk(strokes.iter().zip(&pressures).map(|(s, p)| s.iter().zip(p).map(|(q, w)| [q[0], q[1], *w]).collect()).collect())
            } else {
                Shape::Ink(strokes)
            }
        }
        b"FreeText" => {
            let da = match d.dget(a, b"DA") {
                Some(Obj::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
                _ => String::new(),
            };
            // Only text boxes made here (named by `stamp`, plain text in one of the fonts a text
            // box can name): another writer's (rich text, its own fonts) would lose what it has if
            // drawn again.
            let ours = matches!(d.dget(a, b"NM"), Some(Obj::Str(n)) if decode_text(&n).starts_with("reader-"));
            if !ours || a.get(b"RC").is_some() {
                return None;
            }
            let words: Vec<&str> = da.split_whitespace().collect();
            let fit = d.dget(a, FIT_SIZE).and_then(|s| s.as_f64()).filter(|s| s.is_finite() && *s > 0.0);
            let size = fit.or_else(|| words.windows(2).find(|w| w[1] == "Tf").and_then(|w| w[0].parse::<f64>().ok()).filter(|s| s.is_finite() && *s > 0.0)).unwrap_or(12.0);
            let align = d.dget(a, b"Q").and_then(|q| q.as_f64()).map(|q| q.clamp(0.0, 2.0) as u8);
            // A family that isn't installed here (another computer's, or the browser build) can't
            // be set again: the box goes on in its `/DA` font, as it would in any other reader.
            let family = match d.dget(a, FONT_FAMILY) {
                Some(Obj::Str(s)) => Some(FontSpec::System(decode_text(&s))).filter(|f| matches!(f, FontSpec::System(n) if !n.trim().is_empty()) && text_box_font_available(f)),
                _ => None,
            };
            let font = family.or_else(|| normalize_text_box_font(words.first().and_then(|w| w.strip_prefix('/')).and_then(standard_by_resource).map(FontSpec::Standard)));
            Shape::FreeText { rect, size, align, border_color: color_key(d, a, BORDER_COLOR), fill_color: color_key(d, a, b"C"), font, fit: fit.is_some() }
        }
        b"Square" => {
            let h = width / 2.0;
            Shape::Square([rect[0] + h, rect[1] + h, rect[2] - h, rect[3] - h])
        }
        b"Circle" => {
            let h = width / 2.0;
            Shape::Circle([rect[0] + h, rect[1] + h, rect[2] - h, rect[3] - h])
        }
        b"Caret" => Shape::Caret(rect),
        b"Polygon" | b"PolyLine" => {
            let pts: Vec<[f64; 2]> = d.dget(a, b"Vertices")?
                .as_array()?
                .iter()
                .map(|o| d.resolve(o))
                .collect::<Vec<Obj>>()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| match (c[0].as_f64(), c[1].as_f64()) {
                    (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some(pg(x, y)),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            if a.name(b"Subtype") == Some(b"Polygon") { Shape::Polygon(pts) } else { Shape::PolyLine(pts) }
        }
        b"Line" => {
            let ends = d.dget(a, b"LE").and_then(|le| le.as_array().cloned()).unwrap_or_default();
            let end = |i: usize| ends.get(i).and_then(|e| d.resolve(e).as_name().map(|n| String::from_utf8_lossy(n).into_owned())).as_deref().and_then(LineEnding::parse).unwrap_or(LineEnding::None);
            let (s, e) = (end(0), end(1));
            let l = numbers(d, a.get(b"L")?);
            if l.len() < 4 || l[..4].iter().any(|v| !v.is_finite()) {
                return None;
            }
            if s == LineEnding::None && e == LineEnding::OpenArrow && !line_dimension {
                Shape::Arrow(pg(l[0], l[1]), pg(l[2], l[3]))
            } else {
                Shape::Line { from: pg(l[0], l[1]), to: pg(l[2], l[3]), start_end: s, end_end: e }
            }
        }
        _ => return None,
    };
    if !shape_is_finite(&shape) {
        return None;
    }
    let text_mark = matches!(shape, Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Squiggly(_));
    let opacity = d.dget(a, b"CA").and_then(|o| o.as_f64()).unwrap_or(1.0);
    let contents = match d.dget(a, b"Contents") {
        Some(Obj::Str(s)) => Some(decode_text(&s)).filter(|s| !s.is_empty()),
        _ => None,
    };
    let default = if text_mark { [1.0, 0.85, 0.0] } else { [0.0; 3] };
    // A text box's colour is its text's (`/DA`'s `rg`); `/C` would be its background.
    let color = if matches!(shape, Shape::FreeText { .. }) { da_color(d, a) } else { color_of(d, a) };
    let fill_color = match &shape {
        Shape::FreeText { fill_color, .. } => *fill_color,
        _ => color_key(d, a, b"IC"),
    };
    let dash = d.dget(a, b"BS").and_then(|bs| bs.as_dict().and_then(|b| d.dget(b, b"D"))).map(|o| numbers(d, &o)).unwrap_or_default();
    let string = |key: &[u8]| match d.dget(a, key) {
        Some(Obj::Str(s)) => Some(decode_text(&s)).filter(|s| !s.is_empty()),
        _ => None,
    };
    let measure = measure_of(d, a, &shape, it.as_deref());
    Some(Markup {
        shape,
        color: color.unwrap_or(default),
        opacity,
        width,
        contents,
        fill_color,
        dash,
        author: string(b"T"),
        subject: string(b"Subj"),
        in_reply_to: a.get(b"IRT").and_then(|o| o.as_ref()),
        flags: d.dget(a, b"F").and_then(|o| o.as_f64()).map(|f| f as u32),
        ocg: d.dget(a, b"OC").and_then(|o| o.as_ref()),
        open: d.dget(a, b"Open").is_some_and(|o| matches!(d.resolve(&o), Obj::Bool(true))),
        insert_at: None,
        measure,
        status: super::measure::status_of(d, a),
    })
}

/// Whether every coordinate a shape holds is finite.
fn shape_is_finite(shape: &Shape) -> bool {
    let pt = |p: &[f64; 2]| p[0].is_finite() && p[1].is_finite();
    let rect = |r: &[f64; 4]| r.iter().all(|v| v.is_finite());
    match shape {
        Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs) => rs.iter().all(rect),
        Shape::Note(at) => pt(at),
        Shape::Ink(st) => st.iter().flatten().all(pt),
        Shape::Square(r) | Shape::Circle(r) | Shape::Caret(r) => rect(r),
        Shape::Arrow(a, b) => pt(a) && pt(b),
        Shape::Line { from, to, .. } => pt(from) && pt(to),
        Shape::Polygon(pts) | Shape::PolyLine(pts) => pts.iter().all(pt),
        Shape::PressureInk(st) => st.iter().flatten().all(|p| p[0].is_finite() && p[1].is_finite() && p[2].is_finite()),
        Shape::FreeText { rect: r, size, .. } => rect(r) && size.is_finite(),
    }
}

/// The text of a name or string value, for the measurement keys that accept either.
fn measure_text(d: &EditDoc, o: &Obj) -> Option<String> {
    match d.resolve(o) {
        Obj::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
        Obj::Str(s) => Some(decode_text(&s)),
        _ => None,
    }
}

fn measure_kind_for_shape(shape: &Shape) -> Option<reader_core::measure::MeasureKind> {
    use reader_core::measure::MeasureKind;
    match shape {
        Shape::Line { .. } | Shape::Arrow(..) => Some(MeasureKind::Length),
        Shape::PolyLine(_) => Some(MeasureKind::Perimeter),
        Shape::Polygon(_) => Some(MeasureKind::Area),
        Shape::Square(_) | Shape::Circle(_) | Shape::Note(_) | Shape::Caret(_) => Some(MeasureKind::Count),
        _ => None,
    }
}

/// The measurement an annotation carries: our ReaderMeasure dict, else an ISO Measure
/// dictionary on a dimension annotation.
fn measure_of(d: &EditDoc, a: &Dict, shape: &Shape, it: Option<&[u8]>) -> Option<reader_core::measure::MeasureData> {
    use reader_core::measure::MeasureKind;
    let rm = d.dget(a, b"ReaderMeasure").and_then(|o| o.as_dict().cloned());
    let mdict = d.dget(a, b"Measure").and_then(|o| o.as_dict().cloned());
    let it_kind = match it {
        Some(n) if n == b"LineDimension" => Some(MeasureKind::Length),
        Some(n) if n == b"PolyLineDimension" => Some(MeasureKind::Perimeter),
        Some(n) if n == b"PolygonDimension" => Some(MeasureKind::Area),
        Some(n) if n == b"CountDimension" => Some(MeasureKind::Count),
        _ => None,
    };
    if rm.is_none() && !(mdict.is_some() && it_kind.is_some()) {
        return None;
    }
    let scale = mdict.as_ref().and_then(|m| super::measure::parse_measure_dict(d, m));
    let field = |key: &[u8]| rm.as_ref().and_then(|r| d.dget(r, key));
    let kind = field(b"Kind")
        .and_then(|o| measure_text(d, &o))
        .and_then(|s| MeasureKind::parse(&s))
        .or(it_kind)
        .or_else(|| measure_kind_for_shape(shape))?;
    let unit = field(b"Unit")
        .and_then(|o| measure_text(d, &o))
        .and_then(|s| reader_core::measure::Unit::parse(&s))
        .or_else(|| scale.as_ref().map(|s| s.unit))
        .unwrap_or_default();
    let depth = {
        let raw = field(b"Depth").and_then(|o| d.resolve(&o).as_f64()).filter(|v| v.is_finite());
        let exact = field(b"DepthExact").and_then(|o| match d.resolve(&o) {
            Obj::Str(s) => decode_text(&s).parse::<f64>().ok(),
            _ => None,
        }).filter(|v| v.is_finite());
        match (raw, exact) {
            (Some(r), Some(e)) if (e - r).abs() <= 1e-5 * r.abs().max(1.0) => Some(e),
            (Some(r), _) => Some(r),
            (None, e) => e,
        }
    };
    let label = field(b"Label").and_then(|o| match d.resolve(&o) {
        Obj::Str(s) => Some(decode_text(&s)),
        _ => None,
    });
    let count_index = field(b"CountIndex")
        .and_then(|o| d.resolve(&o).as_f64())
        .filter(|v| v.is_finite() && (0.0..=u32::MAX as f64).contains(v))
        .map(|v| v as u32);
    Some(reader_core::measure::MeasureData { kind, scale, unit, depth, label, count_index })
}

/// The key ink's pressures are kept under, beside its `/InkList` (stroke by stroke, 0..1 a point).
const PRESSURE: &[u8] = b"ReaderPressure";

/// The text colour of a text box's default appearance (`r g b rg` in `/DA`).
fn da_color(d: &EditDoc, a: &Dict) -> Option<[f64; 3]> {
    let Some(Obj::Str(s)) = d.dget(a, b"DA") else { return None };
    let s = String::from_utf8_lossy(&s).into_owned();
    let w: Vec<&str> = s.split_whitespace().collect();
    let i = w.iter().position(|x| *x == "rg")?;
    (i >= 3).then(|| [w[i - 3], w[i - 2], w[i - 1]].map(|x| x.parse::<f64>().unwrap_or(0.0)))
}

/// A user-space rectangle in page space.
pub(crate) fn page_rect(g: &PageGeom, r: [f64; 4]) -> [f64; 4] {
    g_rect(g, r)
}

fn g_rect(g: &PageGeom, r: [f64; 4]) -> [f64; 4] {
    let t: Affine = g.to_page();
    let ps = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])].map(|(x, y)| t * Point::new(x, y));
    let xs = ps.map(|p| p.x);
    let ys = ps.map(|p| p.y);
    [xs.into_iter().fold(f64::INFINITY, f64::min), ys.into_iter().fold(f64::INFINITY, f64::min), xs.into_iter().fold(f64::NEG_INFINITY, f64::max), ys.into_iter().fold(f64::NEG_INFINITY, f64::max)]
}

/// The page's annotation list, and the array object holding it when it is one.
fn annots(d: &EditDoc, page: Ref) -> (Option<Ref>, Vec<Obj>) {
    let Some(pd) = d.get_dict(page) else { return (None, vec![]) };
    match pd.get(b"Annots") {
        Some(Obj::Ref(r)) => {
            let mut cur = *r;
            for _ in 0..32 {
                match d.get(cur) {
                    Some(Obj::Ref(next)) if next != cur => cur = next,
                    Some(Obj::Array(a)) => return (Some(cur), a),
                    _ => return (Some(cur), vec![]),
                }
            }
            (Some(cur), vec![])
        }
        Some(Obj::Array(a)) => (None, a.clone()),
        _ => (None, vec![]),
    }
}

fn set_annots(d: &mut EditDoc, page: Ref, holder: Option<Ref>, list: Vec<Obj>) -> Result<()> {
    match holder {
        Some(r) => d.set(r, Obj::Array(list)),
        None => {
            let mut pd = d.get_dict(page).ok_or_else(|| invalid("page object missing"))?;
            if list.is_empty() {
                pd.remove(b"Annots");
            } else {
                pd.set("Annots", Obj::Array(list));
            }
            d.set(page, Obj::Dict(pd));
        }
    }
    Ok(())
}

/// An annotation on a page, including direct dictionaries written inline in `/Annots` (which
/// have no object reference of their own).
#[derive(Clone, Debug)]
pub struct ListedAnnot {
    pub annot: Option<Ref>,
    pub subtype: String,
    /// Its rectangle, in page space.
    pub rect: [f64; 4],
    /// What it is, for the kinds the editor makes.
    pub markup: Option<Markup>,
}

/// Every annotation on `page` except popups and media, including direct dictionaries written
/// inline in `/Annots`.
pub fn list_all(d: &EditDoc, page: usize) -> Result<Vec<ListedAnnot>> {
    let pr = d.page(page)?;
    let g = PageGeom::of(d, pr);
    let mut out = Vec::new();
    for o in annots(d, pr).1 {
        let (annot, a) = match o {
            Obj::Ref(r) => match d.get_dict(r) {
                Some(a) => (Some(r), a),
                None => continue,
            },
            Obj::Dict(a) => (None, a),
            _ => continue,
        };
        let Some((st, rect)) = shown(d, &a) else { continue };
        out.push(ListedAnnot { annot, subtype: st, rect: g_rect(&g, rect), markup: markup_of(d, &g, &a) });
    }
    Ok(out)
}

/// The page's annotations (those that are objects of their own; popups left out).
pub fn list(d: &EditDoc, page: usize) -> Result<Vec<PageAnnot>> {
    Ok(list_all(d, page)?
        .into_iter()
        .filter_map(|a| a.annot.map(|annot| PageAnnot { annot, subtype: a.subtype, rect: a.rect, markup: a.markup }))
        .collect())
}

/// An annotation `list` gives: its subtype and rectangle (none for a popup, media, or one without
/// a rectangle).
fn shown(d: &EditDoc, a: &Dict) -> Option<(String, [f64; 4])> {
    let st = a.name(b"Subtype").map(|n| String::from_utf8_lossy(n).into_owned()).unwrap_or_default();
    // Media has its own surface: a poster must never be offered as editable markup.
    if st == "Popup" || reader_core::media::is_media_subtype(&st) {
        return None;
    }
    let rect = a.get(b"Rect").and_then(|x| rect_of(d, x))?;
    Some((st, rect))
}

/// The objects page `page`'s `/Annots` names, in its order, none of them read: what tells the
/// annotations an operation added from those before it (a page of hundreds of ink strokes is read
/// in milliseconds; this, in microseconds).
pub fn refs(d: &EditDoc, page: usize) -> Vec<Ref> {
    d.page(page).map(|pr| annots(d, pr).1.into_iter().filter_map(|o| if let Obj::Ref(r) = o { Some(r) } else { None }).collect()).unwrap_or_default()
}

/// Whether `list` gives annotation `r`.
pub fn listed(d: &EditDoc, r: Ref) -> bool {
    d.get_dict(r).is_some_and(|a| shown(d, &a).is_some())
}

/// The annotation at place `index` of page `page`'s `/Annots`: the one a shown document's
/// `reader_core::outline::PageAnnot` with that index is (the shown document is this one's list
/// written out, in its order, where new objects take other numbers).
pub fn at(d: &EditDoc, page: usize, index: usize) -> Option<Ref> {
    match annots(d, d.page(page).ok()?).1.get(index)? {
        Obj::Ref(r) => Some(*r),
        _ => None,
    }
}

/// Where annotation `annot` is in page `page`'s `/Annots` (`at`'s `index`).
pub fn place(d: &EditDoc, page: usize, annot: Ref) -> Option<usize> {
    annots(d, d.page(page).ok()?).1.iter().position(|o| matches!(o, Obj::Ref(r) if *r == annot))
}

/// The annotation under page point `pt` of page `page`, topmost first: a text mark by its lines,
/// anything else by its rectangle, with a little slack (the desktop's and the mobile apps' pick).
/// A reply (`/IRT`) isn't on the page: it's read with what it answers.
pub fn pick(d: &EditDoc, page: usize, pt: [f64; 2]) -> Option<Ref> {
    let inside = |r: &[f64; 4], pad: f64| pt[0] >= r[0] - pad && pt[0] <= r[2] + pad && pt[1] >= r[1] - pad && pt[1] <= r[3] + pad;
    list(d, page).ok()?.into_iter().rev().filter(|a| d.get_dict(a.annot).is_none_or(|x| x.get(b"IRT").is_none())).find(|a| match &a.markup {
        Some(Markup { shape: Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs), .. }) => rs.iter().any(|r| inside(r, 1.0)),
        _ => inside(&a.rect, 2.0),
    }).map(|a| a.annot)
}

/// The annotation dictionary for `m` on page `page` (starting from `base`, so an edit keeps the
/// author, name, popup and the rest), and its appearance stream.
fn build(d: &mut EditDoc, page: Ref, page_idx: usize, m: &Markup, mut base: Dict, date: &str) -> Result<(Dict, Obj)> {
    if empty(&m.shape) {
        return Err(invalid("nothing to mark"));
    }
    let date = pdf_date(date);
    let page_scale = if m.measure.is_some() { super::measure::page_scale(d, page_idx) } else { None };
    let page_scale = page_scale.as_ref();
    let g = PageGeom::of(d, page);
    let inv = g.to_page().inverse();
    let u = |p: [f64; 2]| {
        let q = inv * Point::new(p[0], p[1]);
        [q.x, q.y]
    };
    let rect = g.user_rect(bounds_with_scale(m, page_scale));
    // A note keeps the icon it was given (another app's Comment, Key, Help …).
    let icon = base.get(b"Name").cloned().filter(|_| matches!(m.shape, Shape::Note(_)));
    // Without a measurement of ours, an existing intent (/IT) stays: another app's free text or
    // stamp may use it.
    let kept_it = if m.measure.is_none() { base.get(b"IT").cloned() } else { None };
    for k in [b"QuadPoints".as_slice(), b"InkList", b"L", b"LE", b"Vertices", b"AP", b"Name", b"Open", b"BS", b"RD", b"IC", b"AS", b"Border", b"DA", b"Q", b"IT", b"Measure", b"ReaderMeasure", b"Cap", BORDER_COLOR, PRESSURE, FIT_SIZE, FONT_FAMILY] {
        base.remove(k);
    }
    if let Some(it) = kept_it {
        base.set("IT", it);
    }
    base.set("Type", Obj::name(b"Annot"));
    base.set("Subtype", Obj::name(subtype(&m.shape)));
    base.set("Rect", rect_obj(rect));
    base.set("C", Obj::Array(m.color.iter().map(|c| real(c.clamp(0.0, 1.0))).collect()));
    base.set("CA", real(m.opacity.clamp(0.0, 1.0)));
    // An edit keeps the flags the annotation has unless the markup names them: a locked or
    // no-print annotation must not become printable because its colour changed, and one without
    // an /F doesn't gain the print bit. New ones get it in `add`.
    if let Some(f) = m.flags {
        base.set("F", Obj::Int(i64::from(f)));
    }
    base.set("P", page);
    base.set("M", Obj::Str(date.as_bytes().to_vec()));
    if matches!(m.shape, Shape::Note(_)) {
        base.set("Open", Obj::Bool(m.open));
    }
    match &m.contents {
        Some(c) if !c.is_empty() => base.set("Contents", Obj::Str(encode_text(c))),
        _ => {
            base.remove(b"Contents");
        }
    }
    if let Some(t) = &m.author {
        base.set("T", Obj::Str(encode_text(t)));
    }
    if let Some(s) = &m.subject {
        base.set("Subj", Obj::Str(encode_text(s)));
    }
    if let Some(r) = m.in_reply_to {
        base.set("IRT", Obj::Ref(r));
        base.set("RT", Obj::name(b"R"));
    }
    if let Some(r) = m.ocg {
        base.set("OC", Obj::Ref(r));
    }
    super::measure::write_status(&mut base, m.status);
    if let Some(md) = &m.measure {
        let it: &[u8] = match md.kind {
            reader_core::measure::MeasureKind::Length => b"LineDimension",
            reader_core::measure::MeasureKind::Perimeter => b"PolyLineDimension",
            reader_core::measure::MeasureKind::Area => b"PolygonDimension",
            reader_core::measure::MeasureKind::Count => b"CountDimension",
        };
        base.set("IT", Obj::name(it));
        if md.kind == reader_core::measure::MeasureKind::Length {
            base.set("Cap", Obj::Bool(true));
        }
        if let Some(sc) = md.scale.as_ref().filter(|s| s.is_valid()) {
            base.set("Measure", Obj::Dict(super::measure::measure_dict(sc, md.depth, md.unit)));
        }
        let mut rm = Dict::new();
        rm.set("Kind", Obj::name(md.kind.as_str().as_bytes()));
        rm.set("Unit", Obj::name(md.unit.as_str().as_bytes()));
        if let Some(depth) = md.depth.filter(|v| v.is_finite()) {
            // Keep full precision across unit conversions (e.g. pt/mm <-> m) instead of `real()`'s
            // 3-decimal rounding; DepthExact preserves the shortest IEEE-754 value past 6 decimals.
            rm.set("Depth", Obj::Real(depth));
            rm.set("DepthExact", Obj::Str(depth.to_string().into_bytes()));
        }
        if let Some(label) = &md.label {
            rm.set("Label", Obj::Str(encode_text(label)));
        }
        if let Some(i) = md.count_index {
            rm.set("CountIndex", Obj::Int(i64::from(i)));
        }
        base.set("ReaderMeasure", Obj::Dict(rm));
    }
    let mut bs = Dict::new();
    bs.set("W", real(m.width));
    let dashes: Vec<f64> = m.dash.iter().copied().filter(|d| d.is_finite() && *d > 0.0).map(|d| d.min(240.0)).collect();
    if !dashes.is_empty() {
        bs.set("S", Obj::name(b"D"));
        bs.set("D", Obj::Array(dashes.iter().map(|d| real(*d)).collect()));
    } else {
        bs.set("S", Obj::name(b"S"));
    }
    let fill = |base: &mut Dict| match m.fill_color {
        Some(c) => base.set("IC", Obj::Array(c.iter().map(|v| real(v.clamp(0.0, 1.0))).collect())),
        None => {
            base.remove(b"IC");
        }
    };
    match &m.shape {
        Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs) => {
            let q: Vec<Obj> = rs.iter().flat_map(|r| corners(r).into_iter().flat_map(&u).map(real).collect::<Vec<_>>()).collect();
            base.set("QuadPoints", Obj::Array(q));
        }
        Shape::Note(_) => base.set("Name", icon.unwrap_or_else(|| Obj::name(b"Note"))),
        Shape::Ink(strokes) => {
            base.set("InkList", Obj::Array(strokes.iter().map(|st| Obj::Array(st.iter().flat_map(|p| u(*p)).map(real).collect())).collect()));
            base.set("BS", Obj::Dict(bs));
        }
        Shape::Square(_) | Shape::Circle(_) | Shape::Caret(_) => {
            fill(&mut base);
            base.set("BS", Obj::Dict(bs));
        }
        Shape::Arrow(a, h) => {
            base.set("L", Obj::Array(u(*a).into_iter().chain(u(*h)).map(real).collect()));
            base.set("LE", Obj::Array(vec![Obj::name(b"None"), Obj::name(b"OpenArrow")]));
            fill(&mut base);
            base.set("BS", Obj::Dict(bs));
        }
        Shape::Line { from, to, start_end, end_end } => {
            base.set("L", Obj::Array(u(*from).into_iter().chain(u(*to)).map(real).collect()));
            base.set("LE", Obj::Array(vec![Obj::name(start_end.name()), Obj::name(end_end.name())]));
            fill(&mut base);
            base.set("BS", Obj::Dict(bs));
        }
        Shape::Polygon(pts) | Shape::PolyLine(pts) => {
            base.set("Vertices", Obj::Array(pts.iter().flat_map(|p| u(*p)).map(real).collect()));
            fill(&mut base);
            base.set("BS", Obj::Dict(bs));
        }
        Shape::PressureInk(strokes) => {
            base.set("InkList", Obj::Array(strokes.iter().map(|st| Obj::Array(st.iter().flat_map(|p| u([p[0], p[1]])).map(real).collect())).collect()));
            base.set(PRESSURE, Obj::Array(strokes.iter().map(|st| Obj::Array(st.iter().map(|p| real(pressed(p[2]))).collect())).collect()));
            base.set("BS", Obj::Dict(bs));
        }
        Shape::FreeText { size, align, border_color, fill_color, font, fit, .. } => {
            base.set("DA", free_text_da(font, *size, m.color));
            if let Some(FontSpec::System(name)) = font
                && !name.trim().is_empty()
            {
                base.set(FONT_FAMILY, Obj::Str(encode_text(name)));
            }
            // The size a box set to fit was given (`/DA` has the size it's drawn at, below).
            if *fit {
                base.set(FIT_SIZE, real(*size));
            } else {
                base.remove(FIT_SIZE);
            }
            match fill_color {
                Some(c) => base.set("C", Obj::Array(c.iter().map(|v| real(v.clamp(0.0, 1.0))).collect())),
                None => {
                    base.remove(b"C");
                }
            }
            match border_color {
                Some(c) => base.set(BORDER_COLOR, Obj::Array(c.iter().map(|v| real(v.clamp(0.0, 1.0))).collect())),
                None => {
                    base.remove(BORDER_COLOR);
                }
            }
            if let Some(q) = align {
                base.set("Q", Obj::Int((*q).min(2) as i64));
            } else {
                base.remove(b"Q");
            }
            let mut bs = Dict::new();
            bs.set("W", Obj::Int(0));
            base.set("BS", Obj::Dict(bs));
        }
    }
    // A text box's own font: a standard one by its name, or a caller's face embedded (subsetted,
    // with its ToUnicode map) in the box's appearance. The standard fallback keeps what the face
    // lacks (and the operators' state between runs) readable.
    let text_font = match &m.shape {
        Shape::FreeText { font, .. } => font.as_ref(),
        _ => None,
    };
    let text = m.contents.as_deref().unwrap_or("");
    let (base_std, content, fallbacks) = with_text_setter(text, text_font, |set, base_std, _| {
        // Readers that regenerate from /DA need the fitted size too.
        if let Shape::FreeText { rect, size, font, fit: true, .. } = &m.shape {
            base.set("DA", free_text_da(font, fit_size(set, text, *rect, *size)?, m.color));
        }
        let content = appearance(m, &u, set, standard_resource(base_std), g.size(), page_scale)?.into_bytes();
        Ok((base_std, content, set.fonts(d)))
    })?;
    let mut gs = Dict::new();
    gs.set("CA", real(m.opacity.clamp(0.0, 1.0)));
    gs.set("ca", real(m.opacity.clamp(0.0, 1.0)));
    if matches!(m.shape, Shape::Highlight(_)) {
        gs.set("BM", Obj::name(b"Multiply"));
    }
    let mut ext = Dict::new();
    ext.set("G0", Obj::Dict(gs));
    if measure_area_fill(m) {
        let mut g1 = Dict::new();
        g1.set("ca", real(0.18));
        ext.set("G1", Obj::Dict(g1));
    }
    let mut res = Dict::new();
    res.set("ExtGState", Obj::Dict(ext));
    let mut fonts = Dict::new();
    let mut has_fonts = false;
    if matches!(m.shape, Shape::FreeText { .. }) {
        let mut base = Dict::new();
        base.set("Type", Obj::name(b"Font"));
        base.set("Subtype", Obj::name(b"Type1"));
        base.set("BaseFont", Obj::name(base_std.pdf_name()));
        if !base_std.own_encoding() {
            base.set("Encoding", Obj::name(b"WinAnsiEncoding"));
        }
        fonts.set(standard_resource(base_std), Obj::Dict(base));
        for (name, r) in fallbacks {
            fonts.set(name, Obj::Ref(r));
        }
        has_fonts = true;
    }
    if m.measure.is_some() {
        let face = if m.measure.as_ref().is_some_and(|md| md.kind == reader_core::measure::MeasureKind::Count) {
            StandardFont::HelveticaBold
        } else {
            StandardFont::Helvetica
        };
        let mut base = Dict::new();
        base.set("Type", Obj::name(b"Font"));
        base.set("Subtype", Obj::name(b"Type1"));
        base.set("BaseFont", Obj::name(face.pdf_name()));
        base.set("Encoding", Obj::name(b"WinAnsiEncoding"));
        fonts.set("F0", Obj::Dict(base));
        has_fonts = true;
    }
    if has_fonts {
        res.set("Font", Obj::Dict(fonts));
    }
    let mut f = Dict::new();
    f.set("Type", Obj::name(b"XObject"));
    f.set("Subtype", Obj::name(b"Form"));
    f.set("BBox", rect_obj(rect));
    f.set("Resources", Obj::Dict(res));
    let data = if content.len() > 1024 {
        f.set("Filter", Obj::name(b"FlateDecode"));
        crate::pdf::write::deflate(&content, 6)
    } else {
        content
    };
    Ok((base, Obj::Stream(Box::new(StreamObj { dict: f, data: Data::Bytes(data.into()) }))))
}

fn with_appearance(d: &mut EditDoc, mut a: Dict, ap: Obj) -> Dict {
    let r = d.add(ap);
    let mut apd = Dict::new();
    apd.set("N", r);
    a.set("AP", Obj::Dict(apd));
    a
}

/// Add annotation `r` to the end of page `pr`'s list.
pub(crate) fn append(d: &mut EditDoc, pr: Ref, r: Ref) -> Result<()> {
    let (holder, mut list) = annots(d, pr);
    list.push(Obj::Ref(r));
    set_annots(d, pr, holder, list)
}

/// Add a markup annotation to page `page` (0-based). Returns it.
pub fn add(d: &mut EditDoc, page: usize, m: &Markup, id: &str, date: &str) -> Result<Ref> {
    let pr = d.page(page)?;
    let date = pdf_date(date);
    let mut base = Dict::new();
    base.set("NM", Obj::Str(encode_text(id)));
    if !date.is_empty() {
        base.set("CreationDate", Obj::Str(date.as_bytes().to_vec()));
    }
    let (mut a, ap) = build(d, pr, page, m, base, &date)?;
    if m.flags.is_none() {
        a.set("F", Obj::Int(4));
    }
    let a = with_appearance(d, a, ap);
    let r = d.add(Obj::Dict(a));
    let (holder, mut list) = annots(d, pr);
    let at = m.insert_at.unwrap_or(list.len()).min(list.len());
    list.insert(at, Obj::Ref(r));
    set_annots(d, pr, holder, list)?;
    Ok(r)
}

/// The page-space rectangles of a text mark (each line of marked text), when `s` is one.
fn text_rects(s: &Shape) -> Option<&Vec<[f64; 4]>> {
    match s {
        Shape::Highlight(v) | Shape::Underline(v) | Shape::StrikeOut(v) | Shape::Squiggly(v) => Some(v),
        _ => None,
    }
}

/// Change annotation `annot` on page `page` to `m`.
pub fn edit(d: &mut EditDoc, page: usize, annot: Ref, m: &Markup, date: &str) -> Result<()> {
    let pr = d.page(page)?;
    if !annots(d, pr).1.contains(&Obj::Ref(annot)) {
        return Err(invalid(format!("that annotation isn't on page {}", page + 1)));
    }
    let old = d.get_dict(annot).ok_or_else(|| invalid("annotation object missing"))?;
    // A text mark's quads keep their lines' directions (a rotated page's text runs across them):
    // when the markup's lines are where they were, the file's own QuadPoints stay rather than
    // the axis-aligned boxes the editor works in.
    let g = PageGeom::of(d, pr);
    let old_markup = markup_of(d, &g, &old);
    let same_quads = match (text_rects(&m.shape), old_markup.as_ref().and_then(|o| text_rects(&o.shape))) {
        (Some(a), Some(b)) if a.len() == b.len() => a.iter().zip(b).all(|(x, y)| (0..4).all(|i| (x[i] - y[i]).abs() < 0.5)),
        _ => false,
    };
    let kept_quads = old.get(b"QuadPoints").cloned().filter(|_| same_quads);
    // Another app's note icon (not our Note) keeps its drawing while its colour does: its text
    // isn't drawn, and a move maps the drawing onto the new rectangle (ISO 32000-2 12.5.5).
    let foreign = matches!(m.shape, Shape::Note(_)) && old.name(b"Name").is_some_and(|n| n != b"Note") && color_of(d, &old).is_some_and(|c| (0..3).all(|i| (c[i] - m.color[i]).abs() < 0.002));
    let kept = old.get(b"AP").cloned().filter(|_| foreign);
    let (a, ap) = build(d, pr, page, m, old, date)?;
    let mut a = match kept {
        Some(ap) => {
            let mut a = a;
            a.set("AP", ap);
            a
        }
        None => with_appearance(d, a, ap),
    };
    if let Some(q) = kept_quads {
        a.set("QuadPoints", q);
    }
    d.set(annot, Obj::Dict(a));
    Ok(())
}

/// The edge, or the middle, annotations line up on ([`align`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
    Top,
    Middle,
    Bottom,
}

/// The area annotation `a` lines up by: a drawing's points, not its `/Rect`, which leaves an
/// arrow's head room on every side (10 points at the default width); else its rectangle.
pub fn outline(a: &PageAnnot) -> [f64; 4] {
    a.markup.as_ref().and_then(|m| m.shape.extent()).unwrap_or(a.rect)
}

/// How far each of `items` goes ([`shift`]) to line up on `to` of the area they cover together;
/// those already there are left out.
pub fn align(items: &[PageAnnot], to: Align) -> Vec<(Ref, [f64; 2])> {
    let rects: Vec<_> = items.iter().map(outline).collect();
    let all = rects.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |b, r| [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])]);
    let axis = matches!(to, Align::Top | Align::Middle | Align::Bottom) as usize;
    let by = |r: &[f64; 4]| {
        let mut d = [0.0; 2];
        d[axis] = match to {
            Align::Left | Align::Top => all[axis] - r[axis],
            Align::Center | Align::Middle => (all[axis] + all[axis + 2] - r[axis] - r[axis + 2]) / 2.0,
            Align::Right | Align::Bottom => all[axis + 2] - r[axis + 2],
        };
        d
    };
    items.iter().zip(&rects).map(|(a, r)| (a.annot, by(r))).filter(|(_, d)| d[axis].abs() > 1e-3).collect()
}

/// Move annotations of page `page`, each by its own distance.
pub fn shift(d: &mut EditDoc, page: usize, items: &[(Ref, [f64; 2])], date: &str) -> Result<()> {
    let listed = list(d, page)?;
    for &(annot, by) in items {
        let a = listed.iter().find(|a| a.annot == annot).ok_or_else(|| invalid(format!("that annotation isn't on page {}", page + 1)))?;
        match &a.markup {
            Some(m) => {
                let shape = m.shape.shifted(by).ok_or_else(|| invalid("a text mark belongs to its text and can't be moved"))?;
                edit(d, page, annot, &Markup { shape, ..m.clone() }, date)?;
            }
            None => super::sign::set_rect(d, page, annot, [a.rect[0] + by[0], a.rect[1] + by[1], a.rect[2] + by[0], a.rect[3] + by[1]], date)?,
        }
    }
    Ok(())
}

/// The page's raw annotation list, for [links](super::links): the array object holding it when it
/// is one, and its entries.
pub(crate) fn annots_on(d: &EditDoc, page: Ref) -> (Option<Ref>, Vec<Obj>) {
    annots(d, page)
}

/// Write a page's annotation list back (see [`annots_on`]).
pub(crate) fn set_annots_on(d: &mut EditDoc, page: Ref, holder: Option<Ref>, list: Vec<Obj>) -> Result<()> {
    set_annots(d, page, holder, list)
}

/// Remove annotations from their pages, each with its replies (`/IRT`, replies to those too,
/// review states among them) and their popups: a thread goes as a whole, as other apps delete it.
pub fn delete(d: &mut EditDoc, items: &[(usize, Ref)]) -> Result<()> {
    for &(page, annot) in items {
        let pr = d.page(page)?;
        let (holder, mut list) = annots(d, pr);
        if !list.contains(&Obj::Ref(annot)) {
            return Err(invalid(format!("that annotation isn't on page {}", page + 1)));
        }
        let irt = |r: Ref| d.get_dict(r).and_then(|a| a.get(b"IRT").and_then(Obj::as_ref));
        let mut gone = vec![annot];
        let mut i = 0;
        while i < gone.len() {
            let parent = gone[i];
            gone.extend(list.iter().filter_map(Obj::as_ref).filter(|&r| irt(r) == Some(parent) && !gone.contains(&r)).collect::<Vec<_>>());
            i += 1;
        }
        let popups: Vec<Ref> = gone.iter().filter_map(|&r| d.get_dict(r).and_then(|a| a.get(b"Popup").and_then(Obj::as_ref))).collect();
        list.retain(|o| o.as_ref().is_none_or(|r| !gone.contains(&r) && !popups.contains(&r)));
        set_annots(d, pr, holder, list)?;
    }
    Ok(())
}
