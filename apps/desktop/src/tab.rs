//! One open document (its search, outline and edits) and its views: a camera each (zoom,
//! scroll, pinch, selection), dogfooded directly from `reader-rune-view`.

use crate::layout::Arrange;
use reader_core::{Document, LinkTarget, PageAppearance, PagePreset, PageTheme, format_hex_rgb, parse_hex_rgb};
pub use reader_rune_view::view::{
    BAR_REVEAL, BAR_STRIP, BAR_W, BAR_W_HOT, BarTrack, EXIT, Fit, Flip, Gesture, MOVE, Place, RETURN, Restore, Search, SearchMsg, View, VisKey, fit_zoom_of, fit_zoom_of_scaled, initial_view, initial_view_scaled, sanitize_ui_scale,
};
use rune::time::Instant;
use std::collections::HashSet;
use std::path::PathBuf;

pub struct OutlineRow {
    pub depth: usize,
    pub title: String,
    pub page: Option<usize>,
    pub top: Option<f32>,
    /// Open in the file (`/Count` positive).
    pub open: bool,
    /// The entry's own action (a `SetOCGState`), run as well as its destination.
    pub action: Option<LinkTarget>,
}

/// The page appearance preferences from settings.toml.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageThemePrefs {
    pub appearance: PageAppearance,
    pub custom_paper: [u8; 3],
    pub custom_ink: [u8; 3],
    pub keep_images: bool,
}

impl PageThemePrefs {
    /// Read the preference, falling back to the legacy `dark-pages` switch when `page-theme` is
    /// absent or unrecognized.
    pub fn configured() -> Self {
        let appearance = crate::config::string("page-theme")
            .as_deref()
            .and_then(PageAppearance::parse)
            .unwrap_or_else(|| {
                if crate::config::switch("dark-pages").unwrap_or(false) { PageAppearance::Dark } else { PageAppearance::Original }
            });
        let custom_paper = crate::config::string("page-paper").as_deref().and_then(parse_hex_rgb).unwrap_or(PageTheme::DEFAULT_CUSTOM_PAPER);
        let custom_ink = crate::config::string("page-ink").as_deref().and_then(parse_hex_rgb).unwrap_or(PageTheme::DEFAULT_CUSTOM_INK);
        let keep_images = crate::config::switch("preserve-images").unwrap_or(true);
        Self { appearance, custom_paper, custom_ink, keep_images }
    }

    /// Persist `page-theme`, clearing the legacy `dark-pages` switch in the same save.
    pub fn save_appearance(choice: PageAppearance) {
        let page_theme: Option<toml_edit::Value> = (choice != PageAppearance::default()).then(|| toml_edit::Value::from(choice.id()));
        crate::config::set_many(&[("page-theme", page_theme), ("dark-pages", None::<toml_edit::Value>)]);
    }

    /// Persist custom colours, omitting either that equals its default.
    pub fn save_custom(paper: [u8; 3], ink: [u8; 3]) {
        let paper_value: Option<toml_edit::Value> =
            (paper != PageTheme::DEFAULT_CUSTOM_PAPER).then(|| toml_edit::Value::from(format_hex_rgb(paper)));
        let ink_value: Option<toml_edit::Value> =
            (ink != PageTheme::DEFAULT_CUSTOM_INK).then(|| toml_edit::Value::from(format_hex_rgb(ink)));
        crate::config::set_many(&[("page-paper", paper_value), ("page-ink", ink_value)]);
    }

    /// Persist whether raster images keep their colours on dark pages.
    pub fn save_keep_images(keep: bool) {
        crate::config::set("preserve-images", (!keep).then_some(false));
    }

    pub fn default_theme(self, app_dark: bool) -> PageTheme {
        self.appearance.resolve(app_dark, self.custom_paper, self.custom_ink, self.keep_images)
    }

    pub fn resolve(self, override_preset: Option<PagePreset>, app_dark: bool) -> PageTheme {
        match override_preset {
            Some(preset) => preset.resolve(self.custom_paper, self.custom_ink, self.keep_images),
            None => self.default_theme(app_dark),
        }
    }
}

pub fn default_page_theme(app_dark: bool) -> PageTheme {
    PageThemePrefs::configured().default_theme(app_dark)
}

pub fn new_view(theme: PageTheme) -> View {
    let mut view = View::new();
    view.page_theme = theme;
    view
}

