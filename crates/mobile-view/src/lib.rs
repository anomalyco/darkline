//! A touch-first document surface. Hosts own the Rune state and handle file and platform requests.
//! Call `tick` from poll (seconds on Rune's clock) and drain `take_request` after dispatch.
mod editing;
mod export;
mod forms;
mod gesture;
mod markup;
mod navigation;
mod organize;
mod placement;
mod recents;
mod render;
mod replace;
mod search;
mod selection;
mod signature;
mod ui;

pub use gesture::Phase;
use reader_core::{Document, PageTheme, Point, Rect, Selection};
use reader_ops::edit::{EditDoc, Op};
use reader_view_core::layout::Layout;
pub use recents::{RecentChange, RecentFile};
use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_kit::Kit;
use rune_theme_opencode::icons as ic;
pub use rune_theme_opencode::kit;
use std::sync::Arc;
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Tool {
    Highlight,
    Underline,
    Strikeout,
    Ink,
    Note,
    AddText,
    EditText,
    Signature,
    Stamp,
    Redact,
}
/// Settings' appearance: follow the system, or keep light or dark explicitly.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}
impl Appearance {
    /// The theme for this choice when the system is light or dark.
    pub fn dark(self, system_dark: bool) -> bool {
        match self {
            Self::System => system_dark,
            Self::Light => false,
            Self::Dark => true,
        }
    }
    /// The stored form in the browser's scoped storage.
    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
    pub fn from_id(value: &str) -> Self {
        match value {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sheet {
    Pages,
    Outline,
    Bookmarks,
    Find,
    Read,
    Tools,
    Colour,
    Sign,
    More,
    Save,
    Settings,
    Arrange,
    Layers,
    Export,
    Ocr,
    Input,
    Close,
    Privacy,
    Note,
    ConfirmRedaction,
}
pub enum Request {
    Open,
    Download(String, Vec<u8>),
    Share(String, Vec<u8>),
    DriveOpen,
    DriveSave(String, Vec<u8>),
    Copy(String),
    External(String),
    Ocr(Document),
    Save(String, Vec<u8>),
    SignFont,
    SignImage,
    SignSave(String, reader_ops::edit::sign::Signature),
    SignDelete(String),
}

/// Implement this on the embedding application's state and call `embedded::<YourState>`.
pub trait Host: 'static {
    fn mobile(&mut self) -> &mut MobileView;
}
impl Host for MobileView {
    fn mobile(&mut self) -> &mut Self {
        self
    }
}

pub struct MobileView {
    doc: Option<Document>,
    base: Option<Document>,
    edit: Option<EditDoc>,
    page_keys: Vec<u64>,
    name: String,
    saved: u64,
    layout: Layout,
    viewport: [f32; 2],
    scale: f32,
    scroll: [f32; 2],
    offset: rune::Live<[f32; 2]>,
    fit: f32,
    chrome: bool,
    sheet: Option<Sheet>,
    selection: Option<Selection>,
    tool: Option<Tool>,
    colours: std::collections::HashMap<Tool, markup::Swatch>,
    sign: signature::State,
    stroke: Vec<Point>,
    feedback: Vec<(usize, markup::Feedback)>,
    target: (usize, Point),
    input: rune::TextEdit,
    field: Option<String>,
    field_at: Option<(usize, Rect)>,
    committed_field: Option<((usize, Rect), forms::TextOptions, String)>,
    field_options: forms::TextOptions,
    choice: Option<forms::Choice>,
    error: Option<String>,
    retry: Option<fn(&mut Self)>,
    pub dark: bool,
    pub appearance: Appearance,
    system_dark: bool,
    dark_pages_default: bool,
    page_theme_override: Option<PageTheme>,
    pub reading: bool,
    pub serif: bool,
    pub font_size: f32,
    pub paper: u8,
    search: search::Search,
    gesture: gesture::Gesture,
    paint: render::Paint,
    requests: std::collections::VecDeque<Request>,
    recents: recents::Recents,
    pub insets: [f32; 4],
    pub brand: String,
    pub progress: Option<String>,
    pub whats_new: reader_view_core::releases::WhatsNew,
    sheet_offset: f32,
    grid: usize,
    thumbs: Vec<(usize, rune::Pixels)>,
    read_page: usize,
    flow: Option<ui::ReadingPage>,
}
impl Default for MobileView {
    fn default() -> Self {
        Self::new()
    }
}
impl MobileView {
    pub fn new() -> Self {
        Self {
            doc: None,
            base: None,
            edit: None,
            page_keys: Vec::new(),
            name: String::new(),
            saved: 0,
            layout: Layout::default(),
            viewport: [390., 844.],
            scale: 1.,
            scroll: [0.; 2],
            offset: rune::Live::new([0.; 2]),
            fit: 1.,
            chrome: true,
            sheet: None,
            selection: None,
            tool: None,
            colours: Default::default(),
            sign: Default::default(),
            stroke: vec![],
            feedback: Vec::new(),
            target: (0, Point::default()),
            input: rune::TextEdit::new(""),
            field: None,
            field_at: None,
            committed_field: None,
            field_options: Default::default(),
            choice: None,
            error: None,
            retry: None,
            dark: false,
            appearance: Appearance::System,
            system_dark: false,
            dark_pages_default: false,
            page_theme_override: None,
            reading: false,
            serif: true,
            font_size: 19.,
            paper: 3,
            search: Default::default(),
            gesture: Default::default(),
            paint: Default::default(),
            requests: Default::default(),
            recents: Default::default(),
            insets: [0.; 4],
            brand: String::new(),
            progress: None,
            whats_new: Default::default(),
            sheet_offset: 0.,
            grid: 0,
            thumbs: vec![],
            read_page: 0,
            flow: None,
        }
    }
    /// The system's light/dark preference; System follows it live while Light and Dark keep their choice.
    pub fn set_system_dark(&mut self, dark: bool) -> bool {
        self.system_dark = dark;
        let effective = self.appearance.dark(dark);
        let changed = self.dark != effective;
        self.dark = effective;
        changed
    }
    /// Settings' Appearance choice, applied at once.
    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
        self.dark = appearance.dark(self.system_dark);
    }
    /// Override page colours for this document only, including previews of edits.
    pub fn set_dark_pages(&mut self, dark: bool) {
        if dark != self.dark_pages() {
            self.thumbs.clear();
        }
        self.page_theme_override = (dark != self.dark_pages_default).then_some(PageTheme::from_dark(dark));
    }
    fn page_theme(&self) -> PageTheme {
        self.page_theme_override.unwrap_or(PageTheme::from_dark(self.dark_pages_default))
    }
    pub fn dark_pages(&self) -> bool {
        self.page_theme() == PageTheme::Night
    }
    /// Only the Settings choice is persisted by the host.
    pub fn set_dark_pages_default(&mut self, dark: bool) {
        if self.page_theme_override.is_none() && self.dark_pages_default != dark {
            self.thumbs.clear();
        }
        if self.page_theme_override == Some(PageTheme::from_dark(dark)) {
            self.page_theme_override = None;
        }
        self.dark_pages_default = dark;
    }
    pub fn dark_pages_default(&self) -> bool {
        self.dark_pages_default
    }
    pub fn open(&mut self, name: impl Into<String>, bytes: Arc<[u8]>) -> Result<(), String> {
        self.open_bytes(name, bytes.to_vec())
    }
    pub fn open_bytes(&mut self, name: impl Into<String>, bytes: Vec<u8>) -> Result<(), String> {
        self.open_document(name, Document::from_bytes(bytes, None).map_err(|e| e.to_string())?)
    }
    pub fn open_document(&mut self, name: impl Into<String>, doc: Document) -> Result<(), String> {
        self.load_document(name.into(), doc.clone())?;
        self.remember(doc);
        Ok(())
    }
    fn load_document(&mut self, name: String, doc: Document) -> Result<(), String> {
        if doc.page_count() == 0 {
            return Err("This document has no pages".into());
        }
        if self.dirty() {
            return Err("Save your changes before opening another document".into());
        }
        self.close();
        self.name = name;
        self.base = Some(doc.clone());
        self.refresh(doc);
        self.relayout(1.);
        Ok(())
    }
    fn close(&mut self) {
        self.finish_recent();
        self.base = None;
        self.flow = None;
        self.sign.pending = None;
        self.paint.clear();
        self.feedback.clear();
        self.page_theme_override = None;
        self.committed_field = None;
        self.doc = None;
        self.edit = None;
        self.page_keys.clear();
        self.saved = 0;
        self.selection = None;
        self.chrome = true;
        self.scroll = [0.; 2];
        self.layout = Layout::default();
        self.gesture = Default::default();
        self.reading = false;
        self.show(None);
        self.tool = None;
        self.error = None;
        self.retry = None;
        self.input = rune::TextEdit::new("");
        self.stroke.clear();
        self.thumbs.clear();
        self.search = Default::default();
    }
    pub fn document(&self) -> Option<&Document> {
        self.doc.as_ref()
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn request(&mut self, r: Request) {
        self.requests.push_back(r);
    }
    pub fn take_request(&mut self) -> Option<Request> {
        self.requests.pop_front()
    }
    pub fn report(&mut self, error: impl Into<String>) {
        self.retry = None;
        self.error = Some(error.into());
    }
    pub fn drive_failed(&mut self, saving: bool) {
        use reader_i18n::t;
        self.report(if saving { t::drive_save_failed(&self.name) } else { t::drive_open_failed().into() });
        self.retry = Some(if saving { |s| s.send_pdf(Request::DriveSave) } else { |s| s.request(Request::DriveOpen) });
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn show(&mut self, sheet: Option<Sheet>) {
        let find_changed = (self.sheet == Some(Sheet::Find)) != (sheet == Some(Sheet::Find));
        self.sheet = sheet;
        self.sheet_offset = 0.;
        if find_changed && !self.layout.is_empty() {
            self.relayout(self.zoom() / self.fit);
        }
        self.chrome = true;
        if sheet.is_some() {
            self.gesture = Default::default();
        }
        if sheet != Some(Sheet::Input) {
            self.clear_form();
            self.pan(0., 0.);
        }
        if sheet != Some(Sheet::Find) {
            self.search = Default::default();
        }
        if sheet == Some(Sheet::Find) {
            self.input = rune::TextEdit::new("");
            self.reading = false;
        }
        if sheet == Some(Sheet::Pages) {
            self.grid = self.page() / 6 * 6;
            self.thumbs.clear();
        }
        if sheet == Some(Sheet::Read) {
            self.sign.pending = None;
            self.read_page = self.page();
            self.reading = true;
            self.selection = None;
            self.tool = None;
        }
    }
    pub fn sheet(&self) -> Option<Sheet> {
        self.sheet
    }
    pub fn tool(&self) -> Option<Tool> {
        self.tool
    }
    pub fn page(&self) -> usize {
        if self.reading {
            self.read_page
        } else if self.layout.is_empty() {
            0
        } else {
            self.layout.page_at(self.scroll[1] + self.viewport[1] * 0.35)
        }
    }
    pub fn goto(&mut self, page: usize) {
        if page >= self.layout.len() {
            return;
        }
        self.read_page = page;
        self.scroll = [(self.layout.lefts[page] - 12.).max(0.), self.layout.tops[page] - 64. - self.insets[0]];
        self.pan(0., 0.);
    }
    pub fn scroll(&self) -> [f32; 2] {
        self.scroll
    }
    fn visible(&self) -> std::ops::Range<usize> {
        self.layout.range(self.scroll[1], self.scroll[1] + self.viewport[1])
    }

    fn origin(&self) -> f32 {
        self.layout.tops.get(self.visible().start).copied().unwrap_or_default()
    }

    fn position_pages(&self) {
        let offset = [-self.scroll[0], self.origin() - self.scroll[1]];
        if offset != self.offset.get() {
            self.offset.snap(offset);
        }
    }

    pub fn pan(&mut self, dx: f32, dy: f32) {
        for (i, (d, len)) in [(dx, self.layout.width), (dy, self.layout.height)].into_iter().enumerate() {
            if d.is_finite() {
                let keyboard = if i == 1 && self.field_at.is_some() { self.insets[2] } else { 0. };
                self.scroll[i] = (self.scroll[i] + d).clamp(0., (len + keyboard - self.viewport[i]).max(0.));
            }
        }
        self.position_pages();
    }
    pub fn zoom(&self) -> f32 {
        self.layout.zoom
    }
    fn relayout(&mut self, ratio: f32) {
        let widest = self.layout.sizes.iter().map(|s| s.w).fold(1., f32::max);
        self.fit = ((self.viewport[0] - 16. - self.insets[1] - self.insets[3]).max(1.) / widest).clamp(0.01, 8.);
        let z = (self.fit * ratio).clamp(self.fit, 16.);
        self.layout = Layout::new(self.layout.sizes.clone(), z, self.viewport, self.scale);
        // Reserve just the leading and trailing gutters. Pages scroll under the bars;
        // hiding the chrome never shifts text out from under a finger.
        if let Some(&first) = self.layout.tops.first() {
            let header = if self.sheet == Some(Sheet::Find) { 128. } else { 64. };
            let lead = ((header + self.insets[0] - first).max(0.) * self.scale).round() / self.scale;
            for y in self.layout.tops.iter_mut().chain(&mut self.layout.row_tops).chain(&mut self.layout.row_bottoms) {
                *y += lead;
            }
            let dock = if self.viewport[0] - self.insets[1] - self.insets[3] >= 680. { 68. } else { 124. };
            self.layout.height += lead + (dock + self.insets[2] - first).max(0.);
        }
        self.pan(0., 0.);
    }
    fn anchor(&self, p: Point) -> (usize, Point) {
        self.layout.to_page(Point::new(p.x + self.scroll[0], p.y + self.scroll[1]))
    }
    fn restore(&mut self, anchor: (usize, Point), at: Point) {
        if anchor.0 < self.layout.len() {
            let p = self.layout.to_view(anchor.0, anchor.1);
            self.scroll = [p.x - at.x, p.y - at.y];
            self.pan(0., 0.);
        }
    }
    pub fn resize(&mut self, size: [f32; 2], scale: f32) {
        if size.iter().any(|&v| !v.is_finite() || v <= 0.) || !scale.is_finite() || scale <= 0. {
            return;
        }
        if self.viewport == size && self.scale == scale {
            return;
        }
        let anchor = (!self.layout.is_empty()).then(|| self.anchor(Point::new(self.viewport[0] * 0.5, 0.)));
        self.viewport = size;
        self.scale = scale;
        self.relayout(self.zoom() / self.fit);
        if let Some(a) = anchor {
            self.restore(a, Point::new(size[0] * 0.5, 0.));
        }
    }
    pub fn zoom_at(&mut self, factor: f32, at: Point) {
        if self.layout.is_empty() || !factor.is_finite() || factor <= 0. {
            return;
        }
        let anchor = self.anchor(at);
        self.relayout(self.zoom() * factor / self.fit);
        self.restore(anchor, at);
    }
    pub fn chrome(&self) -> bool {
        self.chrome
    }
    pub fn selection(&self) -> Option<&Selection> {
        self.selection.as_ref()
    }
    pub fn revision(&self) -> u64 {
        self.edit.as_ref().map_or(0, EditDoc::state_mark)
    }
    pub fn dirty(&self) -> bool {
        self.revision() != self.saved
    }
    pub fn saved(&mut self, revision: u64) {
        // A save that finished after another edit or document must not clean its state.
        if self.revision() == revision {
            self.saved = revision;
            self.remember_saved();
        }
    }
    fn refresh(&mut self, doc: Document) {
        let ratio = self.zoom() / self.fit;
        self.flow = None;
        self.committed_field = None;
        let sizes = doc.page_sizes();
        if let Some(edit) = &self.edit {
            let keys = edit.page_keys();
            let kept = |i: usize| keys.get(i).is_some_and(|key| Some(key) == self.page_keys.get(i));
            self.paint.replace(&doc, &self.layout, &sizes, kept);
            self.thumbs.retain(|(i, _)| kept(*i));
            self.page_keys = keys;
        } else {
            self.thumbs.clear();
        }
        self.doc = Some(doc);
        if *self.layout.sizes != sizes {
            self.layout.sizes = Arc::new(sizes);
            self.relayout(ratio);
        }
        self.selection = None;
        self.search = Default::default();
        self.read_page = self.read_page.min(self.layout.len().saturating_sub(1));
    }
    pub fn copy(&mut self) {
        let value = self.selected_text();
        if !value.is_empty() {
            self.request(Request::Copy(value));
            self.selection = None;
        }
    }
    pub fn select_tool(&mut self, t: Tool) {
        self.show(None);
        self.sign.pending = None;
        self.reading = false;
        let has_selection = self.selection.as_ref().is_some_and(|s| !s.is_empty());
        if has_selection {
            if t == Tool::Redact {
                self.show(Some(Sheet::ConfirmRedaction));
                return;
            }
            if matches!(t, Tool::Highlight | Tool::Underline | Tool::Strikeout) {
                if let Err(e) = self.mark(t) {
                    self.report(e);
                    return;
                }
                // A tool already on stays on for the next passage; a one-off selection-bar
                // action leaves no tool armed (the page returns to pan).
                self.selection = None;
                return;
            }
            if matches!(t, Tool::EditText | Tool::Note) {
                if let Some((page, r)) = self.selected_rects().first() {
                    self.target = (*page, Point::new(r.x0, r.y0));
                }
                if t == Tool::Note {
                    self.selection = None;
                }
                self.begin_input(t);
                return;
            }
        }
        self.tool = (self.tool != Some(t)).then_some(t);
        self.selection = None;
    }
    fn begin_input(&mut self, t: Tool) {
        self.clear_form();
        self.tool = Some(t);
        self.input = rune::TextEdit::new(if t == Tool::EditText { self.selected_text() } else { String::new() });
        self.show(Some(Sheet::Input));
    }
    fn tap(&mut self, at: Point) {
        if self.selection.take().is_some() {
            return;
        }
        let (page, p) = self.anchor(at);
        if self.field.is_some() {
            self.finish_form_input();
            if self.field.is_none() {
                self.activate_field(page, p);
            }
            return;
        }
        self.target = (page, p);
        if self.place_pending_signature(page, p) {
            return;
        }
        match self.tool {
            Some(t @ (Tool::Note | Tool::AddText | Tool::Stamp)) => self.begin_input(t),
            Some(t @ (Tool::Highlight | Tool::Underline | Tool::Strikeout | Tool::Redact | Tool::EditText)) => {
                self.select_word(at);
                if self.selection.as_ref().is_some_and(|s| !s.is_empty()) {
                    self.select_tool(t);
                } else {
                    self.selection = None;
                }
            }
            Some(_) => {}
            None => {
                if let Some(note) = self.doc.as_ref().and_then(|doc| {
                    doc.annots(page)
                        .iter()
                        .rev()
                        .find(|a| {
                            a.note()
                                && a.reply_to.is_none()
                                && ((p.x - a.rect[0]) * self.zoom() - 10.).abs() <= 24.
                                && ((p.y - a.rect[1]) * self.zoom() - 10.).abs() <= 24.
                        })
                        .cloned()
                }) {
                    self.input = rune::TextEdit::new(note.contents.unwrap_or_default());
                    self.show(Some(Sheet::Note));
                    return;
                }
                if !self.activate_field(page, p) && !self.activate_link(page, p) {
                    self.chrome = !self.chrome;
                }
            }
        }
    }
    fn double_tap(&mut self, at: Point) {
        self.zoom_at(if self.zoom() > self.fit * 1.1 { self.fit / self.zoom() } else { 2.5 }, at);
    }
    pub fn back(&mut self) {
        if self.whats_new.open {
            self.dismiss_whats_new();
        } else if self.sheet.is_some() {
            self.show(None);
        } else if self.reading {
            self.reading = false;
            self.goto(self.read_page);
        } else if self.tool.is_some() || self.selection.is_some() || self.sign.pending.is_some() {
            self.tool = None;
            self.selection = None;
            self.sign.pending = None;
        } else if self.dirty() {
            self.show(Some(Sheet::Close));
        } else {
            self.close();
        }
    }
    pub fn tick(&mut self, now: f64) -> bool {
        let (changed, moving) = self.update(now);
        changed || moving
    }

    /// A live translation needs another animation tick, but not a rebuild of
    /// the document, toolbar and every page overlay.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let (changed, moving) = self.update(now);
        if changed || moving {
            tx.wake_after(std::time::Duration::ZERO);
        }
        changed
    }

    fn update(&mut self, now: f64) -> (bool, bool) {
        let before = (self.visible(), self.page(), self.scroll);
        let moving = self.animate(now);
        let mut changed = moving && (before.2 == self.scroll || !self.live_pan(before.0, before.1));
        changed |= self.reveal_field();
        self.remember_position(!moving && !changed && self.gesture.at_rest());
        changed |= self.search_tick();
        changed |= self.prepare_reading();
        changed |= self.thumbnail_tick();
        if let Some(doc) = &self.doc {
            changed |= self.paint.sync(doc, &self.layout, self.scroll, self.viewport, self.page_theme(), self.gesture.active());
            self.feedback.retain(|(page, _)| self.paint.replacing(*page));
        }
        if let Some(((page, _), _, _)) = &self.committed_field && !self.paint.replacing(*page) {
            self.committed_field = None;
            changed = true;
        }
        (changed, moving)
    }

    fn live_pan(&self, visible: std::ops::Range<usize>, page: usize) -> bool {
        !self.reading && self.sheet.is_none() && self.selection.is_none() && self.visible() == visible && self.page() == page
    }
}
