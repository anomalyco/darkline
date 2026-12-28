use super::*;
use std::sync::{OnceLock, Weak};

#[derive(Default)]
pub(super) struct Search {
    hits: Vec<Hit>,
    current: usize,
    /// The active incremental query, kept so an unresolved page whose OCR layer changed
    /// in place can re-find its matches instead of resolving stale byte offsets.
    query: Option<reader_core::Query>,
    pending: Option<(reader_core::Query, usize)>,
}

struct Hit {
    page: usize,
    /// The match on its page, kept until its rectangles are first needed. Hits from the
    /// parallel search carry their rectangles already.
    range: Option<reader_core::TextMatch>,
    /// The page's OCR layer when `range` was found, if any; `Document::set_ocr` replaces
    /// the `Arc` in place and can shift byte offsets on a page with native text.
    ocr: Option<Weak<reader_core::OcrPage>>,
    rects: OnceLock<Vec<Rect>>,
}

impl Hit {
    fn from_rects(page: usize, rects: Vec<Rect>) -> Self {
        Self { page, range: None, ocr: None, rects: OnceLock::from(rects) }
    }
    fn from_match(page: usize, range: reader_core::TextMatch, ocr: Option<Weak<reader_core::OcrPage>>) -> Self {
        Self { page, range: Some(range), ocr, rects: OnceLock::new() }
    }
    fn ocr_matches(&self, current: &Option<Arc<reader_core::OcrPage>>) -> bool {
        match (&self.ocr, current) {
            (None, None) => true,
            (Some(old), Some(cur)) => old.upgrade().is_some_and(|old| Arc::ptr_eq(&old, cur)),
            _ => false,
        }
    }
}

impl Search {
    /// Start a search: previous hits go, and `search_tick` walks the document in slices
    /// from here. An input edit replaces this cursor, including any unfinished work. No
    /// callback from an old query or a closed document can publish a result.
    fn begin(&mut self, query: Option<reader_core::Query>) {
        self.query = query.clone();
        self.pending = query.map(|q| (q, 0));
        self.hits.clear();
        self.current = 0;
    }

    fn step(&mut self, forward: bool) -> bool {
        if self.hits.is_empty() {
            return false;
        }
        let n = self.hits.len();
        self.current = if forward { (self.current + 1) % n } else { (self.current + n - 1) % n };
        true
    }

    pub(super) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn count(&self) -> String {
        if self.pending.is_some() && self.hits.is_empty() {
            String::new()
        } else if self.hits.is_empty() {
            reader_i18n::t::mobile_no_matches().to_string()
        } else {
            reader_i18n::t::mobile_match_count(self.current + 1, self.hits.len())
        }
    }
    pub(super) fn no_hits(&self) -> bool {
        self.hits.is_empty()
    }
    fn current(&self) -> Option<&Hit> {
        self.hits.get(self.current)
    }
}

impl MobileView {
    pub fn search_pending(&self) -> bool {
        self.search.is_pending()
    }

    pub(super) fn find_input(&mut self) {
        // Every platform walks the document in slices from `search_tick`, driven by the
        // host's poll loop, so a keystroke never searches the whole document on the UI
        // thread. The first slice centres the first hit, as the browser path always has.
        let query = reader_core::Query::new(self.input.text.trim(), Default::default()).ok();
        self.search.begin(query);
    }

    // Walk the index a page at a time, returning to the host as soon as the slice ends
    // or the first hit is ready. While a search is pending, `poll` wakes at once, so
    // the walk keeps advancing on every platform without a search thread.
    pub(super) fn search_tick(&mut self) -> bool {
        self.search_tick_with_budget(std::time::Duration::from_millis(2))
    }

