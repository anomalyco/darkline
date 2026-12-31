//! Book reading appearance for reflowable documents: text size, typeface, line spacing,
//! margins, alignment, hyphenation and publisher styles, their Aa popover, and the reflow that
//! applies them while keeping the reader's place.

use crate::app::App;
use crate::layout::{GAP, Layout};
use crate::tab::Tab;
use reader_core::{CancelToken, DocLocation, Document, PaginationState, ReflowAlign, ReflowFont, ReflowOptions};
use reader_i18n::t;
use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Placement, Popover, SegmentedControl, Switch};
use std::sync::Arc;
#[cfg(feature = "threads")]
use std::sync::mpsc::channel;
use std::sync::mpsc::{Receiver, TryRecvError};

const DEFAULT_SIZE: i64 = 12;
const SIZE_MIN: i64 = 9;
const SIZE_MAX: i64 = 24;
const DEFAULT_FONT: &str = "publisher";
const DEFAULT_SPACING: &str = "normal";
const DEFAULT_MARGINS: &str = "normal";
const DEFAULT_ALIGN: &str = "publisher";

/// The book's text face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Font {
    #[default]
    Publisher,
    Serif,
    Sans,
    Mono,
}

impl Font {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "publisher" => Some(Self::Publisher),
            "serif" => Some(Self::Serif),
            "sans" => Some(Self::Sans),
            "mono" => Some(Self::Mono),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Publisher => DEFAULT_FONT,
            Self::Serif => "serif",
            Self::Sans => "sans",
            Self::Mono => "mono",
        }
    }
}

/// Line spacing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Spacing {
    Compact,
    #[default]
    Normal,
    Relaxed,
}

impl Spacing {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "compact" => Some(Self::Compact),
            "normal" => Some(Self::Normal),
            "relaxed" => Some(Self::Relaxed),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Normal => DEFAULT_SPACING,
            Self::Relaxed => "relaxed",
        }
    }
    fn height(self) -> f32 {
        match self {
            Self::Compact => 1.25,
            Self::Normal => 1.45,
            Self::Relaxed => 1.7,
        }
    }
}

/// Page margins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Margins {
    Narrow,
    #[default]
    Normal,
    Wide,
}

impl Margins {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "narrow" => Some(Self::Narrow),
            "normal" => Some(Self::Normal),
            "wide" => Some(Self::Wide),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Narrow => "narrow",
            Self::Normal => DEFAULT_MARGINS,
            Self::Wide => "wide",
        }
    }
    fn points(self) -> (f32, f32) {
        match self {
            Self::Narrow => (24.0, 24.0),
            Self::Normal => (48.0, 42.0),
            Self::Wide => (72.0, 54.0),
        }
    }
}

/// Text alignment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Publisher,
    Start,
    Justify,
}

impl Align {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "publisher" => Some(Self::Publisher),
            "start" => Some(Self::Start),
            "justify" => Some(Self::Justify),
            _ => None,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::Publisher => DEFAULT_ALIGN,
            Self::Start => "start",
            Self::Justify => "justify",
        }
    }
}

/// The saved book reading preferences.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub size: i64,
    pub font: Font,
    pub spacing: Spacing,
    pub margins: Margins,
    pub align: Align,
    pub hyphenate: bool,
    pub styles: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            size: DEFAULT_SIZE,
            font: Font::default(),
            spacing: Spacing::default(),
            margins: Margins::default(),
            align: Align::default(),
            hyphenate: true,
            styles: true,
        }
    }
}

