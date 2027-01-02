//! The Search sidebar panel: every match as a virtualized list of page badges and context
//! snippets. The document's search finds the matches across all cores; snippets for the pages
//! near the viewport are read lazily on a latest-wins lane and cached under a bounded, versioned
//! key so a stale hit or a closed document's document handle is never kept.

use crate::app::App;
use crate::edit::Panel;
use reader_core::{CancelToken, Document, Query, SearchOptions, SearchSnippet};
use reader_i18n::t;
use rune::{Align, El, GrowthSpec, Icon, Key, KeyEvent, ScrollSpec, TextHighlight, TextStyle, Tx, Waker, col, el, icon, row, text, text_input};
use rune_kit::{Button, ButtonVariant, IconButton, IconButtonVariant, Kit, ScrollBar};
use rune_theme_opencode::icons as ic;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

/// Characters of surrounding text on each side of a match in a snippet.
const CONTEXT_CHARS: usize = 40;
/// Estimated row height: a one-line page badge, up to two lines of snippet, and padding. Rune
/// measures the actual mounted heights once the rows lay out.
const ROW_H: f32 = 58.0;
/// Cached snippet pages kept at most, and the byte budget they share (always keeping the page
/// just inserted so a huge page is never discarded the moment it arrives).
const MAX_CACHED_PAGES: usize = 64;
const MAX_CACHED_BYTES: usize = 4 * 1024 * 1024;
/// Pages requested in one snippet batch around the visible rows. Without worker threads (the
/// browser build), one page runs per task so snippet extraction yields between frames.
#[cfg(feature = "threads")]
const MAX_BATCH_PAGES: usize = 24;
#[cfg(not(feature = "threads"))]
const MAX_BATCH_PAGES: usize = 1;

static ICON_CASE: Icon = Icon {
    name: "search-case",
    view: 16.0,
    body: r#"<path d="M2.5 12.5L5 3.5L7.5 12.5M3.4 9.2H6.6M13.2 7.4V12.5M13.2 8.6a2 2 0 1 0 0 3.7a2 2 0 1 0 0-3.7" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static ICON_WORD: Icon = Icon {
    name: "search-word",
    view: 16.0,
    body: r#"<path d="M3 3.8V12.2M13 3.8V12.2M5.5 10.4C6.5 8.4 7.3 8.4 8 10.4C8.7 8.4 9.5 8.4 10.5 10.4" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static ICON_REGEX: Icon = Icon {
    name: "search-regex",
    view: 16.0,
    body: r#"<path d="M4 11.1a.9.9 0 1 0 0 1.8a.9.9 0 1 0 0-1.8ZM10 4.2V9.8M7.6 5.6L12.4 8.4M12.4 5.6L7.6 8.4" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/><path d="M4 11.1a.9.9 0 1 0 0 1.8a.9.9 0 1 0 0-1.8Z" fill="currentColor"/>"#,
};

/// What the cached snippets and snippets worker belong to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    tab_id: u64,
    doc_id: u64,
    query: String,
    options: SearchOptions,
    epoch: u64,
}

/// One matching page's slice of the flattened result rows: pages are at most one entry each,
/// never one per match.
#[derive(Clone, Copy, Debug)]
struct PageSpan {
    page: usize,
    start: usize,
    end: usize,
}

fn build_spans(pages: &BTreeMap<usize, usize>) -> Vec<PageSpan> {
    let mut spans = Vec::with_capacity(pages.len());
    let mut start = 0;
    for (&page, &count) in pages {
        if count == 0 {
            continue;
        }
        spans.push(PageSpan { page, start, end: start + count });
        start += count;
    }
    spans
}

/// The page and its match index for flattened result row `row`.
fn hit_at(spans: &[PageSpan], row: usize) -> Option<(usize, usize)> {
    let i = spans.partition_point(|s| s.end <= row);
    let s = spans.get(i)?;
    (row >= s.start && row < s.end).then_some((s.page, row - s.start))
}

/// The flattened result row for match `k` on `page`.
#[cfg_attr(not(test), allow(dead_code))]
fn row_of(spans: &[PageSpan], page: usize, k: usize) -> Option<usize> {
    let i = spans.partition_point(|s| s.page < page);
    let s = spans.get(i)?;
    (s.page == page && k < s.end - s.start).then_some(s.start + k)
}

fn snippet_bytes(snippets: &[SearchSnippet]) -> usize {
    snippets.iter().map(|s| s.text.len() + std::mem::size_of::<SearchSnippet>()).sum()
}

/// The Search sidebar's cached snippets, visible rows and worker.
pub struct State {
    /// Bumped when the results or displayed document change, folding into the cache key.
    pub epoch: u64,
    key: Option<CacheKey>,
    spans: Arc<[PageSpan]>,
    spans_key: Option<CacheKey>,
    spans_total: usize,
    spans_pages: usize,
    spans_ver: u64,
    snippets: HashMap<usize, Arc<[SearchSnippet]>>,
    order: VecDeque<usize>,
    bytes: usize,
    /// Bumped whenever a page's snippets are inserted or the cache is cleared.
    pub snippet_ver: u64,
    pages_ver: u64,
    visible: Range<usize>,
    in_flight: HashSet<usize>,
    batch_gen: Arc<AtomicU64>,
    cancel: Option<CancelToken>,
    lane: Option<crate::background::Lane<(u64, Vec<usize>)>>,
    rx: Option<Receiver<(u64, usize, Vec<SearchSnippet>)>>,
    worker_id: u64,
    /// The row to scroll into view on the next poll: `(page, match index)`.
    pub reveal: Option<(usize, usize)>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            epoch: 0,
            key: None,
            spans: Arc::from([]),
            spans_key: None,
            spans_total: 0,
            spans_pages: 0,
            spans_ver: 0,
            snippets: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            snippet_ver: 0,
            pages_ver: 0,
            visible: 0..0,
            in_flight: HashSet::new(),
            batch_gen: Arc::new(AtomicU64::new(0)),
            cancel: None,
            lane: None,
            rx: None,
            worker_id: 0,
            reveal: None,
        }
    }
}

