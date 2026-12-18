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
mod render;
mod replace;
mod search;
mod selection;
mod ui;

pub use gesture::Phase;
use reader_core::{Document, Point, Rect, Selection};
use reader_ops::edit::{EditDoc, Op};
use reader_view_core::layout::Layout;
use rune::{Color, El, Tx, col, el, icon, row, text};
use rune_kit::Kit;
use rune_theme_opencode::icons as ic;
pub use rune_theme_opencode::kit;
use std::sync::Arc;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sheet {
    Pages,
    Outline,
    Bookmarks,
    Find,
    Read,
    Tools,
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
    name: String,
    saved: u64,
    layout: Layout,
    viewport: [f32; 2],
    scale: f32,
    scroll: [f32; 2],
    fit: f32,
    chrome: bool,
    sheet: Option<Sheet>,
    selection: Option<Selection>,
    tool: Option<Tool>,
    stroke: Vec<Point>,
    target: (usize, Point),
    input: rune::TextEdit,
    field: Option<String>,
    error: Option<String>,
    pub dark: bool,
    pub reading: bool,
    pub serif: bool,
    pub font_size: f32,
    pub paper: u8,
    search: search::Search,
    gesture: gesture::Gesture,
    paint: render::Paint,
    requests: std::collections::VecDeque<Request>,
    recents: Vec<(String, Document)>,
    pub insets: [f32; 4],
    pub brand: String,
    pub progress: Option<String>,
    pub whats_new: reader_view_core::releases::WhatsNew,
    sheet_offset: f32,
    grid: usize,
    thumbs: Vec<(usize, rune::Pixels)>,
    read_page: usize,
    flow: Option<(u64, usize, Vec<reader_export::FlowBlock>)>,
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
            name: String::new(),
            saved: 0,
            layout: Layout::default(),
            viewport: [390., 844.],
            scale: 1.,
            scroll: [0.; 2],
            fit: 1.,
            chrome: true,
            sheet: None,
            selection: None,
            tool: None,
            stroke: vec![],
            target: (0, Point::default()),
            input: rune::TextEdit::new(""),
            field: None,
            error: None,
            dark: false,
            reading: false,
            serif: true,
            font_size: 19.,
            paper: 0,
            search: Default::default(),
            gesture: Default::default(),
            paint: Default::default(),
            requests: Default::default(),
            recents: vec![],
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
    pub fn open(&mut self, name: impl Into<String>, bytes: Arc<[u8]>) -> Result<(), String> {
        self.open_bytes(name, bytes.to_vec())
    }
    pub fn open_bytes(&mut self, name: impl Into<String>, bytes: Vec<u8>) -> Result<(), String> {
        self.open_document(name, Document::from_bytes(bytes, None).map_err(|e| e.to_string())?)
    }
    pub fn open_document(&mut self, name: impl Into<String>, doc: Document) -> Result<(), String> {
        if doc.page_count() == 0 {
            return Err("This document has no pages".into());
        }
        if self.dirty() {
            return Err("Save your changes before opening another document".into());
        }
        self.close();
        self.name = name.into();
        self.base = Some(doc.clone());
        self.refresh(doc);
        self.relayout(1.);
        Ok(())
    }
    fn close(&mut self) {
        if let Some(base) = self.base.take() {
            let doc = if !self.dirty() && self.saved != 0 { self.doc.clone().unwrap_or(base) } else { base };
            self.recents.retain(|(_, d)| d.id() != doc.id());
            self.recents.insert(0, (self.name.clone(), doc));
            self.recents.truncate(4);
        }
        self.flow = None;
        self.doc = None;
        self.edit = None;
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
        self.error = Some(error.into());
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn show(&mut self, sheet: Option<Sheet>) {
        self.sheet = sheet;
        self.sheet_offset = 0.;
        self.chrome = true;
        if sheet.is_some() {
            self.gesture = Default::default();
        }
        if sheet != Some(Sheet::Input) {
            self.field = None;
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
    pub fn pan(&mut self, dx: f32, dy: f32) {
        for (i, (d, len)) in [(dx, self.layout.width), (dy, self.layout.height)].into_iter().enumerate() {
            if d.is_finite() {
                self.scroll[i] = (self.scroll[i] + d).clamp(0., (len - self.viewport[i]).max(0.));
            }
        }
    }
    pub fn zoom(&self) -> f32 {
        self.layout.zoom
    }
    fn relayout(&mut self, ratio: f32) {
        let widest = self.layout.sizes.iter().map(|s| s.w).fold(1., f32::max);
        self.fit = ((self.viewport[0] - 16.).max(1.) / widest).clamp(0.01, 8.);
        let z = (self.fit * ratio).clamp(self.fit, 16.);
        self.layout = Layout::new(self.layout.sizes.clone(), z, self.viewport, self.scale);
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
        self.saved = revision;
    }
    fn refresh(&mut self, doc: Document) {
        let ratio = self.zoom() / self.fit;
        self.flow = None;
        self.layout.sizes = Arc::new(doc.page_sizes());
        self.doc = Some(doc);
        self.relayout(ratio);
        self.selection = None;
        self.thumbs.clear();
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
        self.reading = false;
        if self.selection.is_some() {
            if t == Tool::Redact {
                self.show(Some(Sheet::ConfirmRedaction));
                return;
            }
            if matches!(t, Tool::Highlight | Tool::Underline | Tool::Strikeout) {
                if let Err(e) = self.mark(t) {
                    self.report(e);
                }
                self.tool = None;
                return;
            }
            if matches!(t, Tool::EditText | Tool::Note) {
                if let Some((page, r)) = self.selected_rects().first() {
                    self.target = (*page, Point::new(r.x0, r.y0));
                }
                self.begin_input(t);
                return;
            }
        }
        self.tool = (self.tool != Some(t)).then_some(t);
        self.selection = None;
    }
    fn begin_input(&mut self, t: Tool) {
        self.tool = Some(t);
        self.input = rune::TextEdit::new(if t == Tool::EditText { self.selected_text() } else { String::new() });
        self.show(Some(Sheet::Input));
    }
    fn tap(&mut self, at: Point) {
        if self.selection.take().is_some() {
            return;
        }
        let (page, p) = self.anchor(at);
        self.target = (page, p);
        match self.tool {
            Some(t @ (Tool::Note | Tool::AddText | Tool::Stamp)) => self.begin_input(t),
            Some(t) => {
                self.select_word(at);
                if self.selection.is_some() {
                    self.select_tool(t);
                }
            }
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
        } else if self.tool.take().is_some() || self.selection.take().is_some() {
            self.selection = None;
        } else if self.dirty() {
            self.show(Some(Sheet::Close));
        } else {
            self.close();
        }
    }
    pub fn tick(&mut self, now: f64) -> bool {
        let mut changed = self.animate(now);
        changed |= self.prepare_reading();
        changed |= self.thumbnail_tick();
        if let Some(doc) = &self.doc {
            changed |= self.paint.sync(doc, &self.layout, self.scroll, self.viewport, self.scale);
        }
        changed
    }
}
