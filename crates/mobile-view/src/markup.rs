use super::*;
use reader_ops::edit::annots::{self, Markup, Shape};

fn rect_box(r: Rect) -> [f64; 4] {
    [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]
}

fn group_rects(rects: Vec<(usize, Rect)>) -> Vec<(usize, Vec<[f64; 4]>)> {
    // selected_rects yields page-ordered rects, so one pass groups them without sorting.
    let mut groups: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    for (page, r) in rects {
        match groups.last_mut() {
            Some((last, boxes)) if *last == page => boxes.push(rect_box(r)),
            _ => groups.push((page, vec![rect_box(r)])),
        }
    }
    groups
}

/// The same six sRGB inks as the phone apps. PDF stores sRGB; Rune paints in linear light.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Swatch(pub [u8; 3]);

pub(super) const SWATCHES: [Swatch; 6] =
    [Swatch([255, 212, 59]), Swatch([64, 192, 87]), Swatch([51, 154, 240]), Swatch([151, 117, 250]), Swatch([240, 62, 62]), Swatch([0, 0, 0])];

impl Swatch {
    pub(super) fn pdf(self) -> [f64; 3] {
        self.0.map(|c| f64::from(c) / 255.)
    }

    pub(super) fn paint(self) -> Color {
        let [r, g, b] = self.0.map(|c| rune::color::srgb_decode(f32::from(c) / 255.));
        Color { r, g, b, a: 1. }
    }
}

// Keep direct manipulation visible over the old page until the replacement
// texture set lands. Coordinates are page-local, so pinch and pan stay live.
pub(super) enum Feedback {
    Mark(Tool, Color, Vec<Rect>),
    Stroke(Color, Vec<Point>),
}

impl MobileView {
    pub(super) fn swatch(&self, t: Tool) -> Swatch {
        self.colours.get(&t).copied().unwrap_or(match t {
            Tool::Highlight | Tool::Note => SWATCHES[0],
            Tool::Underline | Tool::Strikeout | Tool::Stamp => SWATCHES[4],
            _ => SWATCHES[5],
        })
    }

    pub(super) fn mark(&mut self, t: Tool) -> Result<(), String> {
        if !matches!(t, Tool::Highlight | Tool::Underline | Tool::Strikeout | Tool::Redact) {
            return Err("unsupported markup tool".into());
        }

        let rects = self.selected_rects();
        if rects.is_empty() {
            return Err("no selection".into());
        }

        if t == Tool::Redact {
            let areas = group_rects(rects);
            // Verify a candidate before publishing it. A failed verification must not leave
            // an unsafe version in either the visible document or its redo history.
            use reader_i18n::t;
            use reader_ops::edit::redact;
            let base = self.base.clone().ok_or_else(|| t::redact_not_applied().to_string())?;
            let mut candidate = self.editor()?.clone();
            let doc = self.doc.as_ref().ok_or_else(|| t::redact_not_applied().to_string())?;
            let terms = redact::text_under(doc, &areas).map_err(t::redact_not_applied_because)?;
            let images = redact::images_under(&candidate, &areas).map_err(t::redact_not_applied_because)?;
            candidate
                .apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.; 3]), terms, remove_hidden: true })
                .map_err(t::redact_not_applied_because)?;
            let preview = candidate.overlay().and_then(|overlay| base.with_overlay(overlay)).map_err(t::redact_unchecked)?;
            let (remaining, _) = redact::leftover(&preview, &areas).map_err(t::redact_unchecked)?;
            if remaining != 0 {
                return Err(t::redact_not_applied().into());
            }
            self.edit = Some(candidate);
            self.refresh(preview);
            for (page, rects) in areas {
                self.mark_feedback(page, t, rects, Color::BLACK);
            }
            return Ok(());
        }

        let color = self.swatch(t).pdf();
        let opacity = if t == Tool::Highlight { 0.35 } else { 1.0 };
        for (page, boxes) in group_rects(rects) {
            let feedback = boxes.clone();
            let shape = match t {
                Tool::Highlight => Shape::Highlight(boxes),
                Tool::Underline => Shape::Underline(boxes),
                Tool::Strikeout => Shape::StrikeOut(boxes),
                _ => return Err("unsupported markup tool".into()),
            };
            let (id, date) = annots::stamp();
            let markup = Markup { shape, color, opacity, ..Markup::default() };
            self.apply(Op::AddMarkup { page, markup, id, date })?;
            self.mark_feedback(page, t, feedback, self.swatch(t).paint());
        }
        Ok(())
    }

    fn mark_feedback(&mut self, page: usize, tool: Tool, boxes: Vec<[f64; 4]>, color: Color) {
        if self.paint.replacing(page) {
            let rects = boxes.into_iter().map(|[a, b, c, d]| Rect::new(a as f32, b as f32, c as f32, d as f32)).collect();
            self.feedback.push((page, Feedback::Mark(tool, color, rects)));
        }
    }

    pub(super) fn ink(&mut self) -> Result<(), String> {
        if self.stroke.len() < 2 {
            self.stroke.clear();
            return Err("ink stroke too short".into());
        }

        if self.tool == Some(Tool::Signature) {
            let mut stroke = Vec::with_capacity(self.stroke.len());
            let mut r = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for p in &self.stroke {
                stroke.push([p.x, p.y]);
                let (x, y) = (p.x as f64, p.y as f64);
                r[0] = r[0].min(x - 1.);
                r[1] = r[1].min(y - 1.);
                r[2] = r[2].max(x + 1.);
                r[3] = r[3].max(y + 1.);
            }
            let sig = reader_ops::edit::sign::drawn(&[stroke], 2., [0., 105. / 255., 219. / 255.]).map_err(|e| e.to_string())?;
            let (id, date) = annots::stamp();
            let page = self.target.0;
            self.apply(Op::AddSignature { page, rect: r, sig, id, date })?;
            if self.paint.replacing(page) {
                self.feedback.push((page, Feedback::Stroke(rune_theme_opencode::scale("blue", self.dark_pages(), 11), std::mem::take(&mut self.stroke))));
            }
            return Ok(());
        }
        let points: Vec<[f64; 2]> = self.stroke.iter().map(|p| [p.x as f64, p.y as f64]).collect();
        let page = self.target.0;
        let shape = Shape::Ink(vec![points]);
        let (id, date) = annots::stamp();
        let markup = Markup { shape, color: self.swatch(Tool::Ink).pdf(), width: 2.0, ..Markup::default() };
        self.apply(Op::AddMarkup { page, markup, id, date })?;
        if self.paint.replacing(page) {
            self.feedback.push((page, Feedback::Stroke(self.swatch(Tool::Ink).paint(), std::mem::take(&mut self.stroke))));
        }
        self.stroke.clear();
        Ok(())
    }
}
