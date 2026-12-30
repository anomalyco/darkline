use super::*;
use reader_core::layers::FlatLayerKind;
use reader_core::{LinkTarget, OutlineItem};

fn bounds(r: [f32; 4]) -> (f32, f32, f32, f32) {
    (r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3]))
}

fn inside(r: [f32; 4], p: Point) -> bool {
    let (x0, y0, x1, y1) = bounds(r);
    p.x >= x0 && p.x <= x1 && p.y >= y0 && p.y <= y1
}

/// Distance from `p` to a link's edge, and to its middle.
fn distance(r: [f32; 4], p: Point) -> (f32, f32) {
    let (x0, y0, x1, y1) = bounds(r);
    let dx = (x0 - p.x).max(p.x - x1).max(0.0);
    let dy = (y0 - p.y).max(p.y - y1).max(0.0);
    (dx.hypot(dy), (p.x - (x0 + x1) * 0.5).hypot(p.y - (y0 + y1) * 0.5))
}

fn safe_http(url: &str) -> bool {
    let bytes = url.as_bytes();
    let rest = if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://") {
        &url[7..]
    } else if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://") {
        &url[8..]
    } else {
        return false;
    };
    !rest.is_empty() && !rest.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
}

impl MobileView {
    pub(super) fn activate_link(&mut self, page: usize, p: Point) -> bool {
        let targets = {
            let Some(doc) = self.doc.as_ref() else {
                return false;
            };
            let links = doc.links(page);
            let link = links.iter().rev().find(|link| inside(link.rect, p)).or_else(|| {
                let pad = 22.0 / self.zoom().max(f32::EPSILON);
                let mut best: Option<(f32, f32, usize)> = None;
                for (i, link) in links.iter().enumerate().rev() {
                    let (x0, y0, x1, y1) = bounds(link.rect);
                    if p.x < x0 - pad || p.x > x1 + pad || p.y < y0 - pad || p.y > y1 + pad {
                        continue;
                    }
                    let (gap, mid) = distance(link.rect, p);
                    if best.is_none_or(|(b, m, _)| gap < b || (gap == b && mid < m)) {
                        best = Some((gap, mid, i));
                    }
                }
                best.map(|(_, _, i)| &links[i])
            });
            let Some(link) = link else {
                return false;
            };
            std::iter::once(&link.target).chain(&link.next).cloned().collect::<Vec<_>>()
        };
        let mut handled = false;
        for target in targets {
            handled |= self.follow_target(target);
        }
        handled
    }

    /// Follow the link at `PageSemantics::links[index]` on `page`, as an assistive click does.
    pub(super) fn activate_link_index(&mut self, page: usize, index: usize) -> bool {
        let targets = {
            let Some(doc) = self.doc.as_ref() else {
                return false;
            };
            let Ok(semantics) = doc.page_semantics(page) else {
                return false;
            };
            let Some(link) = semantics.links.get(index) else {
                return false;
            };
            std::iter::once(&link.target).chain(&link.next).cloned().collect::<Vec<_>>()
        };
        let mut handled = false;
        for target in targets {
            handled |= self.follow_target(target);
        }
        handled
    }

    pub(super) fn follow_target(&mut self, target: LinkTarget) -> bool {
        match target {
            LinkTarget::Page { page, top } => {
                if page >= self.layout.len() {
                    return true;
                }
                self.goto(page);
                if let Some(top) = top {
                    let at = self.layout.to_view(page, Point::new(0.0, top));
                    self.scroll[1] = (at.y - 64.0 - self.insets[0]).max(0.0);
                    self.pan(0., 0.);
                }
                true
            }
            LinkTarget::Uri(url) if safe_http(&url) => {
                self.request(Request::External(url));
                true
            }
            LinkTarget::SetOcgState(action) => {
                let changed = self.doc.as_ref().is_some_and(|doc| doc.apply_set_ocg_state(&action));
                if changed {
                    self.flow = None;
                    self.thumbs.clear();
                    self.search = Default::default();
                }
                true
            }
            LinkTarget::Named(action) => {
                if let Some(page) = action.target_page(self.page(), self.layout.len()) {
                    self.goto(page);
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn outline(&self) -> Vec<(String, usize)> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let items = doc.outline();
        let mut flat = Vec::new();
        OutlineItem::walk(&items, &mut flat, 0);
        flat.into_iter().filter_map(|(_, item)| item.page.map(|page| (item.title.clone(), page))).collect()
    }

    pub(super) fn layer_rows(&self) -> Vec<(String, bool, usize)> {
        let Some(doc) = self.doc.as_ref() else {
            return Vec::new();
        };
        let Some(snap) = doc.layer_snapshot() else {
            return Vec::new();
        };
        let mut n = 0;
        let mut rows = Vec::new();
        for row in snap.flatten() {
            let FlatLayerKind::Group(id) = row.kind else { continue };
            n += 1;
            let name = snap
                .catalog
                .group(id)
                .map(|g| g.name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| reader_i18n::t::mobile_layer_unnamed(n));
            rows.push((name, snap.is_visible(id), row.depth));
        }
        rows
    }

    pub(super) fn toggle_layer(&mut self, index: usize) {
        let changed = {
            let Some(doc) = self.doc.as_ref() else {
                return;
            };
            let Some(snap) = doc.layer_snapshot() else {
                return;
            };
            let Some(id) = snap
                .flatten()
                .into_iter()
                .filter_map(|row| match row.kind {
                    FlatLayerKind::Group(id) => Some(id),
                    FlatLayerKind::Label(_) => None,
                })
                .nth(index)
            else {
                return;
            };
            matches!(doc.set_layer_visible(id, !snap.is_visible(id)), reader_core::layers::LayerToggleResult::Changed { .. })
        };
        if changed {
            self.flow = None;
            self.thumbs.clear();
            self.search = Default::default();
        }
    }
}