impl Prefs {
    /// Read from the settings file, clamping sizes and falling back on unknown values.
    pub fn configured() -> Self {
        let default = Self::default();
        Self {
            size: crate::config::integer("book.size").unwrap_or(default.size).clamp(SIZE_MIN, SIZE_MAX),
            font: crate::config::string("book.font").as_deref().and_then(Font::parse).unwrap_or(default.font),
            spacing: crate::config::string("book.spacing").as_deref().and_then(Spacing::parse).unwrap_or(default.spacing),
            margins: crate::config::string("book.margins").as_deref().and_then(Margins::parse).unwrap_or(default.margins),
            align: crate::config::string("book.align").as_deref().and_then(Align::parse).unwrap_or(default.align),
            hyphenate: crate::config::switch("book.hyphenate").unwrap_or(default.hyphenate),
            styles: crate::config::switch("book.styles").unwrap_or(default.styles),
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The saved preferences matching a reflow options snapshot (mobile's stored book options).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn from_options(o: &ReflowOptions) -> Self {
        Self {
            size: o.font_size_pt.round().clamp(SIZE_MIN as f32, SIZE_MAX as f32) as i64,
            font: match o.font {
                ReflowFont::Publisher => Font::Publisher,
                ReflowFont::Serif => Font::Serif,
                ReflowFont::Sans => Font::Sans,
                ReflowFont::Mono => Font::Mono,
                ReflowFont::Named(_) => Font::Publisher,
            },
            spacing: if (o.line_height - 1.25).abs() < 0.01 {
                Spacing::Compact
            } else if (o.line_height - 1.7).abs() < 0.01 {
                Spacing::Relaxed
            } else {
                Spacing::Normal
            },
            margins: if (o.margin_horizontal_pt - 24.0).abs() < 0.01 && (o.margin_vertical_pt - 24.0).abs() < 0.01 {
                Margins::Narrow
            } else if (o.margin_horizontal_pt - 72.0).abs() < 0.01 && (o.margin_vertical_pt - 54.0).abs() < 0.01 {
                Margins::Wide
            } else {
                Margins::Normal
            },
            align: match o.align {
                ReflowAlign::Publisher => Align::Publisher,
                ReflowAlign::Start => Align::Start,
                ReflowAlign::Justify => Align::Justify,
            },
            hyphenate: o.hyphenate,
            styles: o.publisher_styles,
        }
    }

    /// Save only what differs from the defaults, so a copied settings file is portable.
    pub fn save(&self) {
        let entries: [(&str, Option<toml_edit::Value>); 7] = [
            ("book.size", (self.size != DEFAULT_SIZE).then_some(toml_edit::Value::from(self.size))),
            ("book.font", (self.font != Font::default()).then(|| toml_edit::Value::from(self.font.id()))),
            ("book.spacing", (self.spacing != Spacing::default()).then(|| toml_edit::Value::from(self.spacing.id()))),
            ("book.margins", (self.margins != Margins::default()).then(|| toml_edit::Value::from(self.margins.id()))),
            ("book.align", (self.align != Align::default()).then(|| toml_edit::Value::from(self.align.id()))),
            ("book.hyphenate", (!self.hyphenate).then_some(toml_edit::Value::from(false))),
            ("book.styles", (!self.styles).then_some(toml_edit::Value::from(false))),
        ];
        crate::config::set_many(&entries);
    }

    /// Apply these preferences to a document's existing reflow options (keeping its page size,
    /// pagination mode and eagerness).
    pub fn apply_to(&self, base: &ReflowOptions) -> ReflowOptions {
        let mut o = base.clone();
        o.font = match self.font {
            Font::Publisher => ReflowFont::Publisher,
            Font::Serif => ReflowFont::Serif,
            Font::Sans => ReflowFont::Sans,
            Font::Mono => ReflowFont::Mono,
        };
        o.font_size_pt = self.size as f32;
        o.line_height = self.spacing.height();
        let (mh, mv) = self.margins.points();
        o.margin_horizontal_pt = mh;
        o.margin_vertical_pt = mv;
        o.align = match self.align {
            Align::Publisher => ReflowAlign::Publisher,
            Align::Start => ReflowAlign::Start,
            Align::Justify => ReflowAlign::Justify,
        };
        o.hyphenate = self.hyphenate;
        o.publisher_styles = self.styles;
        o
    }
}

fn same_options(a: &ReflowOptions, b: &ReflowOptions) -> bool {
    (a.font_size_pt - b.font_size_pt).abs() < 0.01
        && a.font == b.font
        && (a.line_height - b.line_height).abs() < 0.005
        && (a.margin_horizontal_pt - b.margin_horizontal_pt).abs() < 0.01
        && (a.margin_vertical_pt - b.margin_vertical_pt).abs() < 0.01
        && a.align == b.align
        && a.hyphenate == b.hyphenate
        && a.publisher_styles == b.publisher_styles
}

fn matches_doc(prefs: &Prefs, doc: &Document) -> bool {
    doc.reflow_options().is_some_and(|base| same_options(&prefs.apply_to(base), base))
}

/// Where the view was when a burst of changes began, for both panes.
#[derive(Clone, Debug, Default)]
struct Anchors {
    primary: Option<DocLocation>,
    second: Option<DocLocation>,
}

#[cfg_attr(not(feature = "threads"), allow(dead_code))]
enum DoneResult {
    Reflow(Result<Document, String>),
    Settle(Result<Option<Document>, String>),
}

struct Done {
    generation: u64,
    base: u64,
    result: DoneResult,
}

/// Per-tab book reading state: the popover, pending work and the place kept across a burst.
#[derive(Default)]
pub struct TabState {
    /// The Aa popover is open.
    pub open: bool,
    /// A place saved by the session for the pane's flow, applied when the document opens.
    pub(crate) restore_location: Option<DocLocation>,
    /// The same for the second pane of a split.
    pub(crate) restore_second: Option<DocLocation>,
    generation: u64,
    cancel: Option<CancelToken>,
    anchors: Option<Anchors>,
    rx: Option<Receiver<Done>>,
}

impl Drop for TabState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }
}

