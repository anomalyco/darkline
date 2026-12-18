use super::*;
use reader_core::layers::FlatLayerKind;
use reader_core::{LinkTarget, OutlineItem};

fn inside(r: [f32; 4], p: Point) -> bool {
    p.x >= r[0] && p.x <= r[2] && p.y >= r[1] && p.y <= r[3]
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
        let target = {
            let Some(doc) = self.doc.as_ref() else {
                return false;
            };
            doc.links(page).iter().rev().find(|link| inside(link.rect, p)).map(|link| link.target.clone())
        };
        match target {
            Some(LinkTarget::Page { page, top }) => {
                self.goto(page);
                if let Some(top) = top {
                    let at = self.layout.to_view(page, Point::new(0.0, top));
                    self.scroll[1] = at.y;
                    self.pan(0., 0.);
                }
                true
            }
            Some(LinkTarget::Uri(url)) if safe_http(&url) => {
                self.request(Request::External(url));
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
        snap.flatten()
            .into_iter()
            .filter_map(|row| match row.kind {
                FlatLayerKind::Group(id) => {
                    let visible = !snap.inactive.contains(&id);
                    let name = snap.catalog.group(id)?.name.clone();
                    Some((name, visible, row.depth))
                }
                FlatLayerKind::Label(_) => None,
            })
            .collect()
    }

    pub(super) fn toggle_layer(&mut self, index: usize) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let id = doc.layer_snapshot().and_then(|snap| {
            snap.flatten()
                .into_iter()
                .filter_map(|row| match row.kind {
                    FlatLayerKind::Group(id) => Some(id),
                    FlatLayerKind::Label(_) => None,
                })
                .nth(index)
        });
        if let Some(id) = id
            && let Some(snap) = doc.layer_snapshot()
        {
            doc.set_layer_visible(id, snap.inactive.contains(&id));
        }
    }
}
