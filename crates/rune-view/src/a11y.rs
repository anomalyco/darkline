//! Invisible, pointer-transparent semantic accessibility overlay for PDF pages.
//!
//! Every overlay node is a plain Rune element with a semantic role, a label/description, and
//! non-visual absolute bounds: no fill, border, pixels, text, icon, pointer handler, keyboard
//! focusability, link href or hit box. Rune emits zero GPU draw calls for it and skips it in
//! mouse/touch/wheel hover and hit testing. Links advertise delegated `Action::Click` through
//! `El::a11y_actions` and are activated by the enclosing `El::on_a11y_action` handler.
//!
//! Known Rune `bbbf8f0` web-mirror limitation: `.role("paragraph")` without `text_spec` and
//! delegated `.role("link")` without `href` or `on_press` are not emitted by Rune's web DOM
//! mirror yet (they are present in the native accessibility tree).

use reader_core::a11y::{SemanticNode, SemanticRole};
use reader_core::{Document, Rect};
use rune::a11y::Action;
use rune::{El, Tx, el};

/// At most this many visible pages per pane carry a semantic overlay.
pub const MAX_A11Y_PAGES: usize = 4;

/// Minimum accessible target size in view points for interactive overlay nodes (links).
pub const MIN_LINK_TARGET: f32 = 24.0;

/// The overlay region key for one page: `page-a11y-{page}`.
pub fn page_key(page: usize) -> String {
    format!("page-a11y-{page}")
}

/// The overlay region key for one page within `scope`: `page-a11y-{page}` when empty,
/// `{scope}-page-a11y-{page}` otherwise.
pub fn page_key_scoped(scope: &str, page: usize) -> String {
    let key = page_key(page);
    if scope.is_empty() { key } else { format!("{scope}-{key}") }
}

/// The page index of an overlay region key made by [`page_key`].
pub fn parse_page_key(key: &str) -> Option<usize> {
    key.strip_prefix("page-a11y-")?.parse().ok()
}

/// The page index of a scoped overlay region key made by [`page_key_scoped`].
pub fn parse_scoped_page_key(scope: &str, key: &str) -> Option<usize> {
    let rest = if scope.is_empty() { key } else { key.strip_prefix(scope)?.strip_prefix('-')? };
    parse_page_key(rest)
}

/// The overlay key for one link node: `a11y-{page}-link-{link}-{ordinal}`.
pub fn link_key(page: usize, link: usize, ordinal: usize) -> String {
    format!("a11y-{page}-link-{link}-{ordinal}")
}

/// The overlay key for one link node within `scope`.
pub fn link_key_scoped(scope: &str, page: usize, link: usize, ordinal: usize) -> String {
    let key = link_key(page, link, ordinal);
    if scope.is_empty() { key } else { format!("{scope}-{key}") }
}

/// The `(page, link_index)` of a link overlay key made by [`link_key`].
///
/// `link_index` indexes `PageSemantics::links` for `page`.
pub fn parse_link_key(key: &str) -> Option<(usize, usize)> {
    let rest = key.strip_prefix("a11y-")?;
    let mut parts = rest.split('-');
    let page = parts.next()?.parse().ok()?;
    if parts.next()? != "link" {
        return None;
    }
    let link = parts.next()?.parse().ok()?;
    Some((page, link))
}

/// The `(page, link_index)` of a scoped link overlay key made by [`link_key_scoped`].
pub fn parse_scoped_link_key(scope: &str, key: &str) -> Option<(usize, usize)> {
    let rest = if scope.is_empty() { key } else { key.strip_prefix(scope)?.strip_prefix('-')? };
    parse_link_key(rest)
}

/// Up to [`MAX_A11Y_PAGES`] pages in ascending order, preferring those closest to `active`.
pub fn limit_pages(pages: impl IntoIterator<Item = usize>, active: usize) -> Vec<usize> {
    let mut pages: Vec<usize> = pages.into_iter().collect();
    pages.sort_unstable();
    pages.dedup();
    if pages.len() > MAX_A11Y_PAGES {
        pages.sort_by_key(|&p| (p.abs_diff(active), p));
        pages.truncate(MAX_A11Y_PAGES);
        pages.sort_unstable();
    }
    pages
}

/// Build the memoized, invisible semantic overlay for one page.
///
/// `zoom` scales PDF page-space points to page-local view points; `page_w`/`page_h` are the
/// page element's size in view points. The page's `PageSemantics` are read only when the memo
/// misses (document id/layer generation/text epoch, page, zoom and page size changes).
///
/// The returned wrapper is keyed `page-a11y-{page}` (the memo key), has role `region`, and
/// delegates `Action::Click` on link descendants to `handler` with the target node's key.
/// `handler` must be independent of captured per-frame state (look state up through `S`).
pub fn page_overlay<S: 'static>(
    doc: &Document,
    page: usize,
    zoom: f32,
    page_w: f32,
    page_h: f32,
    label: String,
    handler: impl Fn(&mut S, &str, Action, &mut Tx) -> bool + 'static,
) -> El {
    page_overlay_scoped::<S>("", doc, page, zoom, page_w, page_h, label, handler)
}

