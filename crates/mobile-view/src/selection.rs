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

    /// The rects the selection covers on `page`: one text extraction, never the pages
    /// around it. Rendering and the loupe ask per visible page; only a markup or replace
    /// action needs every page (`selected_rects`).
    pub(super) fn selected_rects_on_page(&self, page: usize) -> Vec<Rect> {
        let (Some(doc), Some(sel)) = (self.doc.as_ref(), self.selection.as_ref()) else {
            return Vec::new();
        };
        if sel.is_empty() {
            return Vec::new();
        }
        let (a, b) = sel.range();
        if page < a.page || page > b.page {
            return Vec::new();
        }
        let Ok(tp) = doc.text_page(page) else {
            return Vec::new();
        };
        sel.page_range(page, tp.chars.len()).map_or_else(Vec::new, |range| tp.range_rects(range))
    }

    /// Every rect of the selection, page by page. Only actions that consume the whole
    /// selection (markup, replace) may pay for every page; per-frame drawing must not.
    pub(super) fn selected_rects(&self) -> Vec<(usize, Rect)> {
        let Some(sel) = self.selection.as_ref() else {
            return Vec::new();
        };
        let (a, b) = sel.range();
        let mut out = Vec::new();
        for page in a.page..=b.page {
            for r in self.selected_rects_on_page(page) {
                out.push((page, r));
            }
        }
        out
    }

    /// The selection's first rect, from its start page outwards. A selection can end
    /// exactly at a page boundary and leave that page no rects, so the scan steps inward
    /// until a rect appears; the usual case stops on the first page.
    pub(super) fn first_rect(&self) -> Option<(usize, Rect)> {
        let sel = self.selection.as_ref()?;
        let (a, b) = sel.range();
        (a.page..=b.page).find_map(|page| self.selected_rects_on_page(page).into_iter().next().map(|r| (page, r)))
    }

    /// The selection's last rect, from its end page outwards (see `first_rect`).
    pub(super) fn last_rect(&self) -> Option<(usize, Rect)> {
        let sel = self.selection.as_ref()?;
        let (a, b) = sel.range();
        (a.page..=b.page).rev().find_map(|page| self.selected_rects_on_page(page).into_iter().last().map(|r| (page, r)))
    }

    /// Both handle rects, each from its own end page only: the pages between the handles
    /// are never read to place them, and no page is read twice.
    pub(super) fn handle_edges(&self) -> Option<[(usize, Rect); 2]> {
        let sel = self.selection.as_ref()?;
        let (a, b) = sel.range();
        let (first_page, rects) = (a.page..=b.page).find_map(|page| {
            let rects = self.selected_rects_on_page(page);
            (!rects.is_empty()).then_some((page, rects))
        })?;
        let first = (first_page, rects[0]);
        let first_last = (first_page, *rects.last().unwrap());
        if first_page == b.page {
            return Some([first, first_last]);
        }
        let last = ((first_page + 1)..=b.page)
            .rev()
            .find_map(|page| {
                let rects = self.selected_rects_on_page(page);
                rects.last().map(|r| (page, *r))
            })
            .unwrap_or(first_last);
        Some([first, last])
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

    /// The stem's two ends in viewport points, along the selection boundary through `rect`.
    pub(super) fn handle_line(&self, (page, rect): (usize, Rect), start: bool) -> (Point, Point) {
        let edge = if start { rect.x0 } else { rect.x1 };
        let a = self.layout.to_view(page, Point::new(edge, rect.y0));
        let b = self.layout.to_view(page, Point::new(edge, rect.y1));
        (
            Point::new(a.x - self.scroll[0], a.y - self.scroll[1]),
            Point::new(b.x - self.scroll[0], b.y - self.scroll[1]),
        )
    }

    /// The knob's center just outside the text line, in viewport points.
    pub(super) fn handle_knob(&self, (page, rect): (usize, Rect), start: bool) -> Point {
        let edge = if start { rect.x0 } else { rect.x1 };
        let reach = 5. / self.zoom().max(f32::EPSILON);
        let y = if start { rect.y0 - reach } else { rect.y1 + reach };
        let p = self.layout.to_view(page, Point::new(edge, y));
        Point::new(p.x - self.scroll[0], p.y - self.scroll[1])
    }

    /// Preserve the grab offset: the knob sits outside the text line, but the
    /// caret and its magnified image track the middle of the line.
    pub(super) fn handle_at(&self, at: Point) -> Option<(TextPos, Point)> {
        let [first, last] = self.handle_edges()?;
        let pts = [self.handle_knob(first, true), self.handle_knob(last, false)];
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
        let (page, r) = if start { first } else { last };
        let mid = self.layout.to_view(page, Point::new(if start { r.x0 } else { r.x1 }, r.center().y));
        Some((if start { b } else { a }, Point::new(mid.x - self.scroll[0] - at.x, mid.y - self.scroll[1] - at.y)))
    }

    pub(super) fn handle_points(&self) -> Option<[Point; 2]> {
        let [first, last] = self.handle_edges()?;
        Some([self.handle_line(first, true).0, self.handle_line(last, false).1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(text: &str) -> String {
        format!("BT /F1 20 Tf 56 300 Td ({text}) Tj ET")
    }

    fn two_line_content() -> String {
        "BT /F1 20 Tf 56 300 Td (Sample) Tj 0 -30 Td (text) Tj ET".into()
    }

    fn pdf(contents: &[String]) -> Vec<u8> {
        let n = contents.len();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {n} >>", (0..n).map(|i| format!("{} 0 R", i + 4)).collect::<Vec<_>>().join(" ")),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        for i in 0..n {
            let content_ref = 4 + n + i;
            objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_ref} 0 R >>"));
        }
        for c in contents {
            objs.push(format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()));
        }
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn view_with_pdf(contents: &[String]) -> MobileView {
        let mut view = MobileView::new();
        view.open_bytes("test.pdf", pdf(contents)).expect("open fixture");
        view
    }

    #[test]
    fn selected_rects_on_page_does_not_touch_pages_outside_selection() {
        let contents: Vec<String> = (0..60).map(|_| content("Sample text")).collect();
        let mut view = view_with_pdf(&contents);
        let doc = view.doc.as_ref().expect("document").clone();
        let tp0 = doc.text_page(0).expect("page 0 text");
        view.selection = Some(Selection::start(&tp0, 0, Granularity::Word));
        assert!(!view.selected_rects_on_page(0).is_empty());
        for page in 1..60 {
            assert!(view.selected_rects_on_page(page).is_empty(), "page {page} outside selection had rects");
        }
        assert!(view.selected_rects_on_page(999).is_empty());
        assert!(Arc::ptr_eq(&tp0, &doc.text_page(0).expect("page 0 text")), "pages outside the selection evicted the cached selection page");
    }

    #[test]
    fn handle_edges_match_selection_rects_across_pages() {
        let contents: Vec<String> = (0..3).map(|i| if i == 0 { two_line_content() } else { content("Sample text") }).collect();
        let mut view = view_with_pdf(&contents);
        let doc = view.doc.as_ref().expect("document").clone();
        let tp0 = doc.text_page(0).expect("page 0 text");
        let tp2 = doc.text_page(2).expect("page 2 text");
        let a = TextPos::new(0, tp0.words[0].chars.start);
        let b = TextPos::new(0, tp0.words.last().expect("last word").chars.end);
        let b2 = TextPos::new(2, tp2.words.last().expect("last word").chars.end);

        let single = Selection { anchor_start: a, anchor_end: a, focus: b, granularity: Granularity::Char };
        view.selection = Some(single);
        let rects = view.selected_rects();
        assert!(rects.len() >= 2, "two-line selection should have two rects");
        assert_eq!(view.handle_edges(), Some([rects[0], *rects.last().expect("last rect")]));
        assert!(view.handle_points().is_some());

        let forward = Selection { anchor_start: a, anchor_end: a, focus: b2, granularity: Granularity::Char };
        view.selection = Some(forward);
        let rects = view.selected_rects();
        assert_eq!(rects.first().map(|r| r.0), Some(0));
        assert_eq!(rects.last().map(|r| r.0), Some(2));
        assert_eq!(view.handle_edges(), Some([rects[0], *rects.last().expect("last rect")]));

        let reversed = Selection { anchor_start: b2, anchor_end: b2, focus: a, granularity: Granularity::Char };
        view.selection = Some(reversed);
        let rects = view.selected_rects();
        assert_eq!(view.handle_edges(), Some([rects[0], *rects.last().expect("last rect")]));

        let start_boundary = TextPos::new(0, tp0.chars.len());
        let empty_start = Selection { anchor_start: start_boundary, anchor_end: start_boundary, focus: b2, granularity: Granularity::Char };
        view.selection = Some(empty_start);
        let rects = view.selected_rects();
        assert_eq!(rects.first().map(|r| r.0), Some(1));
        assert_eq!(view.handle_edges(), Some([rects[0], *rects.last().expect("last rect")]));

        let start_page_2 = TextPos::new(2, 0);
        let empty_end = Selection { anchor_start: a, anchor_end: a, focus: start_page_2, granularity: Granularity::Char };
        view.selection = Some(empty_end);
        let rects = view.selected_rects();
        assert_eq!(rects.last().map(|r| r.0), Some(1));
        assert_eq!(view.handle_edges(), Some([rects[0], *rects.last().expect("last rect")]));
    }
}
