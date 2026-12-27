use super::*;

#[derive(Default)]
pub(super) struct Search {
    hits: Vec<Hit>,
    current: usize,
    pending: Option<(reader_core::Query, usize)>,
}

struct Hit {
    page: usize,
    rects: Vec<Rect>,
}

impl Search {
    /// Start a search: previous hits go, and `search_tick` walks the document in slices
    /// from here. An input edit replaces this cursor, including any unfinished work. No
    /// callback from an old query or a closed document can publish a result.
    fn begin(&mut self, query: Option<reader_core::Query>) {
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
        let Some((query, mut page)) = self.search.pending.take() else { return false };
        let Some(doc) = &self.doc else { return false };
        let start = rune::time::now();
        let first = self.search.hits.is_empty();
        const LIMIT: usize = 10_000;
        while page < doc.page_count() && self.search.hits.len() < LIMIT {
            if let Ok((_, ranges)) = doc.find_on_page(page, &query, LIMIT - self.search.hits.len())
                && !ranges.is_empty()
                && let Ok(hits) = doc.resolve_matches(page, &ranges)
            {
                self.search.hits.extend(hits.into_iter().map(|h| Hit { page, rects: h.rects }));
            }
            page += 1;
            if (first && !self.search.hits.is_empty()) || start.elapsed() >= std::time::Duration::from_millis(2) {
                break;
            }
        }
        if page < doc.page_count() && self.search.hits.len() < LIMIT {
            self.search.pending = Some((query, page));
        }
        if first && !self.search.hits.is_empty() {
            self.center_hit();
        }
        true
    }

    pub fn find(&mut self, query: &str) {
        // Programmatic callers (hosts, tests) expect complete results, so drain the same
        // sliced walk here; the per-keystroke path (`find_input`) never blocks like this.
        let query = reader_core::Query::new(query.trim(), Default::default()).ok();
        self.search.begin(query);
        while self.search.pending.is_some() && self.search_tick() {}
        self.center_hit();
    }

    pub fn step_hit(&mut self, forward: bool) {
        if self.search.step(forward) {
            self.center_hit();
        }
    }

    pub(super) fn hit_rects(&self, page: usize) -> Vec<(Rect, bool)> {
        let hits = &self.search.hits;
        if hits.is_empty() {
            return Vec::new();
        }
        // The search walks pages in order, so hits are sorted by page: skip straight to
        // this page instead of scanning all hits for every visible page on every rebuild.
        let start = hits.partition_point(|h| h.page < page);
        let mut out = Vec::new();
        for (offset, hit) in hits[start..].iter().enumerate() {
            if hit.page != page {
                break;
            }
            let active = start + offset == self.search.current;
            out.extend(hit.rects.iter().map(|r| (*r, active)));
        }
        out
    }

    fn center_hit(&mut self) {
        let (page, first) = match self.search.current() {
            Some(hit) => (hit.page, hit.rects.first().copied()),
            None => return,
        };
        let Some(first) = first else {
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