/// Like [`page_overlay`], but keeps this view's memo and node keys under `scope` so two
/// embedded views in one window never share overlay keys. An empty `scope` gives the unscoped
/// keys of [`page_key`] and [`link_key`].
#[allow(clippy::too_many_arguments)]
pub fn page_overlay_scoped<S: 'static>(
    scope: &str,
    doc: &Document,
    page: usize,
    zoom: f32,
    page_w: f32,
    page_h: f32,
    label: String,
    handler: impl Fn(&mut S, &str, Action, &mut Tx) -> bool + 'static,
) -> El {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let page_w = if page_w.is_finite() && page_w > 0.0 { page_w } else { 0.0 };
    let page_h = if page_h.is_finite() && page_h > 0.0 { page_h } else { 0.0 };
    let label_hash = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        label.hash(&mut h);
        h.finish()
    };
    let version = (
        doc.id(),
        doc.layer_generation(),
        doc.text_epoch(),
        page,
        zoom.to_bits(),
        page_w.to_bits(),
        page_h.to_bits(),
        label_hash,
    );
    let scope = scope.to_string();
    let memo_key = page_key_scoped(&scope, page);
    rune::memo(memo_key, version, move || {
        build_page(&scope, doc, page, zoom, page_w, page_h, label, handler)
    })
}

#[allow(clippy::too_many_arguments)]
fn build_page<S: 'static>(
    scope: &str,
    doc: &Document,
    page: usize,
    zoom: f32,
    page_w: f32,
    page_h: f32,
    label: String,
    handler: impl Fn(&mut S, &str, Action, &mut Tx) -> bool + 'static,
) -> El {
    let label = if label.trim().is_empty() { (page + 1).to_string() } else { label };
    let mut root = el().absolute(0.0, 0.0).size(page_w, page_h).role("region").label(label);
    if let Ok(semantics) = doc.page_semantics(page) {
        let overlay = Overlay { scope, page, zoom, page_w, page_h };
        let mut ordinal = 0usize;
        for node in &semantics.nodes {
            if let Some(child) = overlay.node_el(node, 0.0, 0.0, &mut ordinal, TableCtx::default()) {
                root = root.child(child);
            }
        }
    }
    root.on_a11y_action(handler)
}

struct Overlay<'a> {
    scope: &'a str,
    page: usize,
    zoom: f32,
    page_w: f32,
    page_h: f32,
}

fn node_key(scope: &str, page: usize, ordinal: usize) -> String {
    if scope.is_empty() {
        format!("a11y-{page}-{ordinal}")
    } else {
        format!("{scope}-a11y-{page}-{ordinal}")
    }
}

#[derive(Clone, Copy, Default)]
struct TableCtx {
    row: Option<usize>,
    col: Option<usize>,
    rows: Option<usize>,
    cols: Option<usize>,
}

fn clean(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn role_name(role: SemanticRole) -> &'static str {
    match role {
        SemanticRole::Heading { .. } => "heading",
        SemanticRole::Paragraph => "paragraph",
        SemanticRole::Link => "link",
        SemanticRole::Figure => "figure",
        SemanticRole::List => "list",
        SemanticRole::ListItem => "listitem",
        SemanticRole::Table => "table",
        SemanticRole::Row => "row",
        SemanticRole::HeaderCell => "columnheader",
        SemanticRole::DataCell => "cell",
        SemanticRole::Group => "group",
    }
}

fn table_size(node: &SemanticNode) -> (usize, usize) {
    let mut rows = 0usize;
    let mut cols = 0usize;
    for child in &node.children {
        if child.role == SemanticRole::Row {
            rows += 1;
            let cells = child
                .children
                .iter()
                .filter(|c| matches!(c.role, SemanticRole::HeaderCell | SemanticRole::DataCell))
                .count();
            cols = cols.max(cells);
        }
    }
    (rows, cols)
}