impl TabState {
    /// The reader scrolled: the next change captures the place afresh.
    pub fn clear_anchors(&mut self) {
        self.anchors = None;
    }

    fn cancel_job(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.rx = None;
    }

    fn begin_open(&mut self) {
        self.cancel_job();
        self.anchors = None;
        self.open = false;
        self.generation = self.generation.wrapping_add(1);
    }
}

/// The Aa popover is open on the active reflowable document.
pub fn popover_open(s: &App) -> bool {
    s.tab().is_some_and(|t| t.book.open && t.doc.as_ref().is_some_and(|d| d.capabilities().is_reflowable()))
}

pub fn toggle(s: &mut App) {
    let open = {
        let Some(tab) = s.tab_mut() else { return };
        if !tab.doc.as_ref().is_some_and(|d| d.capabilities().is_reflowable()) {
            return;
        }
        tab.book.open = !tab.book.open;
        tab.book.open
    };
    if open {
        s.layout_open = false;
        s.aa_open = false;
    }
}

/// Toggle the Aa popover; opened from the keyboard or by screen reader, focus goes inside.
pub fn toggle_and_focus(s: &mut App, tx: &mut Tx) {
    let was = popover_open(s);
    toggle(s);
    if !was && popover_open(s) && (tx.by_keys() || tx.assistive_technology()) {
        tx.focus("book-smaller", true);
    }
}

fn update(s: &mut App, f: impl FnOnce(&mut Prefs)) {
    let mut prefs = Prefs::configured();
    let before = prefs.clone();
    f(&mut prefs);
    prefs.size = prefs.size.clamp(SIZE_MIN, SIZE_MAX);
    if prefs == before {
        return;
    }
    prefs.save();
    apply_to_active(s);
}

pub fn step_size(s: &mut App, delta: i64) {
    update(s, |p| p.size = (p.size + delta).clamp(SIZE_MIN, SIZE_MAX));
}

pub fn set_font(s: &mut App, font: Font) {
    update(s, |p| p.font = font);
}

pub fn set_spacing(s: &mut App, spacing: Spacing) {
    update(s, |p| p.spacing = spacing);
}

pub fn set_margins(s: &mut App, margins: Margins) {
    update(s, |p| p.margins = margins);
}

pub fn set_align(s: &mut App, align: Align) {
    update(s, |p| p.align = align);
}

pub fn set_hyphenate(s: &mut App, on: bool) {
    update(s, |p| p.hyphenate = on);
}

pub fn set_styles(s: &mut App, on: bool) {
    update(s, |p| p.styles = on);
}

pub fn reset(s: &mut App) {
    let prefs = Prefs::configured();
    if prefs.is_default() {
        return;
    }
    Prefs::default().save();
    apply_to_active(s);
}

