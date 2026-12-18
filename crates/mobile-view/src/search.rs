use super::*;

#[derive(Default)]
pub(super) struct Search {
    hits: Vec<Hit>,
    current: usize,
}

struct Hit {
    page: usize,
    rects: Vec<Rect>,
}

impl Search {
    fn find(&mut self, doc: Option<&Document>, query: &str) {
        self.hits.clear();
        self.current = 0;
        let Some(doc) = doc else { return };
        let query = query.trim();
        if query.is_empty() {
            return;
        }
        let _ = doc.search(query, Default::default(), 0..doc.page_count(), &reader_core::CancelToken::new(), |page, hits| {
            self.hits.extend(hits.into_iter().map(|h| Hit { page, rects: h.rects }));
            self.hits.len() < 10000
        });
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
        if self.hits.is_empty() {
            reader_i18n::t::mobile_no_matches().to_string()
        } else {
            reader_i18n::t::mobile_match_count(self.current + 1, self.hits.len())
        }
    }
    fn current(&self) -> Option<&Hit> {
        self.hits.get(self.current)
    }
}

impl MobileView {
    pub fn find(&mut self, query: &str) {
        self.search.find(self.doc.as_ref(), query);
        self.center_hit();
    }

    pub fn step_hit(&mut self, forward: bool) {
        if self.search.step(forward) {
            self.center_hit();
        }
    }

    pub(super) fn hit_rects(&self, page: usize) -> Vec<(Rect, bool)> {
        let mut out = Vec::new();
        for (i, hit) in self.search.hits.iter().enumerate() {
            if hit.page != page {
                continue;
            }
            let active = i == self.search.current;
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
