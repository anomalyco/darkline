//! A touch-first document surface. Hosts own the Rune state and handle file and platform requests.
//! Call `tick` from poll (seconds on Rune's clock) and drain `take_request` after dispatch.
mod editing;
mod export;
mod forms;
mod gesture;
mod markup;
mod navigation;
mod ocr;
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
use reader_core::tabs::{TabGroup, TabLayout};
use reader_core::{
    Document, FormatId, PageAppearance, PagePreset, PageTheme, Point, Rect, ReflowAlign, ReflowFont, ReflowOptions,
    Selection, contrast_ratio, format_contrast_floor, format_hex_rgb, improve_ink_contrast, is_hex_draft_valid,
    parse_hex_rgb, parse_hex_rgb_exact,
};
use reader_ops::edit::{EditDoc, Op};
use reader_view_core::layout::Layout;
pub use recents::{RecentChange, RecentFile};
pub use reader_view_core::ocr::{WebOcrErrorKind, WebOcrPrompt};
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
    TabMenu,
    TabGroups,
    GroupMenu,
    GroupColor,
    GroupName,
    PageAppearance,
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
    /// The recognition pill's Cancel: the models' download (not again by itself this session)
    /// or the batch it shows.
    OcrCancel,
    /// The recognition error pill's Try again.
    OcrRetry,
    /// The recognition error pill's Close.
    OcrDismiss,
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

/// A document whose built-in format is turned off, kept so one press can enable the format and
/// open the same bytes again.
struct PendingEnable {
    format: FormatId,
    name: String,
    bytes: Vec<u8>,
}

/// Whether the book's typography controls are at their defaults.
pub(crate) fn book_options_are_default(opts: &ReflowOptions) -> bool {
    let defaults = ReflowOptions::default();
    opts.font == defaults.font
        && (opts.font_size_pt - defaults.font_size_pt).abs() < 0.001
        && (opts.line_height - defaults.line_height).abs() < 0.001
        && (opts.margin_horizontal_pt - defaults.margin_horizontal_pt).abs() < 0.001
        && (opts.margin_vertical_pt - defaults.margin_vertical_pt).abs() < 0.001
        && opts.align == defaults.align
        && opts.hyphenate == defaults.hyphenate
        && opts.publisher_styles == defaults.publisher_styles
}

/// Copy the person's book typography onto a document's reflow options, keeping its page size and
/// pagination.
fn apply_book_typography(opts: &mut ReflowOptions, prefs: &ReflowOptions) {
    opts.font = prefs.font.clone();
    opts.font_size_pt = prefs.font_size_pt;
    opts.line_height = prefs.line_height;
    opts.margin_horizontal_pt = prefs.margin_horizontal_pt;
    opts.margin_vertical_pt = prefs.margin_vertical_pt;
    opts.align = prefs.align;
    opts.hyphenate = prefs.hyphenate;
    opts.publisher_styles = prefs.publisher_styles;
}

/// One tab's document state while it is not the active tab. The active tab lives in
/// `MobileView`'s own document fields; switching moves the two sets of fields across.
struct Stashed {
    recent: Option<String>,
    doc: Option<Document>,
    base: Option<Document>,
    edit: Option<EditDoc>,
    page_keys: Vec<u64>,
    content_keys: Vec<u64>,
    name: String,
    saved: u64,
    layout: Layout,
    scroll: [f32; 2],
    offset: rune::Live<[f32; 2]>,
    fit: f32,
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
    retry: Option<fn(&mut MobileView)>,
    pending_enable: Option<PendingEnable>,
    page_theme_override: Option<PagePreset>,
    reading: bool,
    search: search::Search,
    gesture: gesture::Gesture,
    grid: usize,
    thumbs: Vec<(usize, rune::Pixels)>,
    read_page: usize,
    flow: Option<ui::ReadingPage>,
    readonly_dismissed: bool,
}
impl Default for Stashed {
    fn default() -> Self {
        Self {
            recent: None,
            doc: None,
            base: None,
            edit: None,
            page_keys: Vec::new(),
            content_keys: Vec::new(),
            name: String::new(),
            saved: 0,
            layout: Layout::default(),
            scroll: [0.; 2],
            offset: rune::Live::new([0.; 2]),
            fit: 1.,
            selection: None,
            tool: None,
            colours: Default::default(),
            sign: Default::default(),
            stroke: Vec::new(),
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
            pending_enable: None,
            page_theme_override: None,
            reading: false,
            search: Default::default(),
            gesture: Default::default(),
            grid: 0,
            thumbs: Vec::new(),
            read_page: 0,
            flow: None,
            readonly_dismissed: false,
        }
    }
}
struct TabSlot {
    id: u64,
    group: Option<u64>,
    state: Option<Stashed>,
}