fn apply_to_active(s: &mut App) {
    let Some(tab_id) = s.tab().map(|t| t.id) else { return };
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    if !doc.capabilities().is_reflowable() {
        return;
    }
    let prefs = Prefs::configured();
    if matches_doc(&prefs, &doc) {
        if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.book.cancel_job();
            tab.book.anchors = None;
            tab.book.generation = tab.book.generation.wrapping_add(1);
        }
        return;
    }
    let Some(base) = doc.reflow_options() else { return };
    let opts = prefs.apply_to(base);
    start_reflow(s, tab_id, opts);
}

fn view_anchor(doc: &Document, view: &crate::tab::View) -> Option<DocLocation> {
    if view.layout.is_empty() || view.layout.zoom <= 0.0 {
        return None;
    }
    let page = view.layout.page_at(view.scroll[1] + GAP).min(view.layout.len() - 1);
    let top = ((view.scroll[1] - view.layout.tops[page]) / view.layout.zoom)
        .clamp(0.0, view.layout.sizes[page].h.max(0.0));
    Some(doc.anchor_at(page, Some(top)))
}

fn capture_anchors(tab: &Tab, doc: &Document) -> Anchors {
    Anchors {
        primary: view_anchor(doc, &tab.view),
        second: tab.second.as_ref().and_then(|v| view_anchor(doc, v)),
    }
}

fn place_at(view: &mut crate::tab::View, doc: &Document, loc: &DocLocation, viewport: [f32; 2], scale: f32) -> bool {
    let Some((page, top)) = doc.locate(loc) else { return false };
    let n = view.layout.len();
    if n == 0 {
        return false;
    }
    let page = page.min(n - 1);
    let top = top.unwrap_or(0.0).max(0.0);
    view.stop_scroll_motion();
    view.scroll[1] = view.layout.tops[page] + top * view.layout.zoom;
    if view.layout.arrange.grid() {
        view.current = Some(page);
    }
    view.apply_scroll([viewport[0].max(1.0), viewport[1]], scale);
    true
}

fn start_reflow(s: &mut App, tab_id: u64, opts: ReflowOptions) {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return };
    let Some(doc) = s.tabs[index].doc.clone() else { return };
    if !doc.capabilities().is_reflowable() {
        return;
    }
    if s.tabs[index].book.anchors.is_none() {
        s.tabs[index].book.anchors = Some(capture_anchors(&s.tabs[index], &doc));
    }
    if let Some(old) = s.tabs[index].book.cancel.take() {
        old.cancel();
    }
    s.tabs[index].book.rx = None;
    s.tabs[index].book.generation = s.tabs[index].book.generation.wrapping_add(1);
    let generation = s.tabs[index].book.generation;
    let cancel = CancelToken::new();
    s.tabs[index].book.cancel = Some(cancel.clone());
    let base = doc.id();

    #[cfg(feature = "threads")]
    {
        let (tx, rx) = channel();
        s.tabs[index].book.rx = Some(rx);
        let job_doc = doc;
        let job_cancel = cancel;
        let spawned = crate::background::spawn("book-reflow", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Open);
            let result = job_doc.reflow(&opts, &job_cancel).map_err(|e| e.to_string());
            let _ = tx.send(Done { generation, base, result: DoneResult::Reflow(result) });
            crate::ocr::wake();
        });
        if spawned.is_err()
            && let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id)
        {
            tab.book.rx = None;
            tab.book.cancel = None;
        }
    }
    #[cfg(not(feature = "threads"))]
    {
        let result = doc.reflow(&opts, &cancel).map_err(|e| e.to_string());
        finish_reflow(s, tab_id, generation, base, result);
    }
}

fn start_settle(s: &mut App, tab_id: u64, base: u64, generation: u64) {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return };
    let Some(doc) = s.tabs[index].doc.clone() else { return };
    if doc.id() != base || s.tabs[index].book.generation != generation || !doc.capabilities().is_reflowable() {
        return;
    }
    if let Some(old) = s.tabs[index].book.cancel.take() {
        old.cancel();
    }
    s.tabs[index].book.rx = None;
    let cancel = CancelToken::new();
    s.tabs[index].book.cancel = Some(cancel.clone());

    #[cfg(feature = "threads")]
    {
        let (tx, rx) = channel();
        s.tabs[index].book.rx = Some(rx);
        let job_doc = doc;
        let job_cancel = cancel;
        let spawned = crate::background::spawn("book-settle", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Open);
            let result = job_doc.settle_pagination(&job_cancel).map_err(|e| e.to_string());
            let _ = tx.send(Done { generation, base, result: DoneResult::Settle(result) });
            crate::ocr::wake();
        });
        if spawned.is_err()
            && let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id)
        {
            tab.book.rx = None;
            tab.book.cancel = None;
        }
    }
    #[cfg(not(feature = "threads"))]
    {
        let result = doc.settle_pagination(&cancel).map_err(|e| e.to_string());
        finish_settle(s, tab_id, generation, base, result);
    }
}