impl State {
    /// The results or the document changed: drop the snippets and stop the worker.
    pub fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.clear_cache();
    }

    /// The matching page counts changed: rebuild the flattened row spans next time.
    pub fn bump_pages(&mut self) {
        self.pages_ver = self.pages_ver.wrapping_add(1);
    }

    /// Drop everything, including the visible rows and any pending reveal.
    pub fn reset(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.clear_cache();
        self.visible = 0..0;
        self.reveal = None;
        self.pages_ver = self.pages_ver.wrapping_add(1);
    }

    fn stop_worker(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.batch_gen.fetch_add(1, Ordering::AcqRel);
        // Dropping the lane and receiver lets the worker thread finish and release its document.
        self.lane = None;
        self.rx = None;
        self.in_flight.clear();
        self.worker_id = self.worker_id.wrapping_add(1);
    }

    fn clear_cache(&mut self) {
        self.stop_worker();
        self.snippets.clear();
        self.order.clear();
        self.bytes = 0;
        self.key = None;
        self.spans = Arc::from([]);
        self.spans_key = None;
        self.spans_total = 0;
        self.spans_pages = 0;
        self.visible = 0..0;
        self.reveal = None;
        self.snippet_ver = self.snippet_ver.wrapping_add(1);
    }

    fn start_worker(&mut self, doc: Document, q: Query, waker: Option<Waker>) {
        self.worker_id = self.worker_id.wrapping_add(1);
        let wid = self.worker_id;
        let (tx, rx) = std::sync::mpsc::channel::<(u64, usize, Vec<SearchSnippet>)>();
        let cancel = CancelToken::new();
        let batch_gen = self.batch_gen.clone();
        let (c2, tx2) = (cancel.clone(), tx);
        let lane = crate::background::Lane::latest("search-snippets", move |(generation, pages): (u64, Vec<usize>)| -> bool {
            if c2.is_cancelled() {
                return false;
            }
            for page in pages {
                if c2.is_cancelled() {
                    return false;
                }
                if batch_gen.load(Ordering::Acquire) != generation {
                    break;
                }
                reader_core::memtag::set(reader_core::memtag::Tag::Index);
                let snips = doc.search_snippets(page, &q, CONTEXT_CHARS).unwrap_or_default();
                if tx2.send((wid, page, snips)).is_err() {
                    return false;
                }
                if let Some(w) = &waker {
                    w();
                }
            }
            true
        });
        if let Ok(lane) = lane {
            self.cancel = Some(cancel);
            self.lane = Some(lane);
            self.rx = Some(rx);
        }
    }

    fn insert_page(&mut self, page: usize, snippets: Vec<SearchSnippet>) {
        let bytes_in = snippet_bytes(&snippets);
        let arc: Arc<[SearchSnippet]> = Arc::from(snippets);
        if let Some(old) = self.snippets.remove(&page) {
            self.bytes = self.bytes.saturating_sub(snippet_bytes(&old));
            if let Some(i) = self.order.iter().position(|&p| p == page) {
                self.order.remove(i);
            }
        }
        self.snippets.insert(page, arc);
        self.order.push_back(page);
        self.bytes += bytes_in;
        // Never evict a page overlapping the visible window (or the page just inserted), or
        // `poll` would immediately re-request it in an eviction loop on dense/tall views.
        let mut checked = 0usize;
        let limit = self.order.len();
        while (self.snippets.len() > MAX_CACHED_PAGES || self.bytes > MAX_CACHED_BYTES) && self.snippets.len() > 1 && checked < limit {
            let Some(old) = self.order.pop_front() else { break };
            checked += 1;
            if old == page || self.page_is_visible(old) {
                self.order.push_back(old);
                continue;
            }
            if let Some(v) = self.snippets.remove(&old) {
                self.bytes = self.bytes.saturating_sub(snippet_bytes(&v));
            }
        }
        self.snippet_ver = self.snippet_ver.wrapping_add(1);
    }

    fn page_is_visible(&self, page: usize) -> bool {
        if self.spans.is_empty() {
            return false;
        }
        let range = if self.visible.is_empty() {
            0..self.spans_total.min(20)
        } else {
            let a = self.visible.start.min(self.spans_total);
            let b = self.visible.end.min(self.spans_total);
            if a >= b { 0..self.spans_total.min(20) } else { a..b }
        };
        let idx = self.spans.partition_point(|sp| sp.page < page);
        self.spans.get(idx).is_some_and(|sp| sp.page == page && sp.start < range.end && sp.end > range.start)
    }

    /// The snippets cached for `page`, only when they belong to this exact tab, document, query
    /// and options.
    pub fn snippet_for(&self, tab_id: u64, doc_id: u64, query: &str, options: SearchOptions, page: usize, k: usize) -> Option<&SearchSnippet> {
        let key = self.key.as_ref()?;
        if key.tab_id != tab_id || key.doc_id != doc_id || key.query != query || key.options != options {
            return None;
        }
        self.snippets.get(&page).and_then(|v| v.get(k))
    }

    pub fn cached_snippet(&self, page: usize, k: usize) -> Option<&SearchSnippet> {
        self.snippets.get(&page).and_then(|v| v.get(k))
    }

    pub fn cached_page_count(&self) -> usize {
        self.snippets.len()
    }
}

/// Whether the Search panel is the active sidebar panel of a document tab not in Reading mode.
pub fn shows(s: &App) -> bool {
    s.edit.panel == Panel::Search && s.tab().is_some_and(|t| t.doc.is_some() && !t.reading.on)
}

/// Whether the Search panel is actually on screen.
pub fn visible(s: &App) -> bool {
    crate::chrome::sidebar_open(s) && shows(s)
}

/// Keep the sidebar's search field in step with the active tab's search query, and drop the
/// cached snippets/worker when the active tab or its document changed.
pub fn sync_input(s: &mut App) {
    if s.tabs.is_empty() {
        if s.search_sidebar.key.is_some() || s.search_sidebar.spans_key.is_some() || s.search_sidebar.lane.is_some() || s.search_sidebar.cancel.is_some() {
            s.search_sidebar.reset();
        }
        if !s.search_edit.text.is_empty() {
            s.search_edit = rune::TextEdit::new("");
        }
        return;
    }
    let q = s.tab().map_or_else(String::new, |tab| tab.search.next.as_ref().map_or(&tab.search.query, |(n, _)| &n.query).clone());
    if s.search_edit.text != q {
        s.search_edit = rune::TextEdit::new(q);
    }
    let tab_id = s.tab().map(|t| t.id);
    let changed_tab = s.search_sidebar.key.as_ref().or(s.search_sidebar.spans_key.as_ref()).is_some_and(|k| Some(k.tab_id) != tab_id);
    let no_doc = s.tab().is_none_or(|t| t.doc.is_none());
    if changed_tab || no_doc {
        s.search_sidebar.clear_cache();
    }
}

/// Open the Search panel in the sidebar, focused in its field.
pub fn open(s: &mut App, tx: &mut Tx) {
    if crate::overlay::active(s) || s.tab().is_none_or(|t| t.doc.is_none() || t.reading.on) {
        return;
    }
    s.stop_key_scroll();
    crate::edit::show_panel(s, Panel::Search);
    sync_input(s);
    s.search_sidebar.reveal = s.tab().and_then(|t| t.search.current);
    tx.focus_when_shown("search-sidebar-input", false);
}

