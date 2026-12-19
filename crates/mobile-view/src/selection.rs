//! Text selection for the phone view.

use super::*;
use reader_core::{Granularity, TextPos};

impl MobileView {
    pub fn select_word(&mut self, at: Point) {
        let canvas = Point::new(at.x + self.scroll[0], at.y + self.scroll[1]);
        let (page, pt) = self.layout.to_page(canvas);
        let chosen = {
            let Some(doc) = self.doc.as_ref() else {
                self.selection = None;
                return;
            };
            let Ok(tp) = doc.text_page(page) else {
                self.selection = None;
                return;
            };
            // Only text under the finger or within 8 logical screen points of a glyph begins
            // a word selection; a tap on blank page cancels instead of grabbing far text.
            let reach = 8. / self.zoom().max(f32::MIN_POSITIVE);
            let hit = tp
                .words
                .iter()
                .map(|w| {
                    let b = w.bbox;
                    let dx = (b.x0 - pt.x).max(pt.x - b.x1).max(0.);
                    let dy = (b.y0 - pt.y).max(pt.y - b.y1).max(0.);
                    (dx.hypot(dy), w)
                })
                .filter(|(d, _)| *d <= reach)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, w)| w);
            hit.map(|w| Selection::start(&tp, w.chars.start, Granularity::Word))
        };
        if chosen.is_some() {
            self.chrome = true;
        }
        self.selection = chosen;
    }

    pub fn selected_text(&self) -> String {
        match (self.doc.as_ref(), self.selection.as_ref()) {
            (Some(doc), Some(sel)) if !sel.is_empty() => doc.selection_text(sel).unwrap_or_default(),
            _ => String::new(),
        }
    }

    pub(super) fn selected_rects(&self) -> Vec<(usize, Rect)> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let Some(sel) = self.selection.as_ref() else {
            return Vec::new();
        };
        if sel.is_empty() {
            return Vec::new();
        }
        let (a, b) = sel.range();
        let mut out = Vec::new();
        for page in a.page..=b.page {
            let Ok(tp) = doc.text_page(page) else {
                continue;
            };
            let Some(range) = sel.page_range(page, tp.chars.len()) else {
                continue;
            };
            for r in tp.range_rects(range) {
                out.push((page, r));
            }
        }
        out
    }

    /// Drags one end of the selection to the caret under `at`, on any page, the other end
    /// staying fixed. Past the fixed end they swap: the range follows the finger either way.
    pub(super) fn drag_handle(&mut self, fixed: TextPos, at: Point) {
        if self.selection.is_none() {
            return;
        }
        let canvas = Point::new(at.x + self.scroll[0], at.y + self.scroll[1]);
        let (page, pt) = self.layout.to_page(canvas);
        let tp = {
            let Some(doc) = self.doc.as_ref() else {
                return;
            };
            let Ok(tp) = doc.text_page(page) else {
                return;
            };
            tp
        };
        let idx = tp.caret_at(pt);
        let mut moved = Selection { anchor_start: fixed, anchor_end: fixed, focus: fixed, granularity: Granularity::Char };
        moved.extend(&tp, idx);
        self.selection = Some(moved);
    }

    /// Extends a word selection the finger moved over: long press drags and active text tools.
    pub(super) fn extend_selection(&mut self, at: Point) {
        let Some(mut sel) = self.selection else {
            return;
        };
        let canvas = Point::new(at.x + self.scroll[0], at.y + self.scroll[1]);
        let (page, pt) = self.layout.to_page(canvas);
        let tp = {
            let Some(doc) = self.doc.as_ref() else {
                return;
            };
            let Ok(tp) = doc.text_page(page) else {
                return;
            };
            tp
        };
        let idx = tp.caret_at(pt);
        sel.extend(&tp, idx);
        self.selection = Some(sel);
    }

    /// A drag with a text tool ended over text: mark or confirm what was selected. The tool
    /// stays armed for the next passage until Done.
    pub(super) fn finish_selection_tool(&mut self) {
        let Some(t) = self.tool else {
            self.selection = None;
            return;
        };
        if !matches!(t, Tool::Highlight | Tool::Underline | Tool::Strikeout | Tool::Redact | Tool::EditText) {
            return;
        }
        if self.selection.as_ref().is_some_and(|s| !s.is_empty()) {
            self.select_tool(t);
        } else {
            self.selection = None;
        }
    }

    /// Preserve the grab offset: the knob sits outside the text line, but the
    /// caret and its magnified image track the middle of the line.
    pub(super) fn handle_at(&self, at: Point) -> Option<(TextPos, Point)> {
        let mut pts = self.handle_points()?;
        pts[0].y -= 5.;
        pts[1].y += 5.;
        let radius = 24.0_f32;
        let r2 = radius * radius;
        let d0 = (at.x - pts[0].x).powi(2) + (at.y - pts[0].y).powi(2);
        let d1 = (at.x - pts[1].x).powi(2) + (at.y - pts[1].y).powi(2);
        let start = match (d0 <= r2, d1 <= r2) {
            (true, true) => Some(d0 <= d1),
            (true, false) => Some(true),
            (false, true) => Some(false),
            (false, false) => None,
        }?;
        let (a, b) = self.selection?.range();
        let rects = self.selected_rects();
        let (page, r) = if start { rects.first()? } else { rects.last()? };
        let mid = self.layout.to_view(*page, Point::new(if start { r.x0 } else { r.x1 }, r.center().y));
        Some((if start { b } else { a }, Point::new(mid.x - self.scroll[0] - at.x, mid.y - self.scroll[1] - at.y)))
    }

    pub(super) fn handle_points(&self) -> Option<[Point; 2]> {
        let rects = self.selected_rects();
        let first = rects.first()?;
        let last = rects.last()?;
        let start = self.layout.to_view(first.0, Point::new(first.1.x0, first.1.y0));
        let end = self.layout.to_view(last.0, Point::new(last.1.x1, last.1.y1));
        Some([Point::new(start.x - self.scroll[0], start.y - self.scroll[1]), Point::new(end.x - self.scroll[0], end.y - self.scroll[1])])
    }
}