pub struct Tab {
    pub id: u64,
    pub path: PathBuf,
    /// A Start tab (`+`, ⌘T): no file yet, the start screen in its place (start.rs). A file
    /// opened from it takes the tab (`App::open_path`); it's never kept with the session.
    pub start: bool,
    /// The tab group it belongs to (`App::tab_groups`), if any.
    pub group: Option<u64>,
    pub title: String,
    pub doc: Option<Document>,
    #[cfg(feature = "fs")]
    pub(crate) inbox: Option<std::sync::Arc<crate::files::watch::Inbox>>,
    pub(crate) _scope: crate::files::ScopeGuard,
    pub error: Option<String>,
    /// `error` in words (`chrome::Failure`), and whether its Details are open.
    pub failure: Option<crate::chrome::Failure>,
    pub details: bool,
    /// The read-only format notice was closed for this tab.
    pub readonly_dismissed: bool,
    /// The file's own `/PageLayout` and `/Direction` (cover page alone, right to left), read the
    /// first time a layout needs them.
    pub hints: Option<(bool, bool)>,
    pub search: Search,
    /// Direction of / or ? in this tab, retained for n and N after the bar closes.
    pub(crate) vim_search: Option<bool>,
    /// / or ? hasn't been accepted yet. Esc discards this direction without changing n/N.
    pub(crate) vim_prompt: Option<bool>,
    pub(crate) marks: std::collections::HashMap<char, crate::nav::Spot>,
    pub outline: Vec<OutlineRow>,
    /// Whether the document's outline has been read (empty before this means still loading, not
    /// confirmed absent).
    pub outline_loaded: bool,
    /// The sidebar's folding and filter of `outline`.
    pub ov: crate::outline::View,
    /// The sidebar's Layers panel: the document's layers as rows, and their folding.
    pub layers_ui: crate::layers::State,
    pub opened_at: Instant,
    pub first_paint: Option<f32>,
    pub edit: crate::edit::TabEdit,
    /// The camera, and a second one while the document is split against itself (the focused
    /// pane's is always `view`).
    pub view: View,
    pub second: Option<View>,
    /// View ▸ Page appearance override applies to both panes until the tab closes.
    pub page_theme_override: Option<PagePreset>,
    /// The file needed repairing to be read (repair.rs).
    pub damaged: Option<crate::repair::Damaged>,
    /// The document's scripts: whether it has any, their session, what they ask (src/js.rs).
    pub js: crate::js::Scripts,
    /// Reading mode: the document as a column of text (reading/).
    pub reading: crate::reading::Reading,
    /// The page's 3D viewport, its model cache and the decode behind it (scene3d). Allocations
    /// wait until a page has a 3D annotation.
    pub scene3d: crate::scene3d::TabScene3D,
    /// A remote link's destination for the document opening in this tab, applied once it has
    /// (App::on_opened): the page the other file's link names.
    pub pending_remote_dest: Option<reader_core::gotor::RemoteDest>,
    /// The tool asked for before this PDF was opened, to run once it's on screen (task.rs).
    pub task: Option<&'static crate::task::Task>,
    /// Files outside this document's folder that the reader let a /GoToR link open: this tab's
    /// session only, never kept.
    pub approved_gotor: HashSet<std::path::PathBuf>,
    /// SyncTeX per-tab index presence, disk stamp, and forward-search highlight overlay.
    pub synctex: crate::synctex::TabState,
}

impl Tab {
    pub(crate) fn commit_vim_search(&mut self) -> bool {
        let Some(forward) = self.vim_prompt.take() else { return false };
        self.vim_search = Some(forward);
        true
    }

    /// Repeat from the current page if the reader moved away from the last match.
    pub(crate) fn resume_search(&mut self, viewport: [f32; 2]) {
        let at_hit = if self.reading.on { self.reading.at_hit() } else { self.hit_in_view(viewport) };
        if !at_hit {
            self.search.current = None;
        }
    }

    /// Whether the search's current match is on screen in the page view.
    pub(crate) fn hit_in_view(&self, viewport: [f32; 2]) -> bool {
        let Some((page, index)) = self.search.current else { return false };
        let layout = &self.view.layout;
        if page >= layout.len() {
            return false;
        }
        let bounds = layout.page_rect(page);
        let z = layout.zoom;
        let [x, y] = self.view.scroll;
        let screen = reader_core::Rect::from_xywh((x - bounds.x0) / z, (y - bounds.y0) / z, viewport[0] / z, viewport[1] / z);
        self.search.hits_on(page).get(index).is_some_and(|hit| hit.rects.iter().any(|r| screen.intersects(r)))
    }

    pub(crate) fn search_page(&self, viewport: [f32; 2]) -> usize {
        if self.vim_search.is_some() && self.reading.on && let Some(at) = crate::reading::position(&self.reading) {
            return at.page;
        }
        self.view.current_page(viewport)
    }

    pub fn new(id: u64, path: PathBuf) -> Self {
        Self::new_themed(id, path, default_page_theme(false))
    }