/// Toggle the Search panel from the Find bar's show-all button without stealing focus.
pub fn toggle_from_find(s: &mut App, _tx: &mut Tx) {
    if visible(s) {
        crate::edit::toggle_sidebar(s);
    } else {
        crate::edit::show_panel(s, Panel::Search);
        sync_input(s);
        s.search_sidebar.reveal = s.tab().and_then(|t| t.search.current);
    }
}

/// Clear the query and its results.
pub fn clear(s: &mut App) {
    s.search_edit = rune::TextEdit::new("");
    crate::edit::replace::dismiss(s);
    s.start_search(String::new());
}

/// The page badge a result row shows: the file's page label with the page number when the label
/// differs from the number, else the page number.
pub fn page_badge(doc: &Document, page: usize) -> String {
    let n = page + 1;
    if let Some(lbl) = doc.page_label(page) {
        let l = lbl.trim();
        let num = n.to_string();
        if !l.is_empty() && l != num {
            return format!("{} ({})", t::page_n(l), n);
        }
    }
    t::page_n(n)
}

pub fn row_key(page: usize, k: usize) -> String {
    format!("sr-{page}-{k}")
}

fn desired_key(s: &App) -> Option<CacheKey> {
    let tab = s.tab()?;
    let doc = tab.doc.as_ref()?;
    let found = &tab.search;
    if found.error.is_some() || found.query.trim().is_empty() {
        return None;
    }
    Some(CacheKey { tab_id: tab.id, doc_id: doc.id(), query: found.query.clone(), options: found.options, epoch: s.search_sidebar.epoch })
}

fn sync_spans(s: &mut App) -> bool {
    let Some(key) = s.search_sidebar.key.clone() else { return false };
    let Some(tab) = s.tab() else { return false };
    let total = tab.search.total();
    let pages_len = tab.search.pages.len();
    if s.search_sidebar.spans_key.as_ref() == Some(&key) && s.search_sidebar.spans_total == total && s.search_sidebar.spans_pages == pages_len && s.search_sidebar.spans_ver == s.search_sidebar.pages_ver {
        return false;
    }
    let spans: Arc<[PageSpan]> = Arc::from(build_spans(&tab.search.pages));
    let st = &mut s.search_sidebar;
    st.spans = spans;
    st.spans_key = Some(key);
    st.spans_total = total;
    st.spans_pages = pages_len;
    st.spans_ver = st.pages_ver;
    true
}

fn request_visible(s: &mut App) {
    let Some(key) = s.search_sidebar.key.clone() else { return };
    let visible = s.search_sidebar.visible.clone();
    let (doc, spans, total) = {
        let Some(tab) = s.tab() else { return };
        let Some(doc) = tab.doc.clone() else { return };
        if tab.id != key.tab_id || doc.id() != key.doc_id || tab.search.query != key.query || tab.search.options != key.options {
            return;
        }
        let total = tab.search.total();
        if total == 0 {
            return;
        }
        let spans = if s.search_sidebar.spans_key.as_ref() == Some(&key) && s.search_sidebar.spans_total == total && s.search_sidebar.spans_pages == tab.search.pages.len() && s.search_sidebar.spans_ver == s.search_sidebar.pages_ver {
            s.search_sidebar.spans.clone()
        } else {
            Arc::<[PageSpan]>::from(build_spans(&tab.search.pages))
        };
        (doc, spans, total)
    };
    let range = if visible.is_empty() {
        0..total.min(20)
    } else {
        let a = visible.start.min(total);
        let b = visible.end.min(total);
        if a >= b { 0..total.min(20) } else { a..b }
    };
    let mut batch = Vec::new();
    let mut last_page = None;
    for row in range {
        let Some((page, _)) = hit_at(&spans, row) else { break };
        if last_page == Some(page) {
            continue;
        }
        last_page = Some(page);
        if !s.search_sidebar.snippets.contains_key(&page) && !batch.contains(&page) {
            batch.push(page);
            if batch.len() >= MAX_BATCH_PAGES {
                break;
            }
        }
    }
    if batch.is_empty() {
        return;
    }
    if !batch.iter().any(|p| !s.search_sidebar.in_flight.contains(p)) {
        return;
    }
    if s.search_sidebar.lane.is_none() || s.search_sidebar.rx.is_none() {
        let Ok(q) = Query::new(&key.query, key.options) else { return };
        let waker = s.waker.clone();
        s.search_sidebar.start_worker(doc, q, waker);
    }
    if s.search_sidebar.lane.is_none() {
        return;
    }
    let generation = s.search_sidebar.batch_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    s.search_sidebar.in_flight = batch.iter().copied().collect();
    if let Some(lane) = &s.search_sidebar.lane {
        lane.send((generation, batch));
    }
}

