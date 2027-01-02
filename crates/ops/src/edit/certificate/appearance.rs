use super::{EditDoc, Obj, pages, set_normal, sign, widget};
use crate::edit::{
    chain,
    scripts::{Line, Setter},
};
use crate::pdf::Dict;
use crate::util::{invalid, pdf_date};
use kurbo::{Rect, Shape};
use reader_core::Result;
use std::fmt::{self, Write};

/// Why the signer details can't be drawn with the fonts available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignerDetailsError {
    EmptyName,
    FontUnavailable,
    MissingGlyph(char),
}

impl fmt::Display for SignerDetailsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("the signing certificate has no name to display"),
            Self::FontUnavailable => f.write_str("the signature font is unavailable"),
            Self::MissingGlyph(c) => write!(f, "no font on this system has “{c}”"),
        }
    }
}

impl std::error::Error for SignerDetailsError {}

impl From<SignerDetailsError> for reader_core::Error {
    fn from(e: SignerDetailsError) -> Self {
        invalid(e.to_string())
    }
}

/// Only the visible lines travel to a preview worker. Signing uses the time of the actual save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerDetails {
    lines: Vec<String>,
}

impl SignerDetails {
    pub fn for_preview(name: String, reason: &str, location: &str) -> Self {
        Self::at(name, &pages::now_pdf_date(), reason, location)
    }

    pub(super) fn at(name: String, date: &str, reason: &str, location: &str) -> Self {
        let mut lines = vec![name, format!("Date: {}", pdf_date(date).replace('T', " ").replace('Z', " UTC"))];
        for (label, value) in [("Reason", reason), ("Location", location)] {
            if !value.trim().is_empty() {
                lines.push(format!("{label}: {}", value.trim()));
            }
        }
        Self { lines }
    }

    /// Check that the certificate's name and metadata can be drawn with the fonts available.
    pub fn validate(&self) -> std::result::Result<(), SignerDetailsError> {
        if self.lines[0].trim().is_empty() {
            return Err(SignerDetailsError::EmptyName);
        }
        let mut set = Setter::new(&self.lines.concat(), &|_| None, &|_| 0.0, None);
        if !chain::sans().is_some_and(|data| set.seed(data, 0)) {
            return Err(SignerDetailsError::FontUnavailable);
        }
        for line in &self.lines {
            let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
            set.line(&line).map_err(SignerDetailsError::MissingGlyph)?;
        }
        Ok(())
    }

    pub fn render(&self, artwork: Option<&sign::Signature>, size: [f32; 2], height: u32, theme: reader_core::PageTheme) -> Result<reader_core::Bitmap> {
        sign::preview(size, height, [0; 4], theme, |doc, w, h| {
            let field = widget(doc, 0, [0.0, 0.0, w, h])?;
            let stream = details(doc, artwork, self, [w, h], 0)?;
            set_normal(doc, field, stream)?;
            Ok(field)
        })
    }
}

/// Lay out in displayed page space, y up. The form turns the whole composition against /Rotate.
pub(super) fn details(doc: &mut EditDoc, artwork: Option<&sign::Signature>, signer: &SignerDetails, size: [f64; 2], rotate: i32) -> Result<Obj> {
    let [w, h] = size;
    if !size.iter().all(|v| v.is_finite() && *v > 0.0) {
        return Err(invalid("choose a visible signature field"));
    }
    let pad = (w.min(h) * 0.07).min(5.0);
    let mut text = Rect::new(pad, pad, w - pad, h - pad);
    let mut body = String::new();
    let mut image = None;
    if let Some(sig) = artwork {
        let mut art = text;
        if w >= 2.2 * h {
            art.x1 = w * 0.4 - pad;
            text.x0 = w * 0.4 + pad;
        } else {
            art.y0 = h * 0.6 + pad;
            text.y1 = h * 0.6 - pad;
        }
        let [sw, sh] = sig.size.map(f64::from);
        if !sig.size.iter().all(|v| v.is_finite() && *v > 0.0) {
            return Err(invalid("a signature needs some size"));
        }
        let k = (art.width() / sw).min(art.height() / sh);
        let x = art.x0 + (art.width() - sw * k) / 2.0;
        let y = art.y0 + (art.height() - sh * k) / 2.0;
        let (ink, im) = sign::content(sig)?;
        image = im;
        let _ = writeln!(body, "q {k:.9} 0 0 {k:.9} {x:.6} {y:.6} cm\n{ink}Q");
    }

    if signer.lines[0].trim().is_empty() {
        return Err(invalid("the signing certificate has no name to display"));
    }
    let name = signer.lines[0].clone();
    let mut details = vec!["Digitally signed by".to_owned(), normalize(&name)];
    for line in &signer.lines[1..] {
        details.push(normalize(line));
    }
    let fonts = draw_text(doc, &mut body, text, &name, &details)?;
    let mut res = Dict::new();
    res.set("Font", fonts);
    Ok(sign::appearance_stream(doc, size, rotate, body, image, res))
}