    pub fn new_themed(id: u64, path: PathBuf, theme: PageTheme) -> Self {
        let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        let scope = crate::files::acquire_scope(&path);
        Self {
            id,
            path,
            start: false,
            group: None,
            title,
            doc: None,
            #[cfg(feature = "fs")]
            inbox: None,
            _scope: scope,
            error: None,
            failure: None,
            details: false,
            readonly_dismissed: false,
            hints: None,
            search: Search::default(),
            vim_search: None,
            vim_prompt: None,
            marks: Default::default(),
            outline: Vec::new(),
            outline_loaded: false,
            ov: Default::default(),
            layers_ui: Default::default(),
            opened_at: Instant::now(),
            first_paint: None,
            edit: Default::default(),
            view: new_view(theme),
            second: None,
            page_theme_override: None,
            damaged: None,
            js: Default::default(),
            reading: Default::default(),
            scene3d: Default::default(),
            pending_remote_dest: None,
            task: None,
            approved_gotor: HashSet::new(),
            synctex: Default::default(),
        }
    }

    /// A Start tab: no file, the start screen, called New tab.
    pub fn start(id: u64) -> Self {
        Self::start_themed(id, default_page_theme(false))
    }

    pub fn start_themed(id: u64, theme: PageTheme) -> Self {
        Self { start: true, title: reader_i18n::t::mobile_new_tab().into(), ..Self::new_themed(id, PathBuf::new(), theme) }
    }

    /// Re-resolve the page theme from preferences while keeping any explicit per-tab override.
    pub fn apply_page_theme_prefs(&mut self, prefs: PageThemePrefs, app_dark: bool) -> bool {
        let theme = prefs.resolve(self.page_theme_override, app_dark);
        let changed = self.view.page_theme != theme || self.second.as_ref().is_some_and(|v| v.page_theme != theme);
        self.view.page_theme = theme;
        if let Some(v) = &mut self.second {
            v.page_theme = theme;
        }
        changed
    }

    /// The arrangement `per_row` gives this document: the spread options the reader chose, or
    /// as the file asks (read here the first time, so a document shown one page per row never
    /// reads them).
    pub fn arrangement(&mut self, per_row: u8) -> Arrange {
        if per_row <= 1 {
            return Arrange::default();
        }
        let hints = self.layout_hints();
        Arrange { per_row, cover: self.view.cover.unwrap_or(hints.0), r2l: self.view.r2l.unwrap_or(hints.1) }
    }

    /// Whether this document reads right to left, including in single-page view where
    /// `arrangement(1)` leaves `Arrange::r2l` unset.
    pub fn right_to_left(&mut self) -> bool {
        let a = self.view.layout.arrange;
        if a.per_row > 1 { a.r2l } else { self.view.r2l.unwrap_or_else(|| self.layout_hints().1) }
    }