/// Sync the snippet cache with the active tab, drain finished pages and request the visible ones.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if s.tabs.is_empty() {
        if s.search_sidebar.key.is_some() || s.search_sidebar.spans_key.is_some() || s.search_sidebar.lane.is_some() || s.search_sidebar.cancel.is_some() || !s.search_sidebar.spans.is_empty() {
            s.search_sidebar.reset();
            return true;
        }
        return false;
    }
    let mut changed = false;
    let wanted = desired_key(s);
    if s.search_sidebar.key != wanted {
        s.search_sidebar.clear_cache();
        s.search_sidebar.key = wanted;
        changed = true;
    }
    if visible(s) && sync_spans(s) {
        changed = true;
    }
    let mut msgs = Vec::new();
    let mut disconnected = false;
    if let Some(rx) = &s.search_sidebar.rx {
        loop {
            match rx.try_recv() {
                Ok(m) => msgs.push(m),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
    }
    if disconnected {
        s.search_sidebar.rx = None;
        s.search_sidebar.lane = None;
        s.search_sidebar.cancel = None;
        s.search_sidebar.in_flight.clear();
    }
    for (wid, page, snips) in msgs {
        if wid != s.search_sidebar.worker_id {
            continue;
        }
        s.search_sidebar.in_flight.remove(&page);
        s.search_sidebar.insert_page(page, snips);
        changed = true;
    }
    if visible(s) {
        request_visible(s);
    }
    if visible(s)
        && let Some((p, k)) = s.search_sidebar.reveal.take()
        && s.tab().is_some_and(|t| t.search.pages.get(&p).is_some_and(|&n| k < n))
    {
        tx.scroll_into_view_in("search-results-list", row_key(p, k));
    }
    changed
}

/// The panel under the sidebar's switch: the field, its error line, the status and options,
/// and the matching rows virtualized.
pub fn panel(s: &App, k: &Kit, dark: bool) -> El {
    let Some(tab) = s.tab() else { return el() };
    let Some(doc) = tab.doc.as_ref() else { return el() };
    let found = &tab.search;
    let c = &k.c;
    let has_error = found.error.is_some();
    let input = text_input(&s.search_edit, k.ty.ui)
        .key("search-sidebar-input")
        .single_line()
        .label(t::search_document())
        .placeholder(t::search_document().to_string(), c.text_faint)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(24.0)
        .py(2.0)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.search_edit)
        .on_input_change(|s: &mut App, _tx: &mut Tx| {
            let q = s.search_edit.text.clone();
            crate::edit::replace::dismiss(s);
            s.start_search(q);
        })
        .on_key(|s: &mut App, ev: &KeyEvent, tx: &mut Tx| match ev.key {
            Key::Enter => {
                s.next_hit(!ev.mods.shift);
                true
            }
            Key::Down if ev.mods == rune::Mods::default() => {
                let hit = s.tab().and_then(|t| {
                    let (&first, _) = t.search.pages.first_key_value()?;
                    match t.search.current {
                        Some((p, k)) if t.search.pages.get(&p).is_some_and(|&n| k < n) => Some((p, k)),
                        _ => Some((first, 0)),
                    }
                });
                if let Some((p, k)) = hit {
                    s.go_to_hit(p, k);
                    tx.focus_when_shown(row_key(p, k), true);
                }
                true
            }
            Key::Escape if !s.search_edit.text.is_empty() => {
                clear(s);
                true
            }
            _ => false,
        });
    let field = row()
        .w_full()
        .h(30.0)
        .pl(8.0)
        .pr(2.0)
        .gap(4.0)
        .center_y()
        .radius(k.radius.md)
        .fill(c.bg_base)
        .border(1.0, if has_error { c.danger.fg } else { c.border_base })
        .child(icon(&ic::MAGNIFYING_GLASS, 14.0).color(c.icon_muted))
        .child(input)
        .children((!s.search_edit.text.is_empty()).then(|| {
            IconButton::new(&ic::XMARK_SMALL)
                .variant(IconButtonVariant::GhostMuted)
                .help(t::clear_search())
                .on_press(clear)
                .build(k)
                .key("search-sidebar-clear")
                .preserve_focus_on_press(true)
        }));
    let field_row = row().key("search-sidebar-field-row").w_full().px(8.0).pb(4.0).child(field);
    let error_row = has_error.then(|| {
        row()
            .key("search-sidebar-error")
            .role("alert")
            .w_full()
            .px(10.0)
            .pb(4.0)
            .gap(4.0)
            .center_y()
            .child(icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(c.danger.fg))
            .child(text(t::find_invalid()).font(k.ty.small).color(c.danger.fg).truncate().shrink().min_w(0.0))
    });
    let total = found.total();
    let has_query = !found.query.trim().is_empty();
    let count = if found.error.is_some() || !has_query {
        String::new()
    } else if !found.done && total == 0 {
        t::search_searching().to_string()
    } else if !found.done {
        t::search_matches_searching(total as u64)
    } else if total == 0 {
        t::find_no_matches().to_string()
    } else {
        t::mobile_match_total(total as u64)
    };
    // Options mirror a pending search right away during the hold before its results swap in.
    let opts = found.next.as_ref().map_or(found.options, |(n, _)| n.options);
    let bar = row()
        .key("search-sidebar-bar")
        .w_full()
        .px(8.0)
        .pb(6.0)
        .gap(2.0)
        .center_y()
        .child(text(count).key("search-sidebar-count").font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_muted).pl(2.0).truncate().grow(1.0).shrink().min_w(0.0))
        .child(
            IconButton::new(&ICON_CASE)
                .variant(IconButtonVariant::GhostMuted)
                .pressed(opts.case_sensitive)
                .help(t::search_match_case())
                .on_press(move |s: &mut App| s.set_search_options(SearchOptions { case_sensitive: !opts.case_sensitive, ..opts }))
                .build(k)
                .key("search-opt-case")
                .preserve_focus_on_press(true),
        )
        .child(
            IconButton::new(&ICON_WORD)
                .variant(IconButtonVariant::GhostMuted)
                .pressed(opts.whole_word)
                .help(t::search_whole_word())
                .on_press(move |s: &mut App| s.set_search_options(SearchOptions { whole_word: !opts.whole_word, ..opts }))
                .build(k)
                .key("search-opt-word")
                .preserve_focus_on_press(true),
        )
        .child(
            IconButton::new(&ICON_REGEX)
                .variant(IconButtonVariant::GhostMuted)
                .pressed(opts.regex)
                .help(t::search_regex())
                .on_press(move |s: &mut App| s.set_search_options(SearchOptions { regex: !opts.regex, ..opts }))
                .build(k)
                .key("search-opt-regex")
                .preserve_focus_on_press(true),
        );
    let body = if !has_query && found.next.is_none() {
        col()
            .key("search-sidebar-empty")
            .w_full()
            .grow(1.0)
            .center()
            .gap(10.0)
            .px(16.0)
            .child(text(t::search_sidebar_empty()).font(k.ty.small).color(c.text_muted).w_full().min_w(0.0).wrap().align(Align::Center))
    } else if total == 0 && found.done && found.error.is_none() {
        let recognise = (has_query && crate::ocr::has_unread_scans(s) && crate::ocr::web_prompt(s).is_none()).then(|| {
            Button::new(t::ocr_web_find())
                .variant(ButtonVariant::Ghost)
                .on_press(crate::ocr::recognize_for_search)
                .build(k)
                .key("search-sidebar-recognise")
                .preserve_focus_on_press(true)
        });
        col()
            .key("search-sidebar-none")
            .w_full()
            .grow(1.0)
            .center()
            .gap(10.0)
            .px(16.0)
            .child(text(t::search_no_matches_for(found.query.trim())).font(k.ty.small).color(c.text_muted).w_full().min_w(0.0).wrap().align(Align::Center))
            .children(recognise)
            .child(Button::new(t::clear_search()).variant(ButtonVariant::Ghost).on_press(clear).build(k).key("search-sidebar-clear-empty"))
    } else if total == 0 {
        el().grow(1.0)
    } else {
        let key = CacheKey { tab_id: tab.id, doc_id: doc.id(), query: found.query.clone(), options: found.options, epoch: s.search_sidebar.epoch };
        let spans: Arc<[PageSpan]> = if s.search_sidebar.spans_key.as_ref() == Some(&key) && s.search_sidebar.spans_total == total && s.search_sidebar.spans_pages == found.pages.len() && s.search_sidebar.spans_ver == s.search_sidebar.pages_ver {
            s.search_sidebar.spans.clone()
        } else {
            Arc::<[PageSpan]>::from(build_spans(&found.pages))
        };
        // `virtual_rows_version` tracks row-key identity only; omitting `snippet_ver`, `current`
        // and appearance avoids rescanning all `total` keys on every snippet arrival or step.
        let version = (tab.id, doc.id(), s.search_sidebar.epoch, s.search_sidebar.pages_ver, total);
        let key_spans = spans.clone();
        let build_spans = spans;
        let rows = col()
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows_key_with(
                total,
                ROW_H,
                move |_: &App, i: usize, emit: &mut dyn FnMut(&str)| {
                    if let Some((page, k)) = hit_at(&key_spans, i) {
                        let mut buf = [0u8; 48];
                        let len = {
                            use std::io::Write;
                            let mut cur = &mut buf[..];
                            let _ = write!(cur, "sr-{page}-{k}");
                            48 - cur.len()
                        };
                        if let Ok(key) = std::str::from_utf8(&buf[..len]) {
                            emit(key);
                        }
                    } else {
                        emit("sr-none");
                    }
                },
                move |s: &App, i: usize| result_row(s, i, &build_spans, dark),
            )
            .virtual_rows_version(version)
            // Rune supplies the row's 0-based index; the accessibility position is 1-based.
            .virtual_row_set_pos(move |i| Some((i + 1, Some(total))))
            .virtual_overscan(1.0, 0.5)
            .on_visible_rows(|s: &mut App, r| {
                s.search_sidebar.visible = r;
                request_visible(s);
                false
            });
        col()
            .key("search-results-list")
            .role("list")
            .label(t::search_results())
            .focus_group()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .px(8.0)
            .pb(8.0)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .scroll_margin(16.0)
            .child(rows)
            .scroll_bar(k)
    };
    col()
        .key("search-panel")
        .role("region")
        .label(t::search_results())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(field_row)
        .children(error_row)
        .child(bar)
        .child(body)
}