fn finish_reflow(s: &mut App, tab_id: u64, generation: u64, base: u64, result: Result<Document, String>) -> bool {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return false };
    if s.tabs[index].book.generation != generation || s.tabs[index].doc.as_ref().map(Document::id) != Some(base) {
        return false;
    }
    s.tabs[index].book.rx = None;
    s.tabs[index].book.cancel = None;
    match result {
        Ok(new_doc) => {
            let anchors = s.tabs[index]
                .book
                .anchors
                .clone()
                .or_else(|| s.tabs[index].doc.as_ref().map(|d| capture_anchors(&s.tabs[index], d)))
                .unwrap_or_default();
            let provisional = matches!(new_doc.pagination_state(), PaginationState::Provisional { .. });
            let new_id = new_doc.id();
            if !swap_document(s, tab_id, new_doc, &anchors) {
                return false;
            }
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.book.anchors = provisional.then_some(anchors);
            }
            if provisional {
                start_settle(s, tab_id, new_id, generation);
            }
            true
        }
        Err(e) => {
            tracing::debug!("book reflow: {e}");
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.book.anchors = None;
            }
            false
        }
    }
}

fn finish_settle(s: &mut App, tab_id: u64, generation: u64, base: u64, result: Result<Option<Document>, String>) -> bool {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return false };
    if s.tabs[index].book.generation != generation || s.tabs[index].doc.as_ref().map(Document::id) != Some(base) {
        return false;
    }
    s.tabs[index].book.rx = None;
    s.tabs[index].book.cancel = None;
    match result {
        Ok(Some(new_doc)) => {
            let anchors = s.tabs[index]
                .book
                .anchors
                .clone()
                .or_else(|| s.tabs[index].doc.as_ref().map(|d| capture_anchors(&s.tabs[index], d)))
                .unwrap_or_default();
            let swapped = swap_document(s, tab_id, new_doc, &anchors);
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.book.anchors = None;
            }
            swapped
        }
        Ok(None) => {
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.book.anchors = None;
            }
            false
        }
        Err(e) => {
            tracing::debug!("book pagination: {e}");
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.book.anchors = None;
            }
            false
        }
    }
}

fn set_view_sizes(view: &mut crate::tab::View, sizes: Arc<Vec<reader_core::Size>>, viewport: [f32; 2], scale: f32) {
    let vp = [viewport[0].max(1.0), viewport[1]];
    let zoom = view.layout.zoom;
    let arrange = view.layout.arrange;
    view.stop_scroll_motion();
    view.layout = Layout::arranged(sizes, zoom, vp, scale, arrange);
}