    fn layout_hints(&mut self) -> (bool, bool) {
        match (self.hints, &self.doc) {
            (Some(h), _) => h,
            (None, Some(doc)) => {
                let info = doc.info();
                *self.hints.insert((info.cover_alone(), info.right_to_left()))
            }
            (None, None) => (false, false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{GAP, Layout};
    use reader_core::{Rect, Size};
    use std::sync::Arc;

    const VP: [f32; 2] = [1440.0, 800.0];
    const SCALE: f32 = 2.0;

    fn report() -> (Vec<Size>, View) {
        let mut sizes = vec![Size::new(794.0, 496.0); 25];
        sizes[24] = Size::new(2382.0, 1488.0);
        let mut v = View::new();
        (v.layout, v.scroll) = initial_view(Arc::new(sizes.clone()), Fit::Width, None, Arrange::default(), VP, SCALE);
        (v.placed, v.viewport) = (true, VP);
        v.apply_scroll(VP, SCALE);
        (sizes, v)
    }

    fn shown(v: &View, i: usize) -> Rect {
        let r = v.layout.page_rect(i);
        Rect::from_xywh(r.x0 - v.scroll[0], r.y0 - v.scroll[1], r.width(), r.height())
    }

    fn centred(v: &View, i: usize) -> bool {
        let r = shown(v, i);
        ((r.x0 + r.x1) * 0.5 - VP[0] * 0.5).abs() < 1.0
    }

    #[test]
    fn fit_width_fits_the_page_in_view_not_the_widest() {
        let (sizes, v) = report();
        let z = (VP[0] - 2.0 * GAP) / 794.0;
        assert!((v.zoom() - z).abs() < 0.01, "{} (the widest page's fit is 0.59)", v.zoom());
        assert!(v.layout.width > 2.5 * VP[0], "{}", v.layout.width);
        assert!(centred(&v, 0), "{:?} scrolled {:?}", shown(&v, 0), v.scroll);
        let mut p = View::new();
        (p.layout, p.scroll) = initial_view(Arc::new(vec![sizes[0]; 25]), Fit::Width, None, Arrange::default(), VP, SCALE);
        (p.placed, p.viewport) = (true, VP);
        p.apply_scroll(VP, SCALE);
        let before = shown(&p, 0);
        p.set_sizes(Arc::new(sizes), VP, SCALE);
        assert_eq!((p.zoom(), shown(&p, 0)), (v.zoom(), before));
        let mut phone = vec![Size::new(400.0, 800.0); 12];
        phone[5] = Size::new(800.0, 400.0);
        let (l, s) = initial_view(Arc::new(phone), Fit::Width, None, Arrange::default(), VP, SCALE);
        assert!((l.page_rect(0).width() - (VP[0] - 2.0 * GAP)).abs() < 2.0, "{:?}", l.page_rect(0));
        assert_eq!(s[0], ((l.width - VP[0]) * 0.5 * SCALE).round() / SCALE);
    }

    #[test]
    fn scrolling_past_a_wider_page_keeps_zoom_and_place() {
        let (_, mut v) = report();
        let (zoom, x) = (v.zoom(), v.scroll[0]);
        let end = ((v.layout.height - VP[1]) * SCALE).round() / SCALE;
        while v.scroll[1] < end {
            let y = v.scroll[1];
            v.pan([0.0, 100.0], false, VP, SCALE);
            assert_eq!((v.zoom(), v.scroll[0]), (zoom, x));
            assert_eq!(v.scroll[1], (y + 100.0).min(end));
        }
        let wide = shown(&v, 24);
        assert!(wide.x0 < 0.0 && wide.x1 > VP[0] && centred(&v, 24), "{wide:?}");
    }

    #[test]
    fn a_crop_fits_a_close_up_and_undo_fits_back() {
        let (mut sizes, mut v) = report();
        v.go_to(24, None, VP, SCALE);
        let zoom = v.zoom();
        assert_eq!(v.current_page(VP), 24);
        let at = shown(&v, 24);
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        assert_eq!((v.zoom(), shown(&v, 24)), (zoom, at));
        sizes[3] = Size::new(300.0, 200.0);
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        assert_eq!((v.zoom(), shown(&v, 24)), (zoom, at));
        sizes[3] = Size::new(794.0, 496.0);
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        let full = sizes[24];
        sizes[24] = Size::new(99.0, 130.0);
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        let r = shown(&v, 24);
        assert!((v.zoom() - (VP[0] - 2.0 * GAP) / 99.0).abs() < 0.02, "{}", v.zoom());
        assert!((r.width() - (VP[0] - 2.0 * GAP)).abs() < 2.0 && (r.y0 - GAP).abs() < 1.0 && centred(&v, 24), "{r:?}");
        sizes[24] = full;
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        let r = shown(&v, 24);
        assert!((v.zoom() - (VP[0] - 2.0 * GAP) / 2382.0).abs() < 0.01, "{}", v.zoom());
        assert!((r.y0 - GAP).abs() < 1.0 && centred(&v, 24) && r.x0 >= 0.0, "{r:?}");

        // Under Fit::Page, the same small crop fits whole inside the viewport height.
        v.fit = Fit::Page;
        sizes[24] = Size::new(99.0, 130.0);
        v.relay(Arc::new(sizes.clone()), |p| p, VP, SCALE);
        let r = shown(&v, 24);
        assert!((v.zoom() - (VP[1] - 2.0 * GAP) / 130.0).abs() < 0.02, "{}", v.zoom());
        assert!(r.y0 >= 0.0 && r.y1 <= VP[1] && r.height() > VP[1] * 0.9 && centred(&v, 24), "{r:?}");
        sizes[24] = full;
        v.relay(Arc::new(sizes), |p| p, VP, SCALE);
        let r = shown(&v, 24);
        assert!((v.zoom() - ((VP[0] - 2.0 * GAP) / 2382.0).min((VP[1] - 2.0 * GAP) / 1488.0)).abs() < 0.01, "{}", v.zoom());
        assert!(r.y0 >= 0.0 && r.y1 <= VP[1] && centred(&v, 24), "{r:?}");
    }

    #[test]
    fn short_landscape_pages_start_on_page_1_at_top() {
        let tall_vp = [390.0, 900.0];
        let sizes = Arc::new(vec![Size::new(794.0, 496.0); 5]);
        let mut v = View::new();
        v.layout = Layout::new(sizes, 1.0, tall_vp, SCALE);
        v.placed = true;
        v.viewport = tall_vp;
        v.scroll = [0.0, 0.0];
        assert_eq!(v.current_page(tall_vp), 0, "fresh open at top must report page 1 (index 0)");
        let row_h = v.layout.row_bottoms[0] - v.layout.row_tops[0];
        v.scroll[1] = v.layout.row_tops[0] + row_h * 0.6;
        assert_eq!(v.current_page(tall_vp), 1, "scrolling past half of page 1 advances to page 2");
    }
}