fn result_row(s: &App, i: usize, spans: &[PageSpan], dark: bool) -> El {
    let Some(tab) = s.tab() else { return el() };
    let Some(doc) = tab.doc.as_ref() else { return el() };
    let found = &tab.search;
    let Some((page, k)) = hit_at(spans, i) else { return el() };
    let kk = crate::chrome::kit(dark);
    let c = &kk.c;
    let is_current = found.current == Some((page, k));
    let badge = page_badge(doc, page);
    let snip = s.search_sidebar.snippet_for(tab.id, doc.id(), &found.query, found.options, page, k);
    let a11y_label = match snip {
        Some(sn) if !sn.text.is_empty() => t::search_result_row(&badge, &sn.text, i + 1),
        _ => t::search_result_loading(&badge, i + 1),
    };
    let hit = rune_theme_opencode::scale("amber", dark, 9).alpha(0.40);
    let current = rune_theme_opencode::ember(dark, 9).alpha(0.55);
    let badge_font = TextStyle { weight: 600.0, ..kk.ty.small.features(crate::chrome::TNUM) };
    let mut r = col()
        .key(row_key(page, k))
        .role("listitem")
        .label(a11y_label)
        .focusable(true)
        .focus_selected(is_current)
        .press_on_return()
        .w_full()
        .min_h(36.0)
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(kk.radius.md)
        .child(text(badge).font(badge_font).color(if is_current { c.text_accent } else { c.text_faint }).w_full().min_w(0.0).truncate());
    if let Some(sn) = snip
        && !sn.text.is_empty()
    {
        let mut body = text(sn.text.clone()).font(kk.ty.small).color(c.text_base).w_full().min_w(0.0).wrap_anywhere().max_lines(2);
        if !sn.highlight.is_empty() {
            body = body.text_highlight(TextHighlight::new(sn.highlight.clone(), if is_current { current } else { hit }).radius(3.0).pad(1.5).vpad(0.5).mark(true));
        }
        r = r.child(body);
    } else {
        r = r.child(el().h(kk.ty.small.line_px()));
    }
    r = kk.interactive(r);
    if is_current {
        r = r.current(rune::Current::Location).fill(c.pressed);
        if crate::chrome::increased_contrast() {
            r = r.border(1.0, c.border_focus);
        }
    }
    r.on_press(move |s: &mut App| s.go_to_hit(page, k))
        .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| match ev.key {
            Key::Enter => {
                s.go_to_hit(page, k);
                true
            }
            Key::Up if ev.mods == rune::Mods::default() => {
                step_result(s, tx, page, k, false);
                true
            }
            Key::Down if ev.mods == rune::Mods::default() => {
                step_result(s, tx, page, k, true);
                true
            }
            _ => false,
        })
}