fn swap_document(s: &mut App, tab_id: u64, new_doc: Document, anchors: &Anchors) -> bool {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return false };
    let (vp_default, scale) = (s.viewport, s.scale);
    let p1 = anchors.primary.as_ref().and_then(|loc| new_doc.locate(loc));
    let p2 = anchors.second.as_ref().and_then(|loc| new_doc.locate(loc));
    let hints: Vec<usize> = p1.into_iter().chain(p2).map(|(p, _)| p).collect();
    let sizes = Arc::new(new_doc.page_sizes_quick(&hints).0);
    let last = sizes.len().saturating_sub(1);
    let query: String;
    let old: Option<Document>;
    {
        let tab = &mut s.tabs[index];
        query = tab.search.query.clone();
        tab.search.stop();
        tab.search = crate::tab::Search::default();
        tab.view.selection = None;
        tab.view.nav.clear_links();
        if let Some(v) = &mut tab.second {
            v.selection = None;
            v.nav.clear_links();
        }
        tab.hints = None;
        tab.outline = crate::app::outline_rows(&new_doc.outline());
        tab.outline_loaded = true;
        tab.ov.rebuild(&tab.outline, false);
        tab.edit.selected.clear();
        tab.scene3d.on_doc_change();
        old = tab.doc.replace(new_doc.clone());

        let vp = if tab.view.viewport[0] > 0.0 { tab.view.viewport } else { vp_default };
        let old_page = if tab.view.layout.is_empty() { 0 } else { tab.view.layout.page_at(tab.view.scroll[1] + GAP).min(tab.view.layout.len() - 1) };
        set_view_sizes(&mut tab.view, sizes.clone(), vp, scale);
        if sizes.is_empty() {
            // Nothing to lay out.
        } else if let Some((page, top)) = p1.or(Some((old_page.min(last), Some(0.0)))) {
            let page = page.min(last);
            tab.view.scroll[1] = tab.view.layout.tops[page] + top.unwrap_or(0.0).max(0.0) * tab.view.layout.zoom;
            if tab.view.layout.arrange.grid() {
                tab.view.current = Some(page);
            }
            tab.view.apply_scroll([vp[0].max(1.0), vp[1]], scale);
        } else {
            tab.view.apply_scroll([vp[0].max(1.0), vp[1]], scale);
        }

        if let Some(v) = &mut tab.second {
            let svp = if v.viewport[0] > 0.0 { v.viewport } else { vp_default };
            let old_page = if v.layout.is_empty() { 0 } else { v.layout.page_at(v.scroll[1] + GAP).min(v.layout.len() - 1) };
            set_view_sizes(v, sizes.clone(), svp, scale);
            if !sizes.is_empty()
                && let Some((page, top)) = p2.or(p1).or(Some((old_page.min(last), Some(0.0))))
            {
                let page = page.min(last);
                v.scroll[1] = v.layout.tops[page] + top.unwrap_or(0.0).max(0.0) * v.layout.zoom;
                if v.layout.arrange.grid() {
                    v.current = Some(page);
                }
                v.apply_scroll([svp[0].max(1.0), svp[1]], scale);
            } else {
                v.apply_scroll([svp[0].max(1.0), svp[1]], scale);
            }
        }
    }
    crate::media::replaced(&mut s.media, old.as_ref(), &new_doc);
    if let Some(old) = old {
        let o = old.id();
        let shared = s.tabs.iter().any(|t| t.doc.as_ref().is_some_and(|d| d.id() == o));
        if !shared {
            s.staged.retain(|k, _| k.doc != o);
            s.renderer.forget(o);
            if let Some(g) = &s.gpu {
                g.forget(o);
            }
            s.tiles.retain(|k, _| k.doc != o);
            s.edit.thumbs.retain(|k, _| k.doc != o);
            s.ocr.forget(o);
            crate::link_preview::forget_doc(s, o);
            s.prefetch.forget(o);
            s.prefetched.retain(|(d, _)| *d != o);
        }
    }
    if index == s.active {
        crate::edit::sync_panel(s);
    }
    if !query.trim().is_empty() {
        s.start_search_in(index, query);
    }
    crate::tiles::sync(s);
    s.mark_dirty();
    true
}