pub struct MobileView {
    doc: Option<Document>,
    base: Option<Document>,
    /// The person's book typography, kept across documents for the browser's settings file.
    book_opts: ReflowOptions,
    edit: Option<EditDoc>,
    page_keys: Vec<u64>,
    /// `page_keys` without annotations: recognised words stay good while a page's key does.
    content_keys: Vec<u64>,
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
    retry: Option<fn(&mut MobileView)>,
    pending_enable: Option<PendingEnable>,
    pub dark: bool,
    pub appearance: Appearance,
    system_dark: bool,
    page_appearance: PageAppearance,
    custom_paper: [u8; 3],
    custom_ink: [u8; 3],
    keep_images: bool,
    page_theme_override: Option<PagePreset>,
    pub custom_colours_open: bool,
    pub paper_hex: rune::TextEdit,
    pub ink_hex: rune::TextEdit,
    pub paper_error: bool,
    pub ink_error: bool,
    pub reading: bool,
    pub serif: bool,
    pub font_size: f32,
    pub paper: u8,
    search: search::Search,
    gesture: gesture::Gesture,
    paint: render::Paint,
    /// A host rendering between frames can keep Home visible until the first previews land.
    pub hold_home: bool,
    /// While held, the Home recents as they were when the open began. Opening reorders or
    /// adds a row; shown at once, it pushes Home's buttons down for the frames before the reveal.
    opening: Option<Vec<recents::RecentFile>>,
    requests: std::collections::VecDeque<(Request, Option<u64>)>,
    recents: recents::Recents,
    pub insets: [f32; 4],
    pub brand: String,
    pub progress: Option<String>,
    /// A host that recognises text in scans sets this (the browser's worker, `ocr.rs`).
    pub recognizes: bool,
    ocr: ocr::Ocr,
    pub whats_new: reader_view_core::releases::WhatsNew,
    whats_new_timer: Option<ui::ToastTimer>,
    sheet_offset: f32,
    grid: usize,
    thumbs: Vec<(usize, rune::Pixels)>,
    read_page: usize,
    flow: Option<ui::ReadingPage>,
    readonly_dismissed: bool,
    /// Whether the invisible page semantic accessibility overlay is attached. Mobile Web (wasm32)
    /// enables it; native hosts and tests can opt in with [`MobileView::set_a11y_active`].
    a11y_active: bool,
    /// The browser window's outer size; `viewport` is the page area beside a vertical rail.
    window: [f32; 2],
    tablet_hint: bool,
    pages: Vec<TabSlot>,
    active_tab: usize,
    next_tab_id: u64,
    pub tab_groups: Vec<TabGroup>,
    pub tab_layout: TabLayout,
    menu_target: Option<u64>,
    menu_group: Option<u64>,
    group_input: rune::TextEdit,
    closing_group: Option<u64>,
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
            book_opts: ReflowOptions::default(),
            edit: None,
            page_keys: Vec::new(),
            content_keys: Vec::new(),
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
            pending_enable: None,
            dark: false,
            appearance: Appearance::System,
            system_dark: false,
            page_appearance: PageAppearance::default(),
            custom_paper: PageTheme::DEFAULT_CUSTOM_PAPER,
            custom_ink: PageTheme::DEFAULT_CUSTOM_INK,
            keep_images: true,
            page_theme_override: None,
            custom_colours_open: false,
            paper_hex: rune::TextEdit::new(format_hex_rgb(PageTheme::DEFAULT_CUSTOM_PAPER)),
            ink_hex: rune::TextEdit::new(format_hex_rgb(PageTheme::DEFAULT_CUSTOM_INK)),
            paper_error: false,
            ink_error: false,
            reading: false,
            serif: true,
            font_size: 19.,
            paper: 3,
            search: Default::default(),
            gesture: Default::default(),
            paint: Default::default(),
            hold_home: false,
            opening: None,
            requests: Default::default(),
            recents: Default::default(),
            insets: [0.; 4],
            brand: String::new(),
            progress: None,
            recognizes: false,
            ocr: Default::default(),
            whats_new: Default::default(),
            whats_new_timer: None,
            sheet_offset: 0.,
            grid: 0,
            thumbs: vec![],
            read_page: 0,
            flow: None,
            readonly_dismissed: false,
            a11y_active: cfg!(target_arch = "wasm32"),
            window: [390., 844.],
            tablet_hint: false,
            pages: Vec::new(),
            active_tab: 0,
            next_tab_id: 1,
            tab_groups: Vec::new(),
            tab_layout: TabLayout {
                vertical: true,
                ..Default::default()
            },
            menu_target: None,
            menu_group: None,
            group_input: rune::TextEdit::new(""),
            closing_group: None,
        }
    }
    fn take_doc(&mut self) -> Stashed {
        self.paint.clear();
        Stashed {
            recent: self.recents.active.take(),
            doc: self.doc.take(),
            base: self.base.take(),
            edit: self.edit.take(),
            page_keys: std::mem::take(&mut self.page_keys),
            content_keys: std::mem::take(&mut self.content_keys),
            name: std::mem::take(&mut self.name),
            saved: std::mem::take(&mut self.saved),
            layout: std::mem::take(&mut self.layout),
            scroll: std::mem::take(&mut self.scroll),
            offset: std::mem::replace(&mut self.offset, rune::Live::new([0.; 2])),
            fit: {
                let fit = self.fit;
                self.fit = 1.;
                fit
            },
            selection: self.selection.take(),
            tool: self.tool.take(),
            colours: std::mem::take(&mut self.colours),
            sign: std::mem::take(&mut self.sign),
            stroke: std::mem::take(&mut self.stroke),
            feedback: std::mem::take(&mut self.feedback),
            target: std::mem::take(&mut self.target),
            input: std::mem::replace(&mut self.input, rune::TextEdit::new("")),
            field: self.field.take(),
            field_at: self.field_at.take(),
            committed_field: self.committed_field.take(),
            field_options: std::mem::take(&mut self.field_options),
            choice: self.choice.take(),
            error: self.error.take(),
            retry: self.retry.take(),
            pending_enable: self.pending_enable.take(),
            page_theme_override: self.page_theme_override.take(),
            reading: std::mem::take(&mut self.reading),
            search: std::mem::take(&mut self.search),
            gesture: std::mem::take(&mut self.gesture),
            grid: std::mem::take(&mut self.grid),
            thumbs: std::mem::take(&mut self.thumbs),
            read_page: std::mem::take(&mut self.read_page),
            flow: self.flow.take(),
            readonly_dismissed: std::mem::take(&mut self.readonly_dismissed),
        }
    }
    fn put_doc(&mut self, st: Stashed) {
        self.recents.active = st.recent;
        self.doc = st.doc;
        self.base = st.base;
        self.edit = st.edit;
        self.page_keys = st.page_keys;
        self.content_keys = st.content_keys;
        self.name = st.name;
        self.saved = st.saved;
        self.layout = st.layout;
        self.scroll = st.scroll;
        self.offset = st.offset;
        self.fit = st.fit;
        self.selection = st.selection;
        self.tool = st.tool;
        self.colours = st.colours;
        self.sign = st.sign;
        self.stroke = st.stroke;
        self.feedback = st.feedback;
        self.target = st.target;
        self.input = st.input;
        self.field = st.field;
        self.field_at = st.field_at;
        self.committed_field = st.committed_field;
        self.field_options = st.field_options;
        self.choice = st.choice;
        self.error = st.error;
        self.retry = st.retry;
        self.pending_enable = st.pending_enable;
        self.page_theme_override = st.page_theme_override;
        self.reading = st.reading;
        self.search = st.search;
        self.gesture = st.gesture;
        self.grid = st.grid;
        self.thumbs = st.thumbs;
        self.read_page = st.read_page;
        self.flow = st.flow;
        self.readonly_dismissed = st.readonly_dismissed;
        self.drop_read_only_tool();
    }
    fn drop_read_only_tool(&mut self) {
        if !self.is_editable() {
            self.tool = None;
            self.sign.pending = None;
        }
    }
    fn reset_active_doc(&mut self) {
        self.opening = None;
        self.paint.clear();
        self.put_doc(Stashed::default());
        self.chrome = true;
        self.sheet = None;
        self.sheet_offset = 0.;
        self.menu_target = None;
        self.menu_group = None;
    }
    /// Enter the multi-document surface only on a known tablet or in wide landscape.
    /// Keep open documents reachable after rotation or narrowing the browser window.
    /// A phone temporarily enlarged to portrait dimensions stays single-document.
    pub fn tablet_mode(&self) -> bool {
        self.tablet_hint || self.pages.len() > 1 || Self::tablet_landscape(self.window)
    }
    /// A tablet in landscape at least 840 points wide gets the side rail; narrower or taller
    /// windows fall back to the horizontal strip under the top bar.
    pub fn tablet_landscape(viewport: [f32; 2]) -> bool {
        viewport[0] >= 840. && viewport[1] >= 600. && viewport[0] > viewport[1]
    }
    pub fn set_tablet_hint(&mut self, tablet: bool) {
        if self.tablet_hint != tablet {
            self.tablet_hint = tablet;
            self.sync_viewport();
        }
    }
    fn rtl(&self) -> bool {
        reader_i18n::Language::current().rtl()
    }
    pub fn rail_active(&self) -> bool {
        self.tablet_mode() && self.tab_layout.vertical && Self::tablet_landscape(self.window)
    }
    pub fn horizontal_tabs(&self) -> bool {
        self.tablet_mode()
            && !self.rail_active()
            && (Self::tablet_landscape(self.window) || self.pages.len() > 1)
    }
    pub fn rail_width(&self) -> f32 {
        if !self.rail_active() {
            0.
        } else if self.tab_layout.pinned {
            self.tab_layout.width.clamp(180., 420.)
        } else {
            56.
        }
    }
    pub fn rail_total(&self) -> f32 {
        if self.rail_active() {
            self.rail_width()
                + if self.rtl() {
                    self.insets[1]
                } else {
                    self.insets[3]
                }
        } else {
            0.
        }
    }
    pub fn content_x(&self) -> f32 {
        if self.rail_active() && self.rtl() {
            0.
        } else {
            self.rail_total()
        }
    }
    pub fn content_size(&self) -> [f32; 2] {
        [(self.window[0] - self.rail_total()).max(1.), self.window[1]]
    }
    /// The safe insets for the content beside the rail; the rail itself owns the side inset.
    pub fn view_insets(&self) -> [f32; 4] {
        let [top, right, bottom, left] = self.insets;
        if self.rail_active() {
            if self.rtl() {
                [top, 0., bottom, left]
            } else {
                [top, right, bottom, 0.]
            }
        } else {
            [top, right, bottom, left]
        }
    }
    pub fn set_window(&mut self, size: [f32; 2]) {
        if size.iter().all(|v| v.is_finite() && *v > 0.) {
            self.window = size;
        }
    }
    /// Recompute the page area after the rail appears, disappears, folds or resizes.
    pub fn sync_viewport(&mut self) {
        let size = self.content_size();
        let scale = self.scale;
        self.resize(size, scale);
    }
    pub fn active_tab_id(&self) -> Option<u64> {
        self.pages.get(self.active_tab).map(|p| p.id)
    }
    pub fn tab_ids(&self) -> Vec<u64> {
        self.pages.iter().map(|p| p.id).collect()
    }
    pub fn tab_title(&self, index: usize) -> &str {
        if index == self.active_tab {
            &self.name
        } else {
            self.pages
                .get(index)
                .and_then(|p| p.state.as_ref())
                .map_or("", |s| s.name.as_str())
        }
    }
    pub(crate) fn tab_dirty(&self, index: usize) -> bool {
        if index == self.active_tab {
            self.dirty()
        } else {
            self.pages
                .get(index)
                .and_then(|p| p.state.as_ref())
                .is_some_and(|st| st.edit.as_ref().is_some_and(|e| e.state_mark() != st.saved))
        }
    }
    pub(crate) fn group_at(&self, group: u64) -> Option<&TabGroup> {
        self.tab_groups.iter().find(|g| g.id == group)
    }
    pub(crate) fn group_label(group: &TabGroup) -> String {
        if group.name.trim().is_empty() {
            format!("{} {}", reader_i18n::t::new_tab_group(), group.id)
        } else {
            group.name.clone()
        }
    }
    fn stash_active(&mut self) {
        let st = self.take_doc();
        if let Some(slot) = self.pages.get_mut(self.active_tab) {
            slot.state = Some(st);
        }
    }
    fn relayout_active(&mut self) {
        if !self.layout.is_empty() {
            let ratio = self.zoom() / self.fit;
            self.relayout(ratio);
        }
    }
    pub fn select_tab(&mut self, index: usize) {
        if index >= self.pages.len() || index == self.active_tab {
            return;
        }
        self.closing_group = None;
        self.remember_position(true);
        self.stash_active();
        let st = self.pages[index].state.take().unwrap_or_default();
        self.active_tab = index;
        self.put_doc(st);
        self.chrome = true;
        self.sheet = None;
        self.sheet_offset = 0.;
        self.menu_target = None;
        self.menu_group = None;
        self.relayout_active();
    }
    pub fn select_tab_id(&mut self, id: u64) {
        if let Some(i) = self.pages.iter().position(|p| p.id == id) {
            self.select_tab(i);
        }
    }
    pub fn close_tab_id(&mut self, id: u64) {
        if let Some(i) = self.pages.iter().position(|p| p.id == id)
            && i != self.active_tab
        {
            self.select_tab(i);
        }
        if self.active_tab_id() == Some(id) {
            if self.dirty() {
                self.show(Some(Sheet::Close));
            } else {
                self.close();
            }
        }
    }
    fn prune_tab_groups(&mut self) {
        let live: std::collections::HashSet<u64> =
            self.pages.iter().filter_map(|p| p.group).collect();
        self.tab_groups.retain(|g| live.contains(&g.id));
    }
    fn reorder_slot(&mut self, from: usize, to: usize) {
        if from >= self.pages.len() || to >= self.pages.len() || from == to {
            return;
        }
        let active = self.active_tab_id();
        let slot = self.pages.remove(from);
        self.pages.insert(to, slot);
        if let Some(id) = active
            && let Some(i) = self.pages.iter().position(|p| p.id == id)
        {
            self.active_tab = i;
        }
    }
    pub fn toggle_vertical_tabs(&mut self) {
        self.tab_layout.vertical = !self.tab_layout.vertical;
        self.sync_viewport();
    }
    pub fn toggle_tab_rail(&mut self) {
        self.tab_layout.pinned = !self.tab_layout.pinned;
        self.sync_viewport();
    }
    pub fn set_tab_rail_width(&mut self, width: f32) {
        if width.is_finite() {
            self.tab_layout.width = width.clamp(180., 420.);
            self.sync_viewport();
        }
    }
    pub fn new_tab_group(&mut self, id: u64) {
        if !self.pages.iter().any(|p| p.id == id) {
            return;
        }
        let gid = self.tab_groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
        let used = |c: u8| self.tab_groups.iter().any(|g| g.color % 8 == c);
        let color = (0..8u8).find(|&c| !used(c)).unwrap_or((gid % 8) as u8);
        self.tab_groups.push(TabGroup {
            id: gid,
            name: format!("{} {gid}", reader_i18n::t::new_tab_group()),
            color,
            collapsed: false,
        });
        self.set_tab_group(id, Some(gid));
    }
    pub fn set_tab_group(&mut self, id: u64, group: Option<u64>) {
        if let Some(g) = group
            && !self.tab_groups.iter().any(|x| x.id == g)
        {
            return;
        }
        let Some(i) = self.pages.iter().position(|p| p.id == id) else {
            return;
        };
        let old = self.pages[i].group;
        match group {
            Some(g) if old != Some(g) => {
                // Join at the end of the group's contiguous range, as the shared model does.
                let end = self
                    .pages
                    .iter()
                    .position(|p| p.group == Some(g))
                    .map(|start| {
                        let end = start
                            + self.pages[start..]
                                .iter()
                                .take_while(|p| p.group == Some(g))
                                .count();
                        end - usize::from(i < end)
                    })
                    .unwrap_or(self.pages.len().saturating_sub(1));
                if self.pages.len() > 1 {
                    self.reorder_slot(i, end.min(self.pages.len() - 1));
                }
                if let Some(pos) = self.pages.iter().position(|p| p.id == id) {
                    self.pages[pos].group = Some(g);
                }
            }
            None if old.is_some() => {
                let last = self.pages.iter().rposition(|p| p.group == old).unwrap_or(i);
                self.pages[i].group = None;
                self.reorder_slot(i, last);
            }
            _ => return,
        }
        self.prune_tab_groups();
    }
    pub fn toggle_tab_group(&mut self, group: u64) {
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == group) {
            g.collapsed = !g.collapsed;
        }
    }
    pub fn rename_tab_group(&mut self, group: u64, name: impl Into<String>) {
        let name = name.into();
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == group) {
            g.name = name.to_owned();
        }
    }
    pub fn set_tab_group_color(&mut self, group: u64, color: u8) {
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == group) {
            g.color = color % 8;
        }
    }
    pub fn ungroup_tabs(&mut self, group: u64) {
        for tab in &mut self.pages {
            if tab.group == Some(group) {
                tab.group = None;
            }
        }
        self.tab_groups.retain(|g| g.id != group);
        self.prune_tab_groups();
    }
    pub fn move_tab_group(&mut self, group: u64, to: usize) {
        let members: Vec<u64> = self
            .pages
            .iter()
            .filter(|p| p.group == Some(group))
            .map(|p| p.id)
            .collect();
        if members.is_empty() {
            return;
        }
        let is_member = |id: u64| members.contains(&id);
        let mut desired: Vec<u64> = self
            .pages
            .iter()
            .map(|p| p.id)
            .filter(|id| !is_member(*id))
            .collect();
        let at = to.min(desired.len());
        for (i, id) in members.iter().enumerate() {
            desired.insert(at + i, *id);
        }
        for (want, id) in desired.iter().enumerate() {
            let Some(now) = self.pages.iter().position(|p| p.id == *id) else {
                break;
            };
            if now != want {
                self.reorder_slot(now, want);
            }
        }
    }
    fn remove_slots(&mut self, ids: &[u64]) {
        self.remember_position(true);
        let active = self.active_tab_id();
        let active_removed = active.is_some_and(|id| ids.contains(&id));
        let first = self
            .pages
            .iter()
            .position(|p| ids.contains(&p.id))
            .unwrap_or(0);
        let was_home = self.doc.is_none();
        self.pages.retain(|p| !ids.contains(&p.id));
        if active_removed {
            self.paint.clear();
            if self.pages.is_empty() {
                self.active_tab = 0;
                self.put_doc(Stashed::default());
                self.chrome = true;
                self.sheet = None;
                self.sheet_offset = 0.;
                self.menu_target = None;
                self.menu_group = None;
            } else {
                let index = first.min(self.pages.len() - 1);
                self.active_tab = index;
                let st = self.pages[index].state.take().unwrap_or_default();
                self.put_doc(st);
                self.chrome = true;
                self.sheet = None;
                self.sheet_offset = 0.;
                self.menu_target = None;
                self.menu_group = None;
                self.relayout_active();
            }
        } else if let Some(id) = active
            && let Some(i) = self.pages.iter().position(|p| p.id == id)
        {
            self.active_tab = i;
        }
        if was_home {
            self.active_tab = 0;
        }
        self.prune_tab_groups();
    }
    pub fn close_tab_group(&mut self, group: u64) {
        let ids: Vec<u64> = self
            .pages
            .iter()
            .filter(|p| p.group == Some(group))
            .map(|p| p.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        let dirty = (0..self.pages.len())
            .find(|&i| self.pages[i].group == Some(group) && self.tab_dirty(i));
        if let Some(i) = dirty {
            self.select_tab(i);
            self.show(Some(Sheet::Close));
            self.closing_group = Some(group);
            return;
        }
        self.remove_slots(&ids);
    }

    fn discard_and_close(&mut self) {
        let group = self.closing_group.take();
        self.close();
        if let Some(group) = group {
            self.close_tab_group(group);
        }
    }
    pub fn open_tab_menu(&mut self, id: u64) {
        if self.pages.iter().any(|p| p.id == id) {
            self.menu_target = Some(id);
            self.show(Some(Sheet::TabMenu));
        }
    }
    pub fn open_group_menu(&mut self, group: u64) {
        if self.tab_groups.iter().any(|g| g.id == group) {
            self.menu_group = Some(group);
            self.show(Some(Sheet::GroupMenu));
        }
    }
    pub fn start_group_rename(&mut self, group: u64) {
        let Some(g) = self.tab_groups.iter().find(|g| g.id == group) else {
            return;
        };
        let mut input = rune::TextEdit::new(g.name.clone());
        input.set_selection(0, g.name.len());
        self.group_input = input;
        self.menu_group = Some(group);
        self.show(Some(Sheet::GroupName));
    }
    pub fn commit_group_rename(&mut self) {
        let Some(group) = self.menu_group else { return };
        let name = self.group_input.text.trim().to_owned();
        if name.is_empty() {
            return;
        }
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == group) {
            g.name = name;
        }
        self.show(None);
    }
    pub fn request_open_in_group(&mut self, group: u64) {
        if self.tab_groups.iter().any(|g| g.id == group) {
            // The picker owns this destination. Cancelling or failing the request drops it.
            self.requests.push_back((Request::Open, Some(group)));
            self.show(None);
        }
    }
    pub fn request_open_tab(&mut self) {
        self.request(Request::Open);
    }

    /// The system's light/dark preference; System follows it live while Light and Dark keep their choice.
    pub fn set_system_dark(&mut self, dark: bool) -> bool {
        self.system_dark = dark;
        let effective = self.appearance.dark(dark);
        let ui_changed = self.dark != effective;
        if !ui_changed {
            return false;
        }
        let before_default = self.default_page_theme();
        let before_active = self.page_theme();
        let (before_paper, before_ink, before_keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        self.dark = effective;
        let page_changed = self.refresh_page_themes(
            before_default,
            before_active,
            before_paper,
            before_ink,
            before_keep,
        );
        ui_changed || page_changed
    }
    /// Settings' Appearance choice, applied at once.
    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
        let effective = appearance.dark(self.system_dark);
        if self.dark == effective {
            return;
        }
        let before_default = self.default_page_theme();
        let before_active = self.page_theme();
        let (before_paper, before_ink, before_keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        self.dark = effective;
        let _ = self.refresh_page_themes(
            before_default,
            before_active,
            before_paper,
            before_ink,
            before_keep,
        );
    }
    /// The default page theme from the global choice and the effective app appearance.
    pub fn default_page_theme(&self) -> PageTheme {
        self.page_appearance.resolve(self.dark, self.custom_paper, self.custom_ink, self.keep_images)
    }
    /// This tab's effective page theme: its pinned preset, else the global default.
    /// Whether the invisible page semantic accessibility overlay is attached.
    pub fn a11y_active(&self) -> bool {
        self.a11y_active
    }

    /// Turn the page semantic accessibility overlay on or off (Mobile Web enables it by default).
    pub fn set_a11y_active(&mut self, on: bool) {
        self.a11y_active = on;
    }

    pub fn page_theme(&self) -> PageTheme {
        match self.page_theme_override {
            Some(preset) => preset.resolve(self.custom_paper, self.custom_ink, self.keep_images),
            None => self.default_page_theme(),
        }
    }
    pub fn dark_pages(&self) -> bool {
        self.page_theme().is_dark()
    }
    pub fn page_appearance(&self) -> PageAppearance {
        self.page_appearance
    }
    pub fn custom_paper(&self) -> [u8; 3] {
        self.custom_paper
    }
    pub fn custom_ink(&self) -> [u8; 3] {
        self.custom_ink
    }
    pub fn keep_images(&self) -> bool {
        self.keep_images
    }
    pub fn page_theme_override(&self) -> Option<PagePreset> {
        self.page_theme_override
    }
    pub fn any_tab_uses_custom(&self) -> bool {
        self.page_theme_override == Some(PagePreset::Custom)
            || self.pages.iter().any(|slot| {
                slot.state
                    .as_ref()
                    .is_some_and(|st| st.page_theme_override == Some(PagePreset::Custom))
            })
    }
    /// Clear thumbnails on the active and stashed tabs whose effective theme changed.
    fn refresh_page_themes(
        &mut self,
        before_default: PageTheme,
        before_active: PageTheme,
        before_paper: [u8; 3],
        before_ink: [u8; 3],
        before_keep: bool,
    ) -> bool {
        let after_default = self.default_page_theme();
        let (paper, ink, keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        let active_changed = self.page_theme() != before_active;
        if active_changed {
            self.thumbs.clear();
        }
        let mut changed = active_changed;
        for slot in &mut self.pages {
            if let Some(st) = &mut slot.state {
                let before = st
                    .page_theme_override
                    .map_or(before_default, |preset| preset.resolve(before_paper, before_ink, before_keep));
                let after = st
                    .page_theme_override
                    .map_or(after_default, |preset| preset.resolve(paper, ink, keep));
                if before != after {
                    st.thumbs.clear();
                    changed = true;
                }
            }
        }
        changed
    }
    /// Pin a preset for this document only, or clear the pin with `None`.
    pub fn set_page_preset(&mut self, preset: Option<PagePreset>) {
        let before = self.page_theme();
        self.page_theme_override = preset;
        if self.page_theme() != before {
            self.thumbs.clear();
        }
    }
    /// Override dark pages for this document only, including previews of edits.
    pub fn set_dark_pages(&mut self, dark: bool) {
        if self.dark_pages() == dark {
            return;
        }
        let default = self.default_page_theme();
        let preset = if dark {
            if default.is_dark() { None } else { Some(PagePreset::Dark) }
        } else if !default.is_dark() {
            None
        } else {
            Some(PagePreset::Original)
        };
        let before = self.page_theme();
        self.page_theme_override = preset;
        if self.page_theme() != before {
            self.thumbs.clear();
        }
    }
    /// Choose the global default page appearance; explicit per-tab overrides stay pinned.
    pub fn set_page_appearance(&mut self, choice: PageAppearance) {
        if self.page_appearance == choice {
            return;
        }
        let before_default = self.default_page_theme();
        let before_active = self.page_theme();
        let (before_paper, before_ink, before_keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        self.page_appearance = choice;
        let _ = self.refresh_page_themes(
            before_default,
            before_active,
            before_paper,
            before_ink,
            before_keep,
        );
    }
    /// Set the global custom colours; `sync_drafts` also rewrites the hex fields.
    pub fn set_custom_page_colours(&mut self, paper: [u8; 3], ink: [u8; 3], sync_drafts: bool) {
        let before_default = self.default_page_theme();
        let before_active = self.page_theme();
        let (before_paper, before_ink, before_keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        self.custom_paper = paper;
        self.custom_ink = ink;
        if sync_drafts {
            self.sync_page_colour_drafts();
        }
        let _ = self.refresh_page_themes(
            before_default,
            before_active,
            before_paper,
            before_ink,
            before_keep,
        );
    }
    /// Keep raster image colours on dark pages, or invert them too.
    pub fn set_keep_images(&mut self, keep: bool) {
        if self.keep_images == keep {
            return;
        }
        let before_default = self.default_page_theme();
        let before_active = self.page_theme();
        let (before_paper, before_ink, before_keep) = (self.custom_paper, self.custom_ink, self.keep_images);
        self.keep_images = keep;
        let _ = self.refresh_page_themes(
            before_default,
            before_active,
            before_paper,
            before_ink,
            before_keep,
        );
    }
    fn sync_page_colour_drafts(&mut self) {
        self.paper_hex.replace_text(format_hex_rgb(self.custom_paper));
        self.ink_hex.replace_text(format_hex_rgb(self.custom_ink));
        self.paper_error = false;
        self.ink_error = false;
    }
    /// Open Settings on the custom colours editor without changing the global page appearance.
    pub fn open_page_colours_settings(&mut self) {
        self.custom_colours_open = true;
        self.sync_page_colour_drafts();
        self.show(Some(Sheet::Settings));
    }
    pub fn open(&mut self, name: impl Into<String>, bytes: Arc<[u8]>) -> Result<(), String> {
        self.open_bytes(name, bytes.to_vec())
    }
    fn disabled_format(name: &str, bytes: &[u8]) -> Option<&'static reader_core::FormatMeta> {
        if reader_core::format::has_pdf_header(bytes) {
            return None;
        }
        let registry = reader_core::FormatRegistry::global();
        if registry.is_empty() {
            return None;
        }
        if let Some((meta, on)) = registry.probe_bytes(bytes, Some(name)) {
            return (!on && !meta.id.is_pdf()).then_some(meta);
        }
        let ext = std::path::Path::new(name).extension().and_then(|e| e.to_str())?;
        registry
            .all_meta()
            .into_iter()
            .find(|meta| meta.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)))
            .filter(|meta| !registry.is_enabled(meta.id) && !meta.id.is_pdf())
    }
    pub fn open_bytes(&mut self, name: impl Into<String>, bytes: Vec<u8>) -> Result<(), String> {
        let name = name.into();
        self.pending_enable = None;
        if let Some(meta) = Self::disabled_format(&name, &bytes) {
            let message = reader_i18n::t::open_format_disabled(meta.display_name);
            self.retry = None;
            self.pending_enable = Some(PendingEnable {
                format: meta.id,
                name,
                bytes,
            });
            self.error = Some(message.clone());
            return Err(message);
        }
        let doc = Document::from_bytes_named(bytes, Some(&name), None).map_err(|e| Self::open_error(&e))?;
        self.open_document(name, doc)
    }
    fn enable_pending_format(&mut self) {
        let Some(pending) = self.pending_enable.take() else {
            return;
        };
        reader_core::FormatRegistry::global().set_enabled(pending.format, true);
        self.error = None;
        self.retry = None;
        if let Err(e) = self.open_bytes(pending.name, pending.bytes) {
            self.report(e);
        }
    }
    fn open_error(e: &reader_core::Error) -> String {
        use reader_core::{ErrorKind, FormatId, FormatRegistry, parse_format_error_code};
        use reader_i18n::t;
        let format_name = || parse_format_error_code(&e.message).and_then(FormatId::from_code).map(|id| FormatRegistry::global().display_name(id));
        match e.kind {
            ErrorKind::DrmProtected => t::open_drm_body().to_string(),
            ErrorKind::FormatDisabled => match format_name() {
                Some(name) => t::open_format_disabled(name),
                None => t::open_format_disabled_generic().to_string(),
            },
            ErrorKind::InvalidDocument => match format_name() {
                Some(name) => t::open_damaged_format(name),
                None => t::open_damaged_document().to_string(),
            },
            _ => e.to_string(),
        }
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
        let tablet = self.tablet_mode();
        if tablet
            && let Some(index) = self.pages.iter().position(|p| {
                if self.pages.get(self.active_tab).is_some_and(|a| a.id == p.id) {
                    self.doc.as_ref().is_some_and(|d| d.id() == doc.id())
                } else {
                    p.state
                        .as_ref()
                        .and_then(|st| st.doc.as_ref())
                        .is_some_and(|d| d.id() == doc.id())
                }
            })
        {
            self.select_tab(index);
            return Ok(());
        }
        let doc = if doc.capabilities().is_reflowable() && !book_options_are_default(&self.book_opts) {
            match doc.reflow_options().cloned() {
                Some(mut opts) => {
                    apply_book_typography(&mut opts, &self.book_opts);
                    if doc.reflow_options() == Some(&opts) {
                        doc
                    } else {
                        match doc.reflow(&opts, &reader_core::CancelToken::new()) {
                            Ok(next) => next,
                            Err(_) => doc,
                        }
                    }
                }
                None => doc,
            }
        } else {
            doc
        };
        if !tablet && self.dirty() {
            return Err("Save your changes before opening another document".into());
        }
        let from_home = self.doc.is_none();
        self.remember_position(true);
        if !tablet {
            self.pages.clear();
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            self.pages.push(TabSlot {
                id,
                group: None,
                state: None,
            });
            self.active_tab = 0;
            self.reset_active_doc();
        } else if self.doc.is_some() {
            self.stash_active();
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            let mut at = self.active_tab + 1;
            if let Some(g) = self.pages[self.active_tab].group
                && let Some(start) = self.pages.iter().position(|p| p.group == Some(g))
            {
                at = start
                    + self.pages[start..]
                        .iter()
                        .take_while(|p| p.group == Some(g))
                        .count();
            }
            let at = at.min(self.pages.len());
            self.pages.insert(
                at,
                TabSlot {
                    id,
                    group: None,
                    state: None,
                },
            );
            self.active_tab = at;
            self.reset_active_doc();
        } else {
            self.pages.clear();
            let id = self.next_tab_id;
            self.next_tab_id += 1;
            self.pages.push(TabSlot {
                id,
                group: None,
                state: None,
            });
            self.active_tab = 0;
            self.reset_active_doc();
        }
        self.name = name;
        self.readonly_dismissed = false;
        self.base = Some(doc.clone());
        self.refresh(doc);
        self.relayout(1.);
        self.opening = (self.hold_home && from_home).then(|| self.recent_files().to_vec());
        Ok(())
    }
    fn close(&mut self) {
        self.finish_recent();
        self.paint.clear();
        if !self.tablet_mode() {
            self.pages.clear();
            self.active_tab = 0;
            self.reset_active_doc();
            self.prune_tab_groups();
            return;
        }
        if !self.pages.is_empty() {
            self.pages.remove(self.active_tab);
        }
        if self.pages.is_empty() {
            self.active_tab = 0;
            self.reset_active_doc();
        } else {
            let index = self.active_tab.min(self.pages.len() - 1);
            self.active_tab = index;
            let st = self.pages[index].state.take().unwrap_or_default();
            self.put_doc(st);
            self.chrome = true;
            self.sheet = None;
            self.sheet_offset = 0.;
            self.menu_target = None;
            self.menu_group = None;
            self.relayout_active();
        }
        self.prune_tab_groups();
    }
    pub fn document(&self) -> Option<&Document> {
        self.doc.as_ref()
    }
    pub fn is_pdf(&self) -> bool {
        self.doc.as_ref().is_none_or(Document::is_pdf)
    }
    pub fn is_editable(&self) -> bool {
        self.doc.as_ref().is_some_and(Document::is_editable)
    }
    pub fn is_reflowable(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.capabilities().is_reflowable())
    }
    pub fn book_options(&self) -> Option<ReflowOptions> {
        self.doc.as_ref().and_then(Document::reflow_options).cloned()
    }
    /// The book typography the person chose, kept across documents.
    pub fn book_prefs(&self) -> &ReflowOptions {
        &self.book_opts
    }
    /// Load stored book preferences, applying them to the open reflowable document.
    pub fn set_book_prefs(&mut self, prefs: ReflowOptions) {
        if self.book_opts == prefs {
            return;
        }
        self.book_opts = prefs;
        self.apply_book_prefs();
    }
    /// Re-lay out the reflowable document, keeping the reading position across the new layout.
    pub fn reflow(&mut self, opts: &ReflowOptions) -> Result<(), String> {
        let Some(doc) = self.doc.clone() else {
            return Ok(());
        };
        if !doc.capabilities().is_reflowable() {
            return Ok(());
        }
        let page = self.page();
        let anchor = doc.anchor_at(page, None);
        let new_doc = doc.reflow(opts, &reader_core::CancelToken::new()).map_err(|e| e.to_string())?;
        let located = new_doc.locate(&anchor);
        self.refresh(new_doc);
        if let Some((target, top)) = located.filter(|(target, _)| *target < self.layout.len()) {
            self.goto(target);
            if let Some(top) = top
                && top.is_finite()
                && top > 0.0
                && let Some(&page_top) = self.layout.tops.get(target)
            {
                let header = if self.horizontal_tabs() { 112. } else { 64. };
                let top_scroll = page_top - header - self.insets[0] + top * self.zoom();
                self.scroll[1] = top_scroll;
                self.pan(0., 0.);
            }
        } else if page < self.layout.len() {
            self.goto(page);
        }
        Ok(())
    }
    fn apply_book_prefs(&mut self) {
        let Some(mut opts) = self.book_options() else {
            return;
        };
        apply_book_typography(&mut opts, &self.book_opts);
        if self.doc.as_ref().and_then(Document::reflow_options) == Some(&opts) {
            return;
        }
        if let Err(e) = self.reflow(&opts) {
            self.report(e);
        }
    }
    fn update_book_options(&mut self, change: impl FnOnce(&mut ReflowOptions)) {
        change(&mut self.book_opts);
        self.apply_book_prefs();
    }
    pub fn set_book_font(&mut self, font: ReflowFont) {
        self.update_book_options(|opts| opts.font = font);
    }
    pub fn set_book_font_size(&mut self, size: f32) {
        if !size.is_finite() {
            return;
        }
        let size = size.clamp(9.0, 24.0);
        self.update_book_options(|opts| opts.font_size_pt = size);
    }
    pub fn set_book_line_height(&mut self, line_height: f32) {
        if !line_height.is_finite() || line_height <= 0.0 {
            return;
        }
        self.update_book_options(|opts| opts.line_height = line_height);
    }
    pub fn set_book_margins(&mut self, horizontal: f32, vertical: f32) {
        if !horizontal.is_finite() || !vertical.is_finite() || horizontal < 0.0 || vertical < 0.0 {
            return;
        }
        self.update_book_options(|opts| {
            opts.margin_horizontal_pt = horizontal;
            opts.margin_vertical_pt = vertical;
        });
    }
    pub fn set_book_align(&mut self, align: ReflowAlign) {
        self.update_book_options(|opts| opts.align = align);
    }
    pub fn set_book_hyphenate(&mut self, on: bool) {
        self.update_book_options(|opts| opts.hyphenate = on);
    }
    pub fn set_book_publisher_styles(&mut self, on: bool) {
        self.update_book_options(|opts| opts.publisher_styles = on);
    }
    pub fn reset_book_options(&mut self) {
        self.book_opts = ReflowOptions::default();
        self.apply_book_prefs();
    }
    pub fn can_convert_to_pdf(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.capabilities().can_convert_to_pdf())
    }
    pub fn dismiss_readonly_notice(&mut self) {
        self.readonly_dismissed = true;
    }
    pub fn shows_readonly_notice(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| !d.is_pdf() && !d.is_editable()) && !self.readonly_dismissed
    }
    pub fn format_name(&self) -> &'static str {
        self.doc.as_ref().map_or(reader_core::FormatId::Pdf.display_name(), |d| {
            reader_core::FormatRegistry::global().display_name(d.format())
        })
    }
    pub fn convert_to_pdf(&mut self) -> Result<(), String> {
        self.export(export::Format::Pdf)
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn request(&mut self, r: Request) {
        let group = if self.saving_request(&r) { self.closing_group.take() } else { None };
        self.requests.push_back((r, group));
    }
    pub fn take_request(&mut self) -> Option<Request> {
        self.take_group_request().map(|(request, _)| request)
    }
    /// Carry the destination or close continuation with its own asynchronous request.
    pub fn take_group_request(&mut self) -> Option<(Request, Option<u64>)> {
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
    pub fn show(&mut self, mut sheet: Option<Sheet>) {
        if !self.is_editable()
            && matches!(
                sheet,
                Some(Sheet::Tools | Sheet::Arrange | Sheet::Save | Sheet::Sign | Sheet::ConfirmRedaction | Sheet::Input | Sheet::Colour)
            )
        {
            sheet = None;
        }
        if !matches!(sheet, Some(Sheet::Save)) {
            self.closing_group = None;
        }
        let leaving_settings = self.sheet == Some(Sheet::Settings) && sheet != Some(Sheet::Settings);
        let find_changed = (self.sheet == Some(Sheet::Find)) != (sheet == Some(Sheet::Find));
        self.sheet = sheet;
        self.sheet_offset = 0.;
        if leaving_settings {
            self.custom_colours_open = false;
            self.sync_page_colour_drafts();
        }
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
            self.reading = !self.is_reflowable();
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
        let header = if self.horizontal_tabs() { 112. } else { 64. };
        self.scroll = [(self.layout.lefts[page] - 12.).max(0.), self.layout.tops[page] - header - self.insets[0]];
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
        let [top, right, bottom, left] = self.view_insets();
        self.fit = ((self.viewport[0] - 16. - right - left).max(1.) / widest).clamp(0.01, 8.);
        let z = (self.fit * ratio).clamp(self.fit, 16.);
        self.layout = Layout::new(self.layout.sizes.clone(), z, self.viewport, self.scale);
        // Reserve just the leading and trailing gutters. Pages scroll under the bars;
        // hiding the chrome never shifts text out from under a finger.
        if let Some(&first) = self.layout.tops.first() {
            let strip = if self.horizontal_tabs() { 48. } else { 0. };
            let header = if self.sheet == Some(Sheet::Find) {
                128.
            } else {
                64.
            } + strip;
            let lead = ((header + top - first).max(0.) * self.scale).round() / self.scale;
            for y in self
                .layout
                .tops
                .iter_mut()
                .chain(&mut self.layout.row_tops)
                .chain(&mut self.layout.row_bottoms)
            {
                *y += lead;
            }
            let dock = if self.viewport[0] - right - left >= 680. {
                68.
            } else {
                124.
            };
            self.layout.height += lead + (dock + bottom - first).max(0.);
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
        self.carry_ocr(&doc);
        let editable = doc.is_editable();
        self.doc = Some(doc);
        if !editable {
            self.tool = None;
            self.sign.pending = None;
        }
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
        if !self.is_editable() {
            return;
        }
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
                if let Some((page, r)) = self.first_rect() {
                    self.target = (page, Point::new(r.x0, r.y0));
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
            if self.is_editable() && self.field.is_none() {
                self.activate_field(page, p);
            }
            return;
        }
        self.target = (page, p);
        if self.is_editable() && self.place_pending_signature(page, p) {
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
                if !(self.is_editable() && self.activate_field(page, p)) && !self.activate_link(page, p) {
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
        changed || moving || self.search.is_pending()
    }

    /// A live translation needs another animation tick, but not a rebuild of
    /// the document, toolbar and every page overlay.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let (mut changed, moving) = self.update(now);
        let (wn_changed, wn_wake) = self.tick_whats_new_at(rune::time::Instant::now());
        changed |= wn_changed;
        if changed || moving || self.search.is_pending() {
            tx.wake_after(std::time::Duration::ZERO);
        } else {
            let ocr_wake = self.ocr.again.then_some(std::time::Duration::from_millis(16));
            if let Some(delay) = [ocr_wake, wn_wake].into_iter().flatten().min() {
                tx.wake_after(delay);
            }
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
        self.ocr_probe();
        if let Some(doc) = &self.doc {
            changed |= self.paint.sync(doc, &self.layout, self.scroll, self.viewport, self.page_theme(), self.gesture.active());
            if self.opening.is_some() && self.visible().all(|page| self.paint.preview_ready(doc, &self.layout, page, self.page_theme())) {
                self.opening = None;
                changed = true;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn seed_thumbs(s: &mut MobileView) {
        s.thumbs.push((0, rune::Pixels::new()));
        if let Some(st) = s.pages.first_mut().and_then(|slot| slot.state.as_mut()) {
            st.thumbs.push((0, rune::Pixels::new()));
        }
    }

    fn two_tabs() -> MobileView {
        let pdf = reader_ops::edit::blank_pdf(200., 200.);
        let mut s = MobileView::new();
        s.set_tablet_hint(true);
        s.open_bytes("a.pdf", pdf.clone()).expect("open a");
        s.open_bytes("b.pdf", pdf).expect("open b");
        s
    }

    #[test]
    fn follow_app_tracks_effective_app_darkness() {
        let mut s = MobileView::new();
        s.set_system_dark(true);
        s.set_page_appearance(PageAppearance::FollowApp);
        assert_eq!(s.page_theme(), PageTheme::Night);
        assert!(s.dark_pages());

        // Forced light app appearance overrides a dark OS for Follow app.
        s.set_appearance(Appearance::Light);
        assert_eq!(s.page_theme(), PageTheme::Original);
        assert!(!s.dark_pages());

        s.set_appearance(Appearance::Dark);
        assert_eq!(s.page_theme(), PageTheme::Night);
        assert!(s.dark_pages());
    }

    #[test]
    fn stashed_thumbs_clear_and_overrides_stay_pinned() {
        let mut s = two_tabs();
        s.set_system_dark(true);
        s.set_page_appearance(PageAppearance::FollowApp);
        assert_eq!(s.default_page_theme(), PageTheme::Night);
        seed_thumbs(&mut s);

        // Pinning the preset that matches Follow app still stores an explicit override.
        s.set_page_preset(Some(PagePreset::Dark));
        assert_eq!(s.page_theme_override(), Some(PagePreset::Dark));
        assert_eq!(s.page_theme(), PageTheme::Night);
        assert!(!s.thumbs.is_empty());

        // App turns light: the pinned tab stays dark, the stashed Follow app tab turns light
        // and its thumbnails are cleared.
        s.set_system_dark(false);
        assert_eq!(s.page_theme_override(), Some(PagePreset::Dark));
        assert_eq!(s.page_theme(), PageTheme::Night);
        assert!(s.dark_pages());
        assert!(!s.thumbs.is_empty());
        assert!(s.pages[0].state.as_ref().expect("tab a stashed").thumbs.is_empty());

        // Changing the global default keeps the explicit override and clears stashed thumbs.
        s.pages[0].state.as_mut().expect("tab a stashed").thumbs.push((0, rune::Pixels::new()));
        s.set_page_appearance(PageAppearance::Sepia);
        assert_eq!(s.page_theme_override(), Some(PagePreset::Dark));
        assert_eq!(s.page_theme(), PageTheme::Night);
        assert!(s.pages[0].state.as_ref().expect("tab a stashed").thumbs.is_empty());

        // Use default unpins to the global default.
        s.set_page_preset(None);
        assert!(s.page_theme_override().is_none());
        assert_eq!(s.page_theme(), PageTheme::Sepia);

        // The colour editor shortcut opens Settings without changing the global default.
        s.open_page_colours_settings();
        assert_eq!(s.page_appearance(), PageAppearance::Sepia);
        assert_eq!(s.sheet(), Some(Sheet::Settings));
        assert!(s.custom_colours_open);

        // Closing Settings clears the forced editor and refreshes the draft fields.
        s.show(None);
        assert!(!s.custom_colours_open);
    }

    #[test]
    fn custom_colours_and_keep_images_update_active_and_stashed_tabs() {
        let mut s = two_tabs();
        s.set_page_appearance(PageAppearance::Custom);
        assert!(!s.page_theme().is_dark());
        assert!(s.page_theme().keep_images());
        seed_thumbs(&mut s);

        // Light Custom ignores the keep-images switch: no tab's effective theme changes.
        s.set_keep_images(false);
        assert!(!s.keep_images());
        assert_eq!(s.page_theme(), PageTheme::custom(
            PageTheme::DEFAULT_CUSTOM_PAPER,
            PageTheme::DEFAULT_CUSTOM_INK,
            false,
        ));
        assert!(!s.page_theme().is_dark());
        assert!(s.page_theme().keep_images());
        assert!(!s.thumbs.is_empty());
        assert!(!s.pages[0].state.as_ref().expect("tab a stashed").thumbs.is_empty());

        // A dark custom pair changes both tabs' themes and clears their thumbnails.
        let paper = [0x1F, 0x1C, 0x18];
        let ink = [0xE6, 0xDF, 0xD3];
        s.set_custom_page_colours(paper, ink, true);
        assert_eq!(s.custom_paper(), paper);
        assert_eq!(s.custom_ink(), ink);
        assert_eq!(s.paper_hex.text, format_hex_rgb(paper));
        assert_eq!(s.ink_hex.text, format_hex_rgb(ink));
        assert!(s.page_theme().is_dark());
        assert!(s.thumbs.is_empty());
        assert!(s.pages[0].state.as_ref().expect("tab a stashed").thumbs.is_empty());

        // Keep image colours changes dark Custom on both tabs and clears thumbnails again.
        seed_thumbs(&mut s);
        s.set_keep_images(true);
        assert_eq!(s.page_theme(), PageTheme::custom(paper, ink, true));
        assert!(s.page_theme().keep_images());
        assert!(s.thumbs.is_empty());
        assert!(s.pages[0].state.as_ref().expect("tab a stashed").thumbs.is_empty());
    }
}