fn normalize(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn wrap(
    set: &mut Setter,
    text: &str,
    max_units: f64,
    em: f64,
) -> std::result::Result<Vec<String>, char> {
    let text = normalize(text);
    let mut rows = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        if word.is_empty() {
            continue;
        }
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if current.is_empty() || set.measure(&candidate)? * em <= max_units {
            current = candidate;
        } else {
            rows.push(std::mem::take(&mut current));
            current = word.to_owned();
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    Ok(rows)
}

struct Row {
    line: Line,
    em: f64,
    left: f64,
    baseline: f64,
}

struct Block {
    rows: Vec<Row>,
    width: f64,
    height: f64,
}

fn bounds_of(set: &Setter, line: &Line) -> Rect {
    // Accents and fallback scripts can overhang both the advances and the line metrics.
    let mut bounds = Rect::new(0.0, -180.0, line.width, 740.0);
    for path in set
        .placed(line, &|_| None)
        .into_iter()
        .filter_map(|g| g.outline)
    {
        bounds = bounds.union(path.bounding_box());
    }
    bounds
}

fn block(
    set: &mut Setter,
    texts: &[String],
    em: f64,
    width: f64,
    size: f64,
) -> std::result::Result<Block, char> {
    let max_units = width * 1000.0 / (size * em);
    let mut rows = Vec::new();
    let (mut used_width, mut height) = (0.0_f64, 0.0);
    for text in texts {
        for part in wrap(set, text, max_units, em)? {
            let line = set.line(&part)?;
            let bounds = bounds_of(set, &line);
            used_width = used_width.max(bounds.width() * em);
            let baseline = height + bounds.y1 * em;
            rows.push(Row {
                line,
                em,
                left: -bounds.x0 * em,
                baseline,
            });
            height += bounds.height() * em + 320.0;
        }
    }
    if !rows.is_empty() {
        height -= 320.0;
    }
    Ok(Block {
        rows,
        width: used_width,
        height,
    })
}

fn draw_block(
    set: &Setter,
    body: &mut String,
    base: &str,
    block: &Block,
    rect: Rect,
    size: f64,
    gray: f64,
) {
    if block.rows.is_empty() {
        return;
    }
    let scale = size / 1000.0;
    let fit = scale.min(if block.width > 0.0 {
        rect.width() / block.width
    } else {
        scale
    });
    let fit = if block.height > 0.0 {
        fit.min(rect.height() / block.height)
    } else {
        fit
    };
    let top = rect.y1 - (rect.height() - block.height * fit) / 2.0;
    for row in &block.rows {
        let k = row.em * fit;
        let x = rect.x0 + row.left * fit;
        let y = top - row.baseline * fit;
        let ops = set.show(&row.line, base, 1000.0);
        let _ = writeln!(
            body,
            "BT {gray} g {k:.9} 0 0 {k:.9} {x:.6} {y:.6} Tm {ops} ET"
        );
    }
}

fn fits(block: &Block, width: f64, height: f64, size: f64) -> bool {
    block.width * size / 1000.0 <= width + 0.01 && block.height * size / 1000.0 <= height + 0.01
}

fn draw_text(
    doc: &mut EditDoc,
    body: &mut String,
    area: Rect,
    name: &str,
    details: &[String],
) -> Result<Dict> {
    let mut set = Setter::new(&details.concat(), &|_| None, &|_| 0.0, None);
    if !chain::sans().is_some_and(|data| set.seed(data, 0)) {
        return Err(invalid("the signature font is unavailable"));
    }
    let missing = |c| invalid(format!("no font on this system has “{c}”"));
    let two_column = area.width() >= area.height() * 2.0;
    let name = normalize(name);
    if two_column {
        let gap = area.width() * 0.075;
        let left_w = (area.width() - gap) * 0.46;
        let left = Rect::new(area.x0, area.y0, area.x0 + left_w, area.y1);
        let right = Rect::new(left.x1 + gap, area.y0, area.x1, area.y1);
        let (mut lo, mut hi) = (1.0_f64, 80.0_f64);
        for _ in 0..26 {
            let mid = (lo + hi) / 2.0;
            let a = block(&mut set, std::slice::from_ref(&name), 1.6, left.width(), mid).map_err(missing)?;
            let b = block(&mut set, details, 1.0, right.width(), mid).map_err(missing)?;
            if fits(&a, left.width(), left.height(), mid)
                && fits(&b, right.width(), right.height(), mid)
            {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let a = block(&mut set, std::slice::from_ref(&name), 1.6, left.width(), lo).map_err(missing)?;
        let b = block(&mut set, details, 1.0, right.width(), lo).map_err(missing)?;
        let fonts = set.fonts(doc);
        let base = fonts
            .first()
            .ok_or_else(|| invalid("the signature font could not be embedded"))?;
        let base = String::from_utf8_lossy(&base.0).into_owned();
        let mid = left.x1 + gap / 2.0;
        let _ = writeln!(
            body,
            "0.78 G 0.55 w {mid:.3} {:.3} m {mid:.3} {:.3} l S",
            area.y0, area.y1
        );
        draw_block(&set, body, &base, &a, left, lo, 0.08);
        draw_block(&set, body, &base, &b, right, lo, 0.24);
        let mut resources = Dict::new();
        for (name, r) in fonts {
            resources.set(name, r);
        }
        return Ok(resources);
    }
    let stacked = |a: &Block, b: &Block, size: f64| {
        let scale = size / 1000.0;
        a.width * scale <= area.width() + 0.01
            && b.width * scale <= area.width() + 0.01
            && (a.height + b.height) * scale + 0.3 * size <= area.height() + 0.01
    };
    let (mut lo, mut hi) = (1.0_f64, 80.0_f64);
    for _ in 0..26 {
        let mid = (lo + hi) / 2.0;
        let a = block(&mut set, std::slice::from_ref(&name), 1.45, area.width(), mid).map_err(missing)?;
        let b = block(&mut set, details, 1.0, area.width(), mid).map_err(missing)?;
        if stacked(&a, &b, mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let a = block(&mut set, std::slice::from_ref(&name), 1.45, area.width(), lo).map_err(missing)?;
    let b = block(&mut set, details, 1.0, area.width(), lo).map_err(missing)?;
    let fonts = set.fonts(doc);
    let base = fonts
        .first()
        .ok_or_else(|| invalid("the signature font could not be embedded"))?;
    let base = String::from_utf8_lossy(&base.0).into_owned();
    // Stack the name and details, keeping the whole composition within the area.
    let gap = 0.3 * lo;
    let total_units = a.height + b.height + gap * 1000.0 / lo;
    let scale = (lo / 1000.0)
        .min(if a.width.max(b.width) > 0.0 {
            area.width() / a.width.max(b.width)
        } else {
            lo / 1000.0
        })
        .min(if total_units > 0.0 {
            area.height() / total_units
        } else {
            lo / 1000.0
        });
    let top = area.y1 - (area.height() - total_units * scale) / 2.0;
    for row in &a.rows {
        let k = row.em * scale;
        let x = area.x0 + row.left * scale;
        let y = top - row.baseline * scale;
        let _ = writeln!(
            body,
            "BT 0.08 g {k:.9} 0 0 {k:.9} {x:.6} {y:.6} Tm {} ET",
            set.show(&row.line, &base, 1000.0)
        );
    }
    let above = gap * 1000.0 / lo + a.height;
    for row in &b.rows {
        let k = row.em * scale;
        let x = area.x0 + row.left * scale;
        let y = top - (above + row.baseline) * scale;
        let _ = writeln!(
            body,
            "BT 0.24 g {k:.9} 0 0 {k:.9} {x:.6} {y:.6} Tm {} ET",
            set.show(&row.line, &base, 1000.0)
        );
    }
    let mut resources = Dict::new();
    for (name, r) in fonts {
        resources.set(name, r);
    }
    Ok(resources)
}
