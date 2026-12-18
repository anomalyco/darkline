//! Text selection for the phone view.

use super::*;
use reader_core::Granularity;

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
            let hit = tp.words.iter().find(|w| {
                let b = w.bbox;
                pt.x >= b.x0 && pt.x <= b.x1 && pt.y >= b.y0 && pt.y <= b.y1
            });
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

    pub(super) fn drag_handle(&mut self, start: bool, at: Point) {
        let Some(sel) = self.selection else {
            return;
        };
        let (a, b) = sel.range();
        if a.page != b.page {
            return;
        }
        let page = a.page;
        let canvas = Point::new(at.x + self.scroll[0], at.y + self.scroll[1]);
        let (hit_page, pt) = self.layout.to_page(canvas);
        if hit_page != page {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Ok(tp) = doc.text_page(page) else {
            return;
        };
        let Some(idx) = tp.char_near(pt) else {
            return;
        };
        let fixed = if start { b } else { a };
        let mut focus = fixed;
        focus.index = idx.min(tp.chars.len());
        let mut next = sel;
        next.anchor_start = fixed;
        next.anchor_end = fixed;
        next.focus = focus;
        next.granularity = Granularity::Char;
        self.selection = Some(next);
    }

    pub(super) fn handle_at(&self, at: Point) -> Option<bool> {
        let pts = self.handle_points()?;
        let radius = 24.0_f32;
        let r2 = radius * radius;
        let d0 = (at.x - pts[0].x).powi(2) + (at.y - pts[0].y).powi(2);
        let d1 = (at.x - pts[1].x).powi(2) + (at.y - pts[1].y).powi(2);
        match (d0 <= r2, d1 <= r2) {
            (true, true) => Some(d0 <= d1),
            (true, false) => Some(true),
            (false, true) => Some(false),
            (false, false) => None,
        }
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