impl Overlay<'_> {
    fn rect(&self, node: &SemanticNode) -> Option<(f32, f32, f32, f32)> {
        let r: &Rect = &node.rect;
        if !(r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite()) {
            return None;
        }
        let mut x0 = (r.x0.min(r.x1) * self.zoom).clamp(0.0, self.page_w);
        let mut y0 = (r.y0.min(r.y1) * self.zoom).clamp(0.0, self.page_h);
        let mut x1 = (r.x0.max(r.x1) * self.zoom).clamp(0.0, self.page_w);
        let mut y1 = (r.y0.max(r.y1) * self.zoom).clamp(0.0, self.page_h);
        if node.role == SemanticRole::Link {
            // Invisible a11y targets still need a comfortable, audit-clean target size.
            let cx = (x0 + x1) * 0.5;
            let cy = (y0 + y1) * 0.5;
            let w = (x1 - x0).max(MIN_LINK_TARGET).min(self.page_w);
            let h = (y1 - y0).max(MIN_LINK_TARGET).min(self.page_h);
            x0 = (cx - w * 0.5).clamp(0.0, (self.page_w - w).max(0.0));
            y0 = (cy - h * 0.5).clamp(0.0, (self.page_h - h).max(0.0));
            x1 = x0 + w;
            y1 = y0 + h;
        }
        let w = x1 - x0;
        let h = y1 - y0;
        (w > 0.0 && h > 0.0).then_some((x0, y0, w, h))
    }

    fn node_el(&self, node: &SemanticNode, parent_x: f32, parent_y: f32, ordinal: &mut usize, ctx: TableCtx) -> Option<El> {
        let this = *ordinal;
        *ordinal += 1;
        let role = role_name(node.role);
        let label = clean(node.label.as_deref());
        let key = match node.role {
            SemanticRole::Link => {
                let link = node.link? as usize;
                label?;
                link_key_scoped(self.scope, self.page, link, this)
            }
            _ => node_key(self.scope, self.page, this),
        };
        let (x0, y0, w, h) = self.rect(node)?;
        let mut e = el().key(key).absolute(x0 - parent_x, y0 - parent_y).size(w, h).role(role);
        if let Some(label) = label {
            e = e.label(label);
        }
        if let Some(description) = clean(node.description.as_deref()) {
            e = e.description(description);
        }
        match node.role {
            SemanticRole::Heading { level } => {
                e = e.level(u32::from(level.clamp(1, 6)));
            }
            SemanticRole::Link => {
                e = e.a11y_actions(&[Action::Click]);
            }
            _ => {
                e = e.a11y_actions(&[]);
            }
        }
        let mut table_rows = None;
        let mut table_cols = None;
        if node.role == SemanticRole::Table {
            let (rows, cols) = table_size(node);
            if rows > 0 {
                e = e.row_count(rows);
                table_rows = Some(rows);
            }
            if cols > 0 {
                e = e.column_count(cols);
                table_cols = Some(cols);
            }
        }
        if let Some(row) = ctx.row {
            e = e.row_index(row);
        }
        if let Some(col) = ctx.col {
            e = e.column_index(col);
        }

        let mut child_row = 0usize;
        let mut child_col = 0usize;
        for child in &node.children {
            let child_ctx = match node.role {
                SemanticRole::Table if child.role == SemanticRole::Row => {
                    child_row += 1;
                    TableCtx { row: Some(child_row), col: None, rows: table_rows, cols: table_cols }
                }
                SemanticRole::Table | SemanticRole::Row
                    if matches!(child.role, SemanticRole::HeaderCell | SemanticRole::DataCell) =>
                {
                    child_col += 1;
                    let row = ctx.row.or_else(|| (node.role == SemanticRole::Table).then_some(1));
                    TableCtx { row, col: Some(child_col), rows: ctx.rows.or(table_rows), cols: ctx.cols.or(table_cols) }
                }
                SemanticRole::Row => TableCtx { row: ctx.row, col: None, rows: ctx.rows, cols: ctx.cols },
                _ => TableCtx::default(),
            };
            if let Some(child_el) = self.node_el(child, x0, y0, ordinal, child_ctx) {
                e = e.child(child_el);
            }
        }
        Some(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_pages_are_capped() {
        assert_eq!(parse_page_key(&page_key(3)), Some(3));
        assert_eq!(parse_page_key("page-a11y-x"), None);
        let key = link_key(2, 7, 11);
        assert_eq!(key, "a11y-2-link-7-11");
        assert_eq!(parse_link_key(&key), Some((2, 7)));
        assert_eq!(parse_link_key("page-a11y-2"), None);
        assert_eq!(parse_link_key("a11y-2-nope-7-11"), None);

        let scoped = page_key_scoped("split-2", 3);
        assert_eq!(scoped, "split-2-page-a11y-3");
        assert_eq!(parse_scoped_page_key("split-2", &scoped), Some(3));
        assert_eq!(parse_scoped_page_key("split-1", &scoped), None);
        let scoped_link = link_key_scoped("split-2", 2, 7, 11);
        assert_eq!(scoped_link, "split-2-a11y-2-link-7-11");
        assert_eq!(parse_scoped_link_key("split-2", &scoped_link), Some((2, 7)));
        assert_eq!(parse_scoped_link_key("split-1", &scoped_link), None);

        let pages: Vec<usize> = (0..10).collect();
        assert_eq!(limit_pages(pages.clone(), 0), vec![0, 1, 2, 3]);
        assert_eq!(limit_pages(pages.clone(), 5), vec![3, 4, 5, 6]);
        assert_eq!(limit_pages(pages.clone(), 9), vec![6, 7, 8, 9]);
        assert_eq!(limit_pages([3usize, 3, 1], 0), vec![1, 3]);
    }
}