/// Move result focus to the previous or next match, stopping at the ends.
fn step_result(s: &mut App, tx: &mut Tx, page: usize, k: usize, down: bool) {
    let next = s.tab().and_then(|tab| {
        let pages = &tab.search.pages;
        if down {
            let n = *pages.get(&page)?;
            if k + 1 < n {
                Some((page, k + 1))
            } else {
                pages.range(page + 1..).next().map(|(&p, _)| (p, 0))
            }
        } else if k > 0 {
            Some((page, k - 1))
        } else {
            pages.range(..page).next_back().map(|(&p, &n)| (p, n.saturating_sub(1)))
        }
    });
    if let Some((np, nk)) = next {
        s.go_to_hit(np, nk);
        tx.focus_when_shown(row_key(np, nk), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::tab::Tab;
    use reader_core::{Document, SearchOptions, SearchSnippet};
    use rune::A11yIssue;
    use rune::rune_json::Value;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    const WINDOW: (f32, f32) = (1180.0, 860.0);
    const FRAME: f64 = 1.0 / 60.0;

    fn runtime_with(dark: bool, scale: f32) -> rune::Runtime<App> {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app(WINDOW).headless_runtime(WINDOW, rune::Env::new(dark, scale));
        rt.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            s.recent.clear();
            s.recents = Default::default();
        });
        rt
    }

    fn runtime() -> rune::Runtime<App> {
        runtime_with(false, 1.0)
    }

    fn settle(rt: &mut rune::Runtime<App>) {
        rt.invalidate();
        for _ in 0..4 {
            rt.frame(FRAME);
            rt.settle_all();
        }
        rt.frame(FRAME);
    }

    fn wait_until(rt: &mut rune::Runtime<App>, label: &str, mut ok: impl FnMut(&App) -> bool) {
        for _ in 0..2000 {
            rt.frame(FRAME);
            rt.settle_all();
            if ok(&rt.state) {
                return;
            }
            std::thread::yield_now();
        }
        panic!("timed out waiting for {label}");
    }

    fn assert_audit_clean(label: &str, rt: &rune::Runtime<App>) {
        let issues: Vec<A11yIssue> = rt.a11y_audit();
        let detail = issues
            .iter()
            .map(|i| {
                let loc = i.location.as_ref().map(|l| l.to_string()).unwrap_or_default();
                format!("{} on {:?} ({}): {} [{loc}]", i.rule, i.key, i.role, i.detail)
            })
            .collect::<Vec<_>>()
            .join("\n  ");
        assert!(issues.is_empty(), "{label}: a11y_audit defects:\n  {detail}");
    }

    fn build_pdf(objs: &[String]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o.as_bytes());
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \r\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n \r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn stream(body: &str) -> String {
        format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
    }

    /// Four pages with matches on each and a custom page label on the first page.
    fn search_pdf() -> Vec<u8> {
        let texts = [
            "alpha needle omega",
            "needle near the middle needle",
            "final needle needles needlepoint",
            "same needle same needle",
        ];
        let page = |contents: usize| {
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 11 0 R >> >> /Contents {contents} 0 R >>")
        };
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /r >> 1 << /S /D /St 2 >>] >> >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>".to_string(),
            page(7),
            page(8),
            page(9),
            page(10),
        ];
        for t in texts {
            objs.push(stream(&format!("BT /F1 18 Tf 72 700 Td ({t}) Tj ET")));
        }
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string());
        build_pdf(&objs)
    }

    /// Four pages with many matches each: 600 matches of "match" across the document.
    fn large_pdf() -> Vec<u8> {
        let mut objs = Vec::new();
        let page_count = 4usize;
        let lines_per_page = 30usize;
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        let kids: Vec<String> = (0..page_count).map(|i| format!("{} 0 R", 3 + i)).collect();
        objs.push(format!("<< /Type /Pages /Kids [{}] /Count {page_count} >>", kids.join(" ")));
        let contents_base = 3 + page_count;
        for i in 0..page_count {
            objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 {} 0 R >> >> /Contents {} 0 R >>", contents_base + page_count, contents_base + i));
        }
        for _ in 0..page_count {
            let mut body = String::from("BT /F1 9 Tf\n");
            for line in 0..lines_per_page {
                let y = 760 - line * 22;
                body.push_str(&format!("1 0 0 1 40 {y} Tm (match match match match match) Tj\n"));
            }
            body.push_str("ET");
            objs.push(stream(&body));
        }
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string());
        build_pdf(&objs)
    }

    fn tab_with(id: u64, path: &str, doc: Document, viewport: [f32; 2]) -> Tab {
        let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
        let mut tab = Tab::new(id, PathBuf::from(path));
        tab.title = path.into();
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
        tab.view.viewport = viewport;
        tab.view.fit = crate::tab::Fit::None;
        tab.view.placed = true;
        tab
    }

    fn open_pdf(rt: &mut rune::Runtime<App>, bytes: Vec<u8>) {
        let doc = Document::from_bytes(bytes, None).expect("open fixture pdf");
        rt.update(move |s, _| {
            s.tabs.clear();
            s.active = 0;
            s.scale = 1.0;
            s.text_scale = 1.0;
            s.viewport = [WINDOW.0, WINDOW.1];
            s.canvas = s.viewport;
            s.tabs = vec![tab_with(1, "fixture.pdf", doc, s.viewport)];
        });
        settle(rt);
    }

    fn with_pdf(dark: bool, scale: f32) -> rune::Runtime<App> {
        let mut rt = runtime_with(dark, scale);
        settle(&mut rt);
        open_pdf(&mut rt, search_pdf());
        rt
    }

    fn start_query(rt: &mut rune::Runtime<App>, q: &str) {
        let q = q.to_string();
        rt.update(move |s, _| {
            s.search_edit = rune::TextEdit::new(q.clone());
            s.start_search(q);
        });
        settle(rt);
    }

    fn search_done(rt: &mut rune::Runtime<App>, q: &str, total: usize) {
        start_query(rt, q);
        wait_until(rt, &format!("search {q:?} done with {total}"), |s| {
            s.tab().is_some_and(|t| t.search.query == q && t.search.done && t.search.total() == total)
        });
    }

    fn click(rt: &mut rune::Runtime<App>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} not found"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        if v.get("key").and_then(|k| k.as_str()) == Some(key) {
            return Some(v);
        }
        v.get("children")?.as_array()?.iter().find_map(|c| find_key(c, key))
    }

    #[test]
    fn results_show_badges_snippets_highlights_and_jump_to_matches() {
        let mut rt = with_pdf(false, 1.0);
        rt.update(open);
        settle(&mut rt);
        assert!(visible(&rt.state));
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("search-sidebar-input")));
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("search-sidebar-empty")));

        search_done(&mut rt, "needle", 8);
        wait_until(&mut rt, "page 0 and page 1 snippets", |s| {
            s.search_sidebar.cached_snippet(0, 0).is_some() && s.search_sidebar.cached_snippet(1, 1).is_some() && s.search_sidebar.cached_snippet(2, 0).is_some()
        });
        settle(&mut rt);
        assert_eq!(rt.state.tab().unwrap().search.current, Some((0, 0)));
        assert_eq!(rt.state.tab().unwrap().search.position(), Some(0));

        let doc = rt.state.tab().unwrap().doc.clone().unwrap();
        let badge0 = page_badge(&doc, 0);
        assert_eq!(badge0, format!("{} ({})", t::page_n("i"), 1), "custom page label shows with the page number");
        assert_eq!(page_badge(&doc, 1), t::page_n(2));
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("sr-0-0")));
        let sn = rt.state.search_sidebar.cached_snippet(0, 0).expect("page 0 snippet cached");
        assert_eq!(&sn.text[sn.highlight.clone()], "needle");
        assert!(sn.text.contains("alpha") && sn.text.contains("omega"), "snippet keeps surrounding text: {:?}", sn.text);
        let sn2 = rt.state.search_sidebar.cached_snippet(1, 1).expect("second page 1 snippet cached");
        assert_eq!(&sn2.text[sn2.highlight.clone()], "needle");

        let tree = rt.accessibility_tree();
        let marked: Vec<String> = tree
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == rune::rune_a11y::Role::TextRun && n.is_highlighted())
            .filter_map(|(_, n)| n.value().map(str::to_string))
            .collect();
        assert!(marked.iter().any(|t| t.contains("needle")), "matched snippet runs marked highlighted: {marked:?}");
        assert!(rt.a11y_json().contains("\"mk\":true"), "web mirror marks matched snippet runs");
        assert_audit_clean("search sidebar populated", &rt);

        // Click the second hit on page 1 (page index 1, match 1): the viewer jumps there.
        let row = row_of(&build_spans(&rt.state.tab().unwrap().search.pages), 1, 1).unwrap();
        assert_eq!(row, 2);
        click(&mut rt, "sr-1-1");
        assert_eq!(rt.state.tab().unwrap().search.current, Some((1, 1)));
        assert_eq!(rt.state.tab().unwrap().search.position(), Some(2));
        assert_eq!(rt.state.tab().unwrap().view.current_page(rt.state.viewport), 1);

        // The next match steps with next_hit and the active row styling follows.
        let next_row_before = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sr-2-0")).unwrap().fill;
        rt.update(|s, _| s.next_hit(true));
        settle(&mut rt);
        assert_eq!(rt.state.tab().unwrap().search.current, Some((2, 0)));
        assert_eq!(rt.state.tab().unwrap().search.position(), Some(3));
        let next_row_after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sr-2-0")).unwrap().fill;
        assert_ne!(next_row_before, next_row_after, "the active row's fill follows the current hit");
        assert_audit_clean_after_next(&rt);
    }

    fn assert_audit_clean_after_next(rt: &rune::Runtime<App>) {
        assert_audit_clean("search sidebar after next hit", rt);
    }

    #[test]
    fn query_options_clear_tabs_and_find_bar_integration() {
        let mut rt = with_pdf(false, 1.0);
        rt.update(open);
        settle(&mut rt);
        search_done(&mut rt, "needle", 8);

        // Changing the query replaces results and snippets with no stale hits.
        search_done(&mut rt, "omega", 1);
        wait_until(&mut rt, "omega snippet", |s| s.search_sidebar.cached_snippet(0, 0).is_some());
        settle(&mut rt);
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("sr-0-0")));
        assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("sr-2-0")));
        let sn = rt.state.search_sidebar.cached_snippet(0, 0).expect("omega snippet");
        assert_eq!(&sn.text[sn.highlight.clone()], "omega");
        assert!(rt.state.search_sidebar.snippet_for(1, rt.state.tab().unwrap().doc.as_ref().unwrap().id(), "needle", SearchOptions::default(), 0, 0).is_none());

        // Case sensitivity: "Needle" finds 8 ignoring case, none matching case, 8 again off.
        search_done(&mut rt, "Needle", 8);
        click(&mut rt, "search-opt-case");
        wait_until(&mut rt, "case-sensitive none", |s| s.tab().is_some_and(|t| t.search.options.case_sensitive && t.search.done && t.search.total() == 0));
        assert!(rt.state.search_sidebar.cached_page_count() == 0);
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("search-sidebar-none")));
        click(&mut rt, "search-opt-case");
        wait_until(&mut rt, "case-insensitive 8", |s| s.tab().is_some_and(|t| !t.search.options.case_sensitive && t.search.done && t.search.total() == 8));

        // Whole word: "needle" finds 6 whole words (four "needle" plus two on page 4), not "needles"/"needlepoint".
        click(&mut rt, "search-opt-word");
        wait_until(&mut rt, "whole-word 6", |s| s.tab().is_some_and(|t| t.search.options.whole_word && t.search.done && t.search.total() == 6));
        click(&mut rt, "search-opt-word");
        wait_until(&mut rt, "whole-word off 8", |s| s.tab().is_some_and(|t| !t.search.options.whole_word && t.search.done && t.search.total() == 8));

        // Regex mode: valid regex finds the same, invalid regex shows the inline error line.
        click(&mut rt, "search-opt-regex");
        wait_until(&mut rt, "regex enabled", |s| s.tab().is_some_and(|t| t.search.options.regex && t.search.done && t.search.total() == 8));
        rt.update(|s, _| {
            s.search_edit = rune::TextEdit::new("[");
            s.start_search("[".into());
        });
        wait_until(&mut rt, "invalid regex error", |s| s.tab().is_some_and(|t| t.search.error.is_some() && t.search.done));
        assert!(find_key(&rt.accessibility_json(), "search-sidebar-error").is_some());
        assert_audit_clean("search sidebar invalid regex", &rt);
        rt.update(|s, _| {
            s.search_edit = rune::TextEdit::new("n[e]+dle");
            s.start_search("n[e]+dle".into());
        });
        wait_until(&mut rt, "valid regex 8", |s| s.tab().is_some_and(|t| t.search.error.is_none() && t.search.done && t.search.total() == 8));
        click(&mut rt, "search-opt-regex");
        wait_until(&mut rt, "regex off", |s| s.tab().is_some_and(|t| !t.search.options.regex));

        // Clearing empties the field, the results and the cache.
        rt.update(|s, _| clear(s));
        settle(&mut rt);
        assert!(rt.state.search_edit.text.is_empty());
        assert!(rt.state.tab().unwrap().search.pages.is_empty());
        assert_eq!(rt.state.search_sidebar.cached_page_count(), 0);
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("search-sidebar-empty")));

        // Switching tabs syncs the input and clears stale snippets; closing tabs resets everything.
        search_done(&mut rt, "needle", 8);
        let bytes = search_pdf();
        let doc2 = Document::from_bytes(bytes, None).unwrap();
        rt.update(move |s, _| {
            let vp = [WINDOW.0, WINDOW.1];
            s.tabs.push(tab_with(2, "second.pdf", doc2, vp));
            s.activate(1);
        });
        settle(&mut rt);
        assert!(rt.state.search_edit.text.is_empty(), "second tab's empty query replaces the field");
        assert_eq!(rt.state.search_sidebar.cached_page_count(), 0, "old tab's snippets dropped on switch");
        assert!(rt.elements().iter().all(|e| e.key.as_deref().is_none_or(|k| !k.starts_with("sr-"))));
        search_done_second(&mut rt);
        rt.update(|s, _| s.activate(0));
        settle(&mut rt);
        assert_eq!(rt.state.search_edit.text, "needle");
        assert!(rt.state.tab().unwrap().search.total() == 8);
        rt.update(|s, _| s.close_tab(0));
        settle(&mut rt);
        assert_eq!(rt.state.tab().unwrap().id, 2, "the remaining tab is active");
        assert_eq!(rt.state.search_edit.text, "omega", "closing the tab syncs the field to the remaining tab");
        assert_eq!(rt.state.tab().unwrap().search.query, "omega");
        assert_eq!(rt.state.tab().unwrap().search.total(), 1);
        wait_until(&mut rt, "remaining tab snippet", |s| s.search_sidebar.cached_page_count() == 1);
        rt.update(|s, _| s.close_tab(0));
        settle(&mut rt);
        assert!(rt.state.tabs.is_empty());
        assert!(rt.state.search_edit.text.is_empty());
        assert!(rt.state.search_sidebar.key.is_none());
        assert_eq!(rt.state.search_sidebar.cached_page_count(), 0);

        // Find bar's find-show-all toggles the sidebar; closing Find keeps sidebar results.
        let mut rt = with_pdf(false, 1.0);
        rt.update(|s, tx| {
            crate::commands::open_search(s, tx);
        });
        settle(&mut rt);
        rt.update(|s, _| {
            s.search_edit = rune::TextEdit::new("needle");
            s.start_search("needle".into());
        });
        wait_until(&mut rt, "find bar hits", |s| s.tab().is_some_and(|t| t.search.done && t.search.total() == 8));
        settle(&mut rt);
        assert!(rt.find("find-show-all").is_some(), "find bar offers show-all once there are hits");
        click(&mut rt, "find-show-all");
        assert!(visible(&rt.state), "find-show-all opens the Search sidebar");
        assert_eq!(rt.state.tab().unwrap().search.total(), 8);
        rt.update(|s, _| crate::commands::close_search(s));
        settle(&mut rt);
        assert!(!rt.state.search_open);
        assert!(visible(&rt.state), "closing Find keeps the Search sidebar");
        assert_eq!(rt.state.tab().unwrap().search.total(), 8);
        assert_eq!(rt.state.search_edit.text, "needle");
        // Toggling it off again closes the sidebar.
        rt.update(toggle_from_find);
        settle(&mut rt);
        assert!(!visible(&rt.state), "second toggle hides the sidebar");
    }

    fn search_done_second(rt: &mut rune::Runtime<App>) {
        start_query(rt, "omega");
        wait_until(rt, "second tab omega", |s| {
            s.tab().is_some_and(|t| t.id == 2 && t.search.done && t.search.total() == 1 && s.search_sidebar.cached_page_count() == 1)
        });
    }

    #[test]
    fn sidebar_audit_clean_across_states_appearances_and_text_scale() {
        for dark in [false, true] {
            let mut rt = with_pdf(dark, 1.0);
            rt.update(open);
            settle(&mut rt);
            assert_audit_clean(&format!("search sidebar empty dark={dark}"), &rt);

            search_done(&mut rt, "needle", 8);
            assert_audit_clean(&format!("search sidebar matches dark={dark}"), &rt);

            search_done(&mut rt, "same", 2);
            assert_audit_clean(&format!("search sidebar duplicate snippets dark={dark}"), &rt);

            search_done(&mut rt, "zzzznothing", 0);
            assert_audit_clean(&format!("search sidebar no matches dark={dark}"), &rt);

            rt.update(|s, _| {
                s.search_edit = rune::TextEdit::new("(");
                s.set_search_options(SearchOptions { regex: true, ..Default::default() });
                s.start_search("(".into());
            });
            wait_until(&mut rt, "invalid regex", |s| s.tab().is_some_and(|t| t.search.error.is_some() && t.search.done));
            assert_audit_clean(&format!("search sidebar invalid regex dark={dark}"), &rt);
        }
        let mut rt = with_pdf(false, 1.0);
        rt.set_system_text_scale(1.5);
        rt.update(open);
        settle(&mut rt);
        search_done(&mut rt, "needle", 8);
        assert_audit_clean("search sidebar matches at 1.5x text scale", &rt);
    }

    #[test]
    fn large_match_set_virtualizes_rows_and_bounds_cache() {
        let mut rt = runtime();
        settle(&mut rt);
        let doc = Document::from_bytes(large_pdf(), None).expect("open large fixture");
        rt.update(move |s, _| {
            s.tabs.clear();
            s.active = 0;
            s.scale = 1.0;
            s.text_scale = 1.0;
            s.viewport = [WINDOW.0, WINDOW.1];
            s.canvas = s.viewport;
            s.tabs = vec![tab_with(1, "large.pdf", doc, s.viewport)];
        });
        settle(&mut rt);
        rt.update(open);
        settle(&mut rt);
        start_query(&mut rt, "match");
        wait_until(&mut rt, "large search done", |s| s.tab().is_some_and(|t| t.search.done && t.search.total() >= 500));
        settle(&mut rt);
        assert!(rt.state.tab().unwrap().search.total() >= 500);
        let rows = rt.elements().into_iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("sr-"))).count();
        assert!(rows > 0 && rows < 120, "mounted result rows stay bounded by virtualization, got {rows}");
        assert!(rt.state.search_sidebar.cached_page_count() <= MAX_CACHED_PAGES);
        assert_audit_clean("search sidebar large results", &rt);
    }

    #[test]
    fn cache_caps_pages_and_bytes_keeping_the_newest() {
        let mut st = State::default();
        for page in 0..(MAX_CACHED_PAGES + 20) {
            st.insert_page(page, vec![SearchSnippet { text: "x".into(), highlight: 0..1 }]);
        }
        assert_eq!(st.cached_page_count(), MAX_CACHED_PAGES);
        assert!(st.cached_snippet(0, 0).is_none(), "oldest pages evicted");
        assert!(st.cached_snippet(MAX_CACHED_PAGES + 19, 0).is_some(), "newest page kept");

        let mut st = State::default();
        let big = "y".repeat(3 * 1024 * 1024);
        st.insert_page(0, vec![SearchSnippet { text: big.clone(), highlight: 0..1 }]);
        st.insert_page(1, vec![SearchSnippet { text: big, highlight: 0..1 }]);
        assert_eq!(st.cached_page_count(), 1, "byte cap evicts older pages");
        assert!(st.cached_snippet(0, 0).is_none());
        assert!(st.cached_snippet(1, 0).is_some(), "most recent page always kept");
    }

    #[test]
    fn spans_map_rows_and_pages_in_logarithmic_order() {
        let mut pages = BTreeMap::new();
        pages.insert(2, 3);
        pages.insert(5, 1);
        pages.insert(7, 2);
        let spans = build_spans(&pages);
        assert_eq!(hit_at(&spans, 0), Some((2, 0)));
        assert_eq!(hit_at(&spans, 2), Some((2, 2)));
        assert_eq!(hit_at(&spans, 3), Some((5, 0)));
        assert_eq!(hit_at(&spans, 4), Some((7, 0)));
        assert_eq!(hit_at(&spans, 6), None);
        assert_eq!(row_of(&spans, 2, 1), Some(1));
        assert_eq!(row_of(&spans, 5, 0), Some(3));
        assert_eq!(row_of(&spans, 7, 1), Some(5));
        assert_eq!(row_of(&spans, 5, 1), None);
        assert_eq!(row_of(&spans, 3, 0), None);
    }
}