    /// One slice of the incremental search. Returns whether the view changed visibly: new
    /// hits arrived or the walk finished (so "No matches" can replace the empty count).
    /// A zero-hit slice that leaves work pending does not force a rebuild.
    fn search_tick_with_budget(&mut self, budget: std::time::Duration) -> bool {
        let Some((query, mut page)) = self.search.pending.take() else { return false };
        let before = self.search.hits.len();
        let Some(doc) = self.doc.as_ref() else {
            return true;
        };
        let count = doc.page_count();
        let start = rune::time::now();
        let first = self.search.hits.is_empty();
        const LIMIT: usize = 10_000;
        while page < count && self.search.hits.len() < LIMIT {
            let ocr = doc.ocr_page(page).as_ref().map(Arc::downgrade);
            if let Ok((_, ranges)) = doc.find_on_page(page, &query, LIMIT - self.search.hits.len()) {
                self.search.hits.extend(ranges.into_iter().map(|range| Hit::from_match(page, range, ocr.clone())));
            }
            page += 1;
            if (first && !self.search.hits.is_empty()) || start.elapsed() >= budget {
                break;
            }
        }
        if page < count && self.search.hits.len() < LIMIT {
            self.search.pending = Some((query, page));
        }
        if first && !self.search.hits.is_empty() {
            self.center_hit();
        }
        self.search.hits.len() != before || self.search.pending.is_none()
    }

    pub fn find(&mut self, query: &str) {
        // Programmatic callers (hosts, tests) expect complete results, so use the
        // parallel, indexed search directly instead of the sliced per-keystroke walk.
        self.search.begin(None);
        let Some(doc) = self.doc.as_ref() else { return };
        const LIMIT: usize = 10_000;
        let hits = &mut self.search.hits;
        let _ = doc.search(
            query.trim(),
            Default::default(),
            0..doc.page_count(),
            &reader_core::CancelToken::new(),
            |page, found| {
                let room = LIMIT.saturating_sub(hits.len());
                hits.extend(found.into_iter().take(room).map(|h| Hit::from_rects(page, h.rects)));
                hits.len() < LIMIT
            },
        );
        self.center_hit();
    }

    pub fn step_hit(&mut self, forward: bool) {
        if self.search.step(forward) {
            self.center_hit();
        }
    }

    /// Resolve the rectangles of every hit on `page`, once. Called only for a page whose
    /// hits are drawn or whose first hit is centred, so the walk itself never fills the
    /// text cache and evicts the pages the reader is looking at.
    fn resolve_hit_page(&self, page: usize) {
        let Some(doc) = self.doc.as_ref() else { return };
        let hits = &self.search.hits;
        if hits.is_empty() {
            return;
        }
        let start = hits.partition_point(|h| h.page < page);
        let end = start + hits[start..].iter().take_while(|h| h.page == page).count();
        let unresolved: Vec<usize> = (start..end).filter(|&i| hits[i].rects.get().is_none()).collect();
        if unresolved.is_empty() {
            return;
        }
        let cur_ocr = doc.ocr_page(page);
        let stale = unresolved.iter().any(|&i| !hits[i].ocr_matches(&cur_ocr));
        let matches: Vec<reader_core::TextMatch> = if stale {
            self.search
                .query
                .as_ref()
                .and_then(|q| doc.find_on_page(page, q, end - start).ok())
                .map(|(_, ranges)| ranges)
                .unwrap_or_default()
        } else {
            unresolved.iter().filter_map(|&i| hits[i].range).collect()
        };
        if !matches.is_empty()
            && (stale || matches.len() == unresolved.len())
            && let Ok(resolved) = doc.resolve_matches(page, &matches)
            && resolved.len() == matches.len()
        {
            if stale {
                for &i in &unresolved {
                    let rects = resolved.get(i - start).map(|h| h.rects.clone()).unwrap_or_default();
                    let _ = hits[i].rects.set(rects);
                }
            } else {
                for (&i, h) in unresolved.iter().zip(resolved) {
                    let _ = hits[i].rects.set(h.rects);
                }
            }
            return;
        }
        // A failed `resolve_matches` (or a concurrent text-layer mismatch) must not retry
        // once per hit, because `Document::text_page` does not cache failed builds.
        for &i in &unresolved {
            let _ = hits[i].rects.set(Vec::new());
        }
    }