/// Called when a document finishes opening: restore its flow place, apply the book preferences
/// when they differ from its current layout, and settle provisional pagination in the background.
pub fn on_opened(s: &mut App, tab_id: u64) {
    let Some(index) = s.tabs.iter().position(|t| t.id == tab_id) else { return };
    let Some(doc) = s.tabs[index].doc.clone() else { return };
    if !doc.capabilities().is_reflowable() {
        return;
    }
    let restore = s.tabs[index].book.restore_location.take();
    let restore_second = s.tabs[index].book.restore_second.take();
    let (vp_default, scale) = (s.viewport, s.scale);
    {
        let tab = &mut s.tabs[index];
        tab.book.begin_open();
        tab.reading = Default::default();
        if let Some(loc) = &restore {
            let vp = if tab.view.viewport[0] > 0.0 { tab.view.viewport } else { vp_default };
            let _ = place_at(&mut tab.view, &doc, loc, vp, scale);
        }
        if let Some(loc) = &restore_second
            && let Some(v) = &mut tab.second
        {
            let vp = if v.viewport[0] > 0.0 { v.viewport } else { vp_default };
            let _ = place_at(v, &doc, loc, vp, scale);
        }
        if restore.is_some() || restore_second.is_some() {
            tab.book.anchors = Some(Anchors { primary: restore, second: restore_second });
        }
    }
    let prefs = Prefs::configured();
    let Some(base) = doc.reflow_options().cloned() else { return };
    let opts = prefs.apply_to(&base);
    if !same_options(&opts, &base) {
        start_reflow(s, tab_id, opts);
    } else if matches!(doc.pagination_state(), PaginationState::Provisional { .. })
        && let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id)
    {
        if tab.book.anchors.is_none() {
            tab.book.anchors = Some(capture_anchors(tab, &doc));
        }
        tab.book.generation = tab.book.generation.wrapping_add(1);
        let generation = tab.book.generation;
        start_settle(s, tab_id, doc.id(), generation);
    }
}

/// Drain finished reflows and pagination settles. True when the document changed.
pub fn poll(s: &mut App) -> bool {
    let mut done = Vec::new();
    let mut disconnected = Vec::new();
    for tab in &mut s.tabs {
        let Some(rx) = &tab.book.rx else { continue };
        let mut got = false;
        loop {
            match rx.try_recv() {
                Ok(d) => {
                    got = true;
                    done.push((tab.id, d));
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !got {
                        disconnected.push(tab.id);
                    }
                    break;
                }
            }
        }
    }
    let mut changed = false;
    for (tab_id, d) in done {
        changed |= match d.result {
            DoneResult::Reflow(result) => finish_reflow(s, tab_id, d.generation, d.base, result),
            DoneResult::Settle(result) => finish_settle(s, tab_id, d.generation, d.base, result),
        };
    }
    for tab_id in disconnected {
        if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id)
            && tab.book.rx.take().is_some()
        {
            tab.book.cancel = None;
            tab.book.anchors = None;
            changed = true;
        }
    }
    changed
}

fn aa_trigger(s: &App, k: &Kit) -> El {
    IconButton::new(&crate::reading::view::AA)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::mobile_text_options())
        .expanded(s.tab().is_some_and(|t| t.book.open))
        .on_press(toggle_and_focus)
        .build(k)
        .key("book-aa")
        .preserve_focus_on_press(true)
}

/// The toolbar's Aa button for a reflowable document.
pub fn button(s: &App, k: &Kit) -> El {
    popover(s, k).trigger(aa_trigger(s, k)).build(k, &mut Vec::new())
}