    pub(super) fn hit_rects(&self, page: usize) -> Vec<(Rect, bool)> {
        if self.search.hits.is_empty() {
            return Vec::new();
        }
        self.resolve_hit_page(page);
        let hits = &self.search.hits;
        // The search walks pages in order, so hits are sorted by page: skip straight to
        // this page instead of scanning all hits for every visible page on every rebuild.
        let start = hits.partition_point(|h| h.page < page);
        let mut out = Vec::new();
        for (offset, hit) in hits[start..].iter().enumerate() {
            if hit.page != page {
                break;
            }
            let active = start + offset == self.search.current;
            if let Some(rects) = hit.rects.get() {
                out.extend(rects.iter().map(|r| (*r, active)));
            }
        }
        out
    }

    fn center_hit(&mut self) {
        let Some(hit) = self.search.current() else { return };
        let page = hit.page;
        self.resolve_hit_page(page);
        let Some(first) = self.search.hits.get(self.search.current).and_then(|h| h.rects.get()).and_then(|r| r.first().copied()) else {
            self.goto(page);
            return;
        };
        let p = Point::new((first.x0 + first.x1) * 0.5, (first.y0 + first.y1) * 0.5);
        let v = self.layout.to_view(page, p);
        self.scroll[0] = (v.x - self.viewport[0] * 0.5).max(0.0);
        self.scroll[1] = (v.y - self.viewport[1] * 0.5).max(0.0);
        self.pan(0., 0.);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(text: &str) -> String {
        format!("BT /F1 20 Tf 56 300 Td ({text}) Tj ET")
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

    fn start_search(view: &mut MobileView, query: &str) {
        view.input = rune::TextEdit::new(query);
        view.find_input();
    }

    fn drain(view: &mut MobileView) {
        for _ in 0..10_000 {
            if !view.search_pending() {
                return;
            }
            view.search_tick_with_budget(std::time::Duration::ZERO);
        }
        panic!("search did not settle");
    }

    #[test]
    fn search_tick_reports_changes_only_on_hits_or_completion() {
        let contents: Vec<String> = (0..60).map(|i| content(if i == 10 { "Needle" } else { "Other" })).collect();
        let mut view = view_with_pdf(&contents);
        start_search(&mut view, "Needle");
        assert!(view.search_pending());
        assert!(view.search.count().is_empty());
        let mut changed_on = Vec::new();
        let mut page = 0;
        while view.search_pending() {
            if view.search_tick_with_budget(std::time::Duration::ZERO) {
                changed_on.push(page);
            }
            page += 1;
            assert!(page < 100, "search walk did not finish");
        }
        assert_eq!(changed_on, vec![10, 59]);
        assert!(!view.search.no_hits());
    }

    #[test]
    fn search_tick_marks_completion_without_hits() {
        let contents: Vec<String> = (0..3).map(|_| content("Other")).collect();
        let mut view = view_with_pdf(&contents);
        start_search(&mut view, "Missing");
        assert!(view.search_pending());
        assert!(!view.search_tick_with_budget(std::time::Duration::ZERO));
        assert!(view.search_pending());
        assert!(!view.search_tick_with_budget(std::time::Duration::ZERO));
        assert!(view.search_pending());
        assert!(view.search_tick_with_budget(std::time::Duration::ZERO));
        assert!(!view.search_pending());
        assert!(view.search.no_hits());
        assert!(!view.search.count().is_empty());
    }

    #[test]
    fn search_tick_does_not_evict_cached_text_pages() {
        let contents: Vec<String> = (0..60).map(|_| content("Sample text")).collect();
        let mut view = view_with_pdf(&contents);
        let doc = view.doc.as_ref().expect("document").clone();
        let cached = doc.text_page(0).expect("page 0 text");
        start_search(&mut view, "Sample");
        drain(&mut view);
        assert!(view.search.hits.len() >= 60);
        assert!(Arc::ptr_eq(&cached, &doc.text_page(0).expect("page 0 text")), "search_tick evicted a cached page");
    }

    #[test]
    fn hit_rects_match_find_results() {
        let contents: Vec<String> = (0..4).map(|i| content(if i % 2 == 0 { "Sample text" } else { "Other words" })).collect();
        let mut view = view_with_pdf(&contents);
        let doc = view.doc.as_ref().expect("document").clone();
        start_search(&mut view, "Sample");
        drain(&mut view);
        let mut direct = view_with_pdf(&contents);
        direct.find("Sample");
        assert!(!direct.search_pending());
        assert!(!view.search_pending());
        for page in 0..4 {
            assert_eq!(view.hit_rects(page), direct.hit_rects(page));
        }
        let expected = doc.text_page(0).expect("page 0 text").find("Sample", Default::default());
        let rects: Vec<Rect> = view.hit_rects(0).into_iter().map(|(r, _)| r).collect();
        assert_eq!(rects, expected[0].rects);
    }

    #[test]
    fn find_returns_complete_results_synchronously() {
        let contents: Vec<String> = (0..60).map(|i| content(if i % 3 == 0 { "Sample text" } else { "Other words" })).collect();
        let mut sync = view_with_pdf(&contents);
        sync.find("Sample");
        assert!(!sync.search_pending());
        let mut sliced = view_with_pdf(&contents);
        start_search(&mut sliced, "Sample");
        drain(&mut sliced);
        assert!(!sliced.search_pending());
        assert_eq!(sync.search.hits.len(), 20);
        assert_eq!(sync.search.hits.len(), sliced.search.hits.len());
        for page in 0..60 {
            assert_eq!(sync.hit_rects(page), sliced.hit_rects(page));
        }
        sync.find("");
        assert!(!sync.search_pending());
        assert!(sync.search.no_hits());
        assert!(sync.hit_rects(0).is_empty());
        sync.find("   ");
        assert!(!sync.search_pending());
        assert!(sync.search.no_hits());
        sync.find("This string is absent");
        assert!(!sync.search_pending());
        assert!(sync.search.no_hits());
        sync.find("Sample");
        assert_eq!(sync.search.hits.len(), 20);
        sync.find("");
        assert!(sync.search.hits.is_empty());
    }

    #[test]
    fn lazy_hit_rects_refind_after_ocr_shifts_page_offsets() {
        let contents = vec![content("Note"), "BT /F1 20 Tf 56 40 Td (Note 2) Tj ET".to_string()];
        let mut view = view_with_pdf(&contents);
        let doc = view.doc.as_ref().expect("document").clone();
        start_search(&mut view, "Note");
        drain(&mut view);
        assert_eq!(view.search.hits.len(), 2);
        // Page 1 is still unresolved (only page 0 was centred). Insert an OCR line above the
        // native footer so "Note 2" shifts past byte 0.
        let ocr = reader_core::OcrPage {
            lines: vec![reader_core::OcrLine {
                words: vec![reader_core::OcrWord {
                    text: "Confidential".into(),
                    quad: reader_core::Quad::from_rect(Rect::new(56., 40., 220., 60.)),
                    confidence: 1.0,
                }],
                ..Default::default()
            }],
            engine: "test".into(),
            regions: Vec::new(),
            ms: 0.0,
        };
        doc.set_ocr(1, ocr).expect("set ocr");
        let expected = doc.text_page(1).expect("page 1 text").find("Note", Default::default());
        assert_eq!(expected.len(), 1);
        let got: Vec<Rect> = view.hit_rects(1).into_iter().map(|(r, _)| r).collect();
        assert_eq!(got, expected[0].rects, "resolved stale pre-OCR byte offset");
    }
}