fn popover(s: &App, _k: &Kit) -> Popover {
    let open = s.tab().is_some_and(|t| t.book.open);
    Popover::new("book-aa-pop")
        .label(t::mobile_text_options())
        .open(open)
        .placement(Placement::BottomEnd)
        .on_close(|s: &mut App| {
            if let Some(t) = s.tab_mut() {
                t.book.open = false;
            }
        })
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(tab) = s.tab() else { return };
    if !tab.book.open || !tab.doc.as_ref().is_some_and(|d| d.capabilities().is_reflowable()) {
        return;
    }
    let Some(doc) = tab.doc.as_ref() else { return };
    let prefs = Prefs::configured();
    let c = &k.c;
    let rtl = doc.info().right_to_left();
    let mut body = col().gap(10.0);

    let step = |label: &str, help: &str, delta: i64, key: &'static str| {
        Button::new(label.to_string())
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Regular)
            .help(help.to_string())
            .on_press(move |s: &mut App| step_size(s, delta))
            .build(k)
            .key(key)
            .label(help.to_string())
    };
    let size = row()
        .gap(8.0)
        .center_y()
        .child(step("A−", t::reading_smaller(), -1, "book-smaller"))
        .child(text(t::reading_points(format!("{}", prefs.size))).font(k.ty.small.features("'tnum' 1")).color(c.text_muted).grow(1.0).align(rune::Align::Center))
        .child(step("A+", t::reading_bigger(), 1, "book-bigger"));
    body = body.child(size);

    let faces = [t::book_original(), t::reading_serif(), t::reading_sans(), t::hf_font_mono()];
    let spacings = [t::book_spacing_compact(), t::book_spacing_normal(), t::book_spacing_relaxed()];
    let margins = [t::book_margins_narrow(), t::book_margins_normal(), t::book_margins_wide()];
    let aligns = [t::book_original(), if rtl { t::book_align_right() } else { t::book_align_left() }, t::book_align_justified()];
    let fits = |w: f32| {
        SegmentedControl::new(&faces, None).width(Some(w)).labels_fit(k)
            && SegmentedControl::new(&spacings, None).width(Some(w)).labels_fit(k)
            && SegmentedControl::new(&margins, None).width(Some(w)).labels_fit(k)
            && SegmentedControl::new(&aligns, None).width(Some(w)).labels_fit(k)
    };
    let w = (0..=18).map(|n| 232.0 + 16.0 * n as f32).find(|&w| fits(w)).unwrap_or(520.0);
    body = body.w(w);

    let section = |label: &str, control: El| {
        col().w_full().gap(4.0).child(text(label.to_string()).font(k.ty.small).color(c.text_muted)).child(control)
    };

    let font_at = match prefs.font {
        Font::Publisher => 0,
        Font::Serif => 1,
        Font::Sans => 2,
        Font::Mono => 3,
    };
    let face = SegmentedControl::new(&faces, Some(font_at))
        .width(Some(w))
        .label(t::reading_face().to_string())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            set_font(s, match i { 1 => Font::Serif, 2 => Font::Sans, 3 => Font::Mono, _ => Font::Publisher });
        })
        .build(k);
    body = body.child(section(t::reading_face(), face));

    let spacing_at = match prefs.spacing {
        Spacing::Compact => 0,
        Spacing::Normal => 1,
        Spacing::Relaxed => 2,
    };
    let spacing = SegmentedControl::new(&spacings, Some(spacing_at))
        .width(Some(w))
        .label(t::book_line_spacing().to_string())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            set_spacing(s, match i { 0 => Spacing::Compact, 2 => Spacing::Relaxed, _ => Spacing::Normal });
        })
        .build(k);
    body = body.child(section(t::book_line_spacing(), spacing));

    let margins_at = match prefs.margins {
        Margins::Narrow => 0,
        Margins::Normal => 1,
        Margins::Wide => 2,
    };
    let margin = SegmentedControl::new(&margins, Some(margins_at))
        .width(Some(w))
        .label(t::size_mode_margins().to_string())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            set_margins(s, match i { 0 => Margins::Narrow, 2 => Margins::Wide, _ => Margins::Normal });
        })
        .build(k);
    body = body.child(section(t::size_mode_margins(), margin));

    let align_at = match prefs.align {
        Align::Publisher => 0,
        Align::Start => 1,
        Align::Justify => 2,
    };
    let alignment = SegmentedControl::new(&aligns, Some(align_at))
        .width(Some(w))
        .label(t::book_alignment().to_string())
        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
            set_align(s, match i { 0 => Align::Publisher, 2 => Align::Justify, _ => Align::Start });
        })
        .build(k);
    body = body.child(section(t::book_alignment(), alignment));

    let switch = |label: &str, on: bool, key: &'static str, f: fn(&mut App, bool)| {
        row()
            .w_full()
            .justify_between()
            .center_y()
            .gap(8.0)
            .child(text(label.to_string()).font(k.ty.small).color(c.text_muted))
            .child(Switch::new(on).label(label.to_string()).hide_label().on_toggle(move |s: &mut App| f(s, !on)).build(crate::chrome::switch_kit(k.dark)).key(key))
    };
    body = body.child(switch(t::book_hyphenate(), prefs.hyphenate, "book-hyphenate", set_hyphenate));
    body = body.child(switch(t::book_keep_styles(), prefs.styles, "book-styles", set_styles));

    if !prefs.is_default() {
        body = body.child(
            Button::new(t::reset_to_default())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut App| reset(s))
                .build(k)
                .key("book-reset"),
        );
    }

    let body = body.on_press(|_: &mut App| {}).role("group");
    let _ = popover(s, k).trigger(aa_trigger(s, k)).padding(12.0).child(body).build(k, layer);
}
