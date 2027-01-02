//! Open tabs, each tab's page and zoom, saved off the UI thread and restored on launch.

use reader_core::tabs::{TabGroup, TabLayout};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 1;

/// Settings ▸ General: whether a launch brings back the tabs left open (on by default).
const REOPEN: &str = "reopen-documents";

pub fn reopens() -> bool {
    crate::config::switch(REOPEN).unwrap_or(true)
}

/// The switch turned: the session saved again, with the tabs or without them.
pub fn set_reopens(s: &mut crate::app::App, on: bool) {
    crate::config::set(REOPEN, (!on).then_some(false));
    s.mark_dirty();
}

/// The saved session as a launch uses it: without its tabs (nor their split) when they don't
/// reopen, and without the files closed last when none are kept. An update restart sets
/// `reopen_once` so its tabs and split come back once even when `reopen-documents` is off.
/// Unsaved changes don't live here: a crash's are offered back from their journals either way
/// (recovery.rs).
pub fn for_launch(mut s: Session) -> Session {
    let once = std::mem::take(&mut s.reopen_once);
    let reopen = reopens() || once;
    if !reopen {
        (s.tabs, s.split, s.active) = (Vec::new(), None, 0);
        s.windows.clear();
    }
    if !crate::recents::enabled() {
        (s.recent, s.recent_meta) = (Vec::new(), Vec::new());
    }
    s
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedTab {
    pub path: PathBuf,
    /// 0-based page at the top of the view, and how far down it the view starts (0..1).
    pub page: usize,
    pub page_offset: f32,
    /// A stable place in a reflowable or named-anchor document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<reader_core::DocLocation>,
    pub zoom: f32,
    /// `"width"`, `"page"` or `"none"`.
    pub fit: String,
    /// Pages per row (1, 2, 4, 8 or 16), and the spread options the reader chose (unset: as
    /// the file asks).
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub per_row: u8,
    /// Whether the reader locked `per_row` (false: Auto, zooming steps between counts).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_row_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r2l: Option<bool>,
    /// The tab group it belongs to, if any (`Session::tab_groups`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u64>,
    /// The second view of a document split against itself (`Session::split`): its camera.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second: Option<Box<SavedTab>>,
}

/// Two panes (split.rs): their tabs (indices in `Session::tabs`, the same twice for one
/// document split against itself), which is focused, stacked or side by side, the left (top)
/// pane's share, and the sync offset (pages, page widths) when locked.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedSplit {
    pub tabs: [usize; 2],
    pub focus: usize,
    pub stacked: bool,
    pub ratio: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<[f32; 2]>,
    /// A comparison: left old, right new (it runs again on launch).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub compare: bool,
}

fn one() -> u8 {
    1
}

fn tab_layout_default(l: &TabLayout) -> bool {
    *l == TabLayout::default()
}

fn is_one(n: &u8) -> bool {
    *n == 1
}

impl SavedTab {
    pub fn restore(&self) -> crate::tab::Restore {
        let per_row = if crate::layout::Arrange::COUNTS.contains(&self.per_row) { self.per_row } else { 1 };
        crate::tab::Restore { page: self.page, page_offset: self.page_offset, zoom: self.zoom, per_row, per_row_locked: self.per_row_locked, cover: self.cover, r2l: self.r2l }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub version: u32,
    pub active: usize,
    pub sidebar: bool,
    /// The sidebar panel the reader prefers (`"outline"`, `"layers"`, or empty for Pages).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sidebar_panel: String,
    /// The left sidebar's width as it was dragged (`chrome::SIDEBAR_W` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_w: Option<f32>,
    pub tabs: Vec<SavedTab>,
    /// One-shot reopen after an update restart: restores `tabs` and `split` on the next launch
    /// even when `reopen-documents` is off, then clears itself (and scrubs `tabs`/`split` when
    /// the setting is off) on disk immediately at launch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reopen_once: bool,
    /// Files closed most recently, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<PathBuf>,
    /// What the start screen shows of them (recents.rs), by path: a list beside `recent` rather
    /// than in it, so a build from before it still reads the session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_meta: Vec<RecentMeta>,
    /// Outline entries the reader folded or unfolded, per document, newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folds: Vec<Folds>,
    /// Documents left in reading mode, newest first: they reopen in it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reading: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SavedSplit>,
    /// The last split of two documents was left synced: the next one starts so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sync_two: bool,
    /// The Settings page last open (its id), opened first next time.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub settings_page: String,
    /// The tab strip's layout (vertical or horizontal tabs, the rail's width and pinning).
    #[serde(default, skip_serializing_if = "tab_layout_default")]
    pub tab_layout: TabLayout,
    /// The tab groups, in the order they were made.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_groups: Vec<TabGroup>,
    /// The window as it was left: it opens there again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<SavedWindow>,
    /// Additional open windows beyond the first, in creation order. Omitted when only one window
    /// is open so single-window session files stay identical to before.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<SavedWindowSession>,
    /// The view the reader last chose: a document opened for the first time starts in it, as
    /// most readers do (Preview, Evince, SumatraPDF), rather than at the fit to width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<LastView>,
}

/// The window's place when it isn't maximized, as Rune reports it (`rune::WindowPlacement`,
/// physical pixels): the frame's top-left, the content's size and the display's scale, and
/// whether it was maximized over it, so that un-maximizing later goes back to that place.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedWindow {
    #[serde(default)]
    pub position: (i32, i32),
    #[serde(default)]
    pub size: (u32, u32),
    #[serde(default)]
    pub scale: f64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximized: bool,
}

impl SavedWindow {
    /// The place to keep: while maximized, the one un-maximizing returns to (Windows keeps it).
    pub fn of(p: &rune::WindowPlacement) -> SavedWindow {
        let (position, size) = p.restore.unwrap_or((p.position, p.content_size));
        SavedWindow { position, size, scale: p.scale, maximized: p.maximized }
    }

    /// The place to reopen at (`rune::App::window_placement`).
    pub fn placement(&self) -> rune::WindowPlacement {
        rune::WindowPlacement { position: self.position, content_size: self.size, scale: self.scale, maximized: self.maximized, ..Default::default() }
    }

    /// The content's size in points: the window's size as it opens.
    pub fn size_points(&self) -> (f32, f32) {
        self.placement().logical_content_size()
    }

    /// A place worth restoring: a real scale, and at least the window's minimum size.
    pub fn valid(&self) -> bool {
        let (w, h) = self.size_points();
        self.scale.is_finite() && self.scale > 0.0 && w >= 480.0 && h >= 360.0
    }
}

/// One additional open window's tabs, layout and placement (`Session::windows`).
/// The first window stays in `Session`'s top-level fields so older builds and legacy
/// single-window sessions keep reading and writing without a breaking format bump.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedWindowSession {
    #[serde(default)]
    pub active: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sidebar: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sidebar_panel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_w: Option<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<SavedTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<SavedSplit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tab_layout: Option<TabLayout>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_groups: Vec<TabGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<SavedWindow>,
}

/// The fit, zoom and pages per row of the view last used (`SavedTab`'s, without a place).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LastView {
    #[serde(default)]
    pub fit: String,
    #[serde(default)]
    pub zoom: f32,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub per_row: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub per_row_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<bool>,
}

impl LastView {
    /// A new document's start: its first page, in this view (right to left as the file asks).
    pub fn restore(&self) -> crate::tab::Restore {
        let per_row = if crate::layout::Arrange::COUNTS.contains(&self.per_row) { self.per_row } else { 1 };
        crate::tab::Restore { page: 0, page_offset: 0.0, zoom: if self.zoom.is_finite() && self.zoom > 0.0 { self.zoom } else { 1.0 }, per_row, per_row_locked: self.per_row_locked, cover: self.cover, r2l: None }
    }

    pub fn fit(&self) -> crate::tab::Fit {
        crate::tab::Fit::parse(&self.fit)
    }
}

/// A recent file's page count and its thumbnail's name (recents.rs), as it was when it closed.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RecentMeta {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

/// A document's outline entries whose open state the reader changed from the file's (rows in
/// the sidebar's order), kept while the outline has `rows` entries.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Folds {
    pub path: PathBuf,
    pub rows: usize,
    pub changed: Vec<u32>,
}

pub fn file(state_dir: &Path) -> PathBuf {
    state_dir.join("session.json")
}

struct RestoredLocation {
    path: PathBuf,
    primary: Option<reader_core::DocLocation>,
    second: Option<reader_core::DocLocation>,
}

struct RestoredSession {
    dir: PathBuf,
    tabs: Vec<RestoredLocation>,
}

/// The flow places of the last session read from each state folder, for the app's tabs restored
/// from it (boot starts opening before the app state exists, so the places wait here until the
/// tabs are made).
static RESTORED_LOCATIONS: std::sync::Mutex<Vec<RestoredSession>> = std::sync::Mutex::new(Vec::new());

fn remember_locations(dir: &Path, s: &Session) {
    let mut out = RESTORED_LOCATIONS.lock().unwrap_or_else(|e| e.into_inner());
    out.retain(|r| r.dir.as_path() != dir);
    let tabs = s
        .tabs
        .iter()
        .chain(s.windows.iter().flat_map(|w| w.tabs.iter()))
        .map(|tab| RestoredLocation {
            path: tab.path.clone(),
            primary: tab.location.clone(),
            second: tab.second.as_ref().and_then(|t| t.location.clone()),
        })
        .collect();
    out.push(RestoredSession { dir: dir.to_path_buf(), tabs });
}

pub fn clear_restored_locations(dir: Option<&Path>) {
    let mut out = RESTORED_LOCATIONS.lock().unwrap_or_else(|e| e.into_inner());
    match dir {
        Some(dir) => out.retain(|r| r.dir.as_path() != dir),
        None => out.clear(),
    }
}

/// Take the saved flow places for the tab restored for a path: the pane's and its split's.
pub fn take_restored_locations(dir: &Path, path: &Path) -> Option<(Option<reader_core::DocLocation>, Option<reader_core::DocLocation>)> {
    let mut out = RESTORED_LOCATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let session = out.iter_mut().find(|r| r.dir.as_path() == dir)?;
    let i = session.tabs.iter().position(|r| r.path == path)?;
    let r = session.tabs.remove(i);
    Some((r.primary, r.second))
}

pub fn load(state_dir: &Path) -> Option<Session> {
    let bytes = match std::fs::read(file(state_dir)) {
        Ok(b) => b,
        Err(_) => {
            clear_restored_locations(Some(state_dir));
            return None;
        }
    };
    let s: Session = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("the saved session in {} doesn't read, starting without it: {e}", file(state_dir).display());
            clear_restored_locations(Some(state_dir));
            return None;
        }
    };
    remember_locations(state_dir, &s);
    let tabs: usize = s.tabs.len() + s.windows.iter().map(|w| w.tabs.len()).sum::<usize>();
    tracing::debug!("restoring {tabs} tab(s) in {} window(s)", 1 + s.windows.len());
    Some(s)
}

/// Write atomically (temp file and rename). Call off the UI thread, or at quit.
pub fn save(state_dir: &Path, s: &Session) -> std::io::Result<()> {
    // A temporary file under a random name, created new: never one a fixed name lets someone
    // plant ahead (a symlink there would be written through), nor one two instances share.
    reader_core::private::dir(state_dir)?;
    reader_core::private::write(&file(state_dir), &serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?)
}

/// The saved session for a launch (`for_launch`). One that still keeps what the settings now say
/// not to (turned off in a settings file edited or copied while the app was closed) is written
/// again without it rather than left on disk until the next save: here, before any later save
/// could be overtaken by it, and only that once (a few kilobytes). An update restart's
/// `reopen_once` is cleared on disk at the same time.
pub fn load_for_launch(state_dir: &Path) -> Option<Session> {
    let s = load(state_dir)?;
    let had_reopen_once = s.reopen_once;
    let stale_tabs = !reopens() && (!s.tabs.is_empty() || s.split.is_some() || !s.windows.is_empty());
    let stale_recent = !crate::recents::enabled() && (!s.recent.is_empty() || !s.recent_meta.is_empty());
    let launch = for_launch(s);
    if had_reopen_once || stale_tabs || stale_recent {
        let mut on_disk = launch.clone();
        if !reopens() {
            (on_disk.tabs, on_disk.split, on_disk.active) = (Vec::new(), None, 0);
            on_disk.windows.clear();
        }
        save_or_log(state_dir, &on_disk);
    }
    Some(launch)
}

pub fn save_or_log(state_dir: &Path, s: &Session) {
    if let Err(e) = save(state_dir, s) {
        tracing::warn!("can't save the session in {}: {e}", state_dir.display());
    }
}

/// Browser-only UI flags from the session (`sidebar`, `sidebar_panel`, `sidebar_w`, `sync_two`,
/// `settings_page`, `tab_layout`). Never stores documents, file paths, recent files, tabs, tab
/// groups, outline folds or reading-mode document lists.
#[cfg(target_arch = "wasm32")]
type WebUi = (bool, String, Option<f32>, bool, String, TabLayout);

#[cfg(target_arch = "wasm32")]
static LAST_WEB_UI: std::sync::Mutex<Option<WebUi>> = std::sync::Mutex::new(None);

#[cfg(target_arch = "wasm32")]
pub fn load_web() -> Option<Session> {
    let st = crate::config::state();
    let sidebar = st.get::<bool>("sidebar").unwrap_or(false);
    let sidebar_panel = st.get::<String>("sidebar_panel").unwrap_or_default();
    let sidebar_w = st.get::<Option<f32>>("sidebar_w").flatten().map(crate::chrome::clamp_sidebar_w).filter(|w| (*w - crate::chrome::SIDEBAR_W).abs() > f32::EPSILON);
    let sync_two = st.get::<bool>("sync_two").unwrap_or(false);
    let settings_page = st.get::<String>("settings_page").unwrap_or_default();
    let tab_layout = st.get::<TabLayout>("tab_layout").unwrap_or_default();
    *LAST_WEB_UI.lock().unwrap_or_else(|e| e.into_inner()) = Some((sidebar, sidebar_panel.clone(), sidebar_w, sync_two, settings_page.clone(), tab_layout));
    if !sidebar && sidebar_panel.is_empty() && sidebar_w.is_none() && !sync_two && settings_page.is_empty() && tab_layout == TabLayout::default() {
        return None;
    }
    Some(Session { version: VERSION, sidebar, sidebar_panel, sidebar_w, sync_two, settings_page, tab_layout, ..Default::default() })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_web() -> Option<Session> {
    None
}

/// Persists only the non-document UI flags in the browser when one of them actually changed,
/// so scrolling or zooming a document never touches `localStorage`.
#[cfg(target_arch = "wasm32")]
pub fn save_web_ui(sidebar: bool, sidebar_panel: String, sidebar_w: Option<f32>, sync_two: bool, settings_page: String, tab_layout: TabLayout) {
    let next = (sidebar, sidebar_panel, sidebar_w, sync_two, settings_page, tab_layout);
    let prev = {
        let mut last = LAST_WEB_UI.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&next) {
            return;
        }
        last.replace(next.clone())
    };
    let mut st = crate::config::state();
    if prev.as_ref().is_none_or(|p| p.0 != next.0) {
        let _ = st.set("sidebar", &next.0);
    }
    if prev.as_ref().is_none_or(|p| p.1 != next.1) {
        let _ = st.set("sidebar_panel", &next.1);
    }
    if prev.as_ref().is_none_or(|p| p.2 != next.2) {
        let _ = st.set("sidebar_w", &next.2);
    }
    if prev.as_ref().is_none_or(|p| p.3 != next.3) {
        let _ = st.set("sync_two", &next.3);
    }
    if prev.as_ref().is_none_or(|p| p.4 != next.4) {
        let _ = st.set("settings_page", &next.4);
    }
    if prev.as_ref().is_none_or(|p| p.5 != next.5) {
        let _ = st.set("tab_layout", &next.5);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_web_ui(_sidebar: bool, _sidebar_panel: String, _sidebar_w: Option<f32>, _sync_two: bool, _settings_page: String, _tab_layout: TabLayout) {}

// Its one test plants a Unix symlink.
#[cfg(all(test, unix))]
mod layout_tests {
    use super::*;

    /// A symlink planted where a fixed temporary name would go is never written through, and the
    /// session still saves (and saves again over itself).
    #[cfg(unix)]
    #[test]
    fn saving_never_writes_through_a_planted_link() {
        let dir = std::env::temp_dir().join(format!("reader-session-{}", std::process::id()));
        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let victim = dir.join("victim");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, state.join("session.json.tmp")).unwrap();
        let s = Session { version: VERSION, ..Default::default() };
        save(&state, &s).unwrap();
        save(&state, &s).unwrap();
        let victim_after = std::fs::read(&victim).unwrap();
        let back = load(&state);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(victim_after, b"keep", "the link's target was overwritten");
        assert_eq!(back, Some(s));
    }

}

#[cfg(test)]
mod saved_tests {
    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("reader-session-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn dirs(&self) -> rune::dirs::AppDirs {
            rune::dirs::AppDirs::rooted(self.0.clone(), crate::brand::BUNDLE_ID)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn restart_session() -> Session {
        Session {
            version: VERSION,
            active: 1,
            tabs: vec![
                SavedTab { path: "/a.pdf".into(), page: 2, page_offset: 0.25, zoom: 1.25, fit: "width".into(), ..Default::default() },
                SavedTab { path: "/b.pdf".into(), page: 4, page_offset: 0.5, zoom: 0.75, fit: "page".into(), ..Default::default() },
            ],
            split: Some(SavedSplit { tabs: [0, 1], focus: 1, stacked: false, ratio: 0.4, ..Default::default() }),
            recent: vec!["/c.pdf".into()],
            recent_meta: vec![RecentMeta { path: "/c.pdf".into(), pages: Some(3), thumb: Some("thumb".into()) }],
            reopen_once: true,
            ..Default::default()
        }
    }

    /// #867: an update restart's one-shot `reopen_once` restores tabs, split and cameras once
    /// even with `reopen-documents` off, then scrubs them on disk; recents still follow their
    /// own switch. With `reopen-documents` on, tabs stay on disk but `reopen_once` clears.
    #[test]
    fn update_restart_reopens_once_when_reopen_documents_is_off() {
        let root = TempRoot::new("update-restart");
        let state = root.0.join("state");
        let original = restart_session();

        save(&state, &original).unwrap();
        crate::config::with_test("version = 1\nreopen-documents = false\n", || {
            let first = load_for_launch(&state).expect("saved session");
            assert_eq!(first.tabs, original.tabs);
            assert_eq!((first.active, first.split.clone()), (1, original.split.clone()));
            assert_eq!(first.recent, original.recent);
            assert!(!first.reopen_once, "the one-shot flag stays cleared after the launch");
            let on_disk = load(&state).expect("session on disk");
            assert!(!on_disk.reopen_once);
            assert!(on_disk.tabs.is_empty() && on_disk.split.is_none() && on_disk.active == 0);
            let second = load_for_launch(&state).expect("saved session");
            assert!(second.tabs.is_empty() && second.split.is_none() && second.active == 0);
        });

        save(&state, &original).unwrap();
        crate::config::with_test("version = 1\nreopen-documents = false\nrecent-files = false\n", || {
            let first = load_for_launch(&state).expect("saved session");
            assert_eq!(first.tabs, original.tabs);
            assert!(first.recent.is_empty() && first.recent_meta.is_empty());
            let on_disk = load(&state).expect("session on disk");
            assert!(!on_disk.reopen_once);
            assert!(on_disk.tabs.is_empty() && on_disk.split.is_none() && on_disk.active == 0);
            assert!(on_disk.recent.is_empty() && on_disk.recent_meta.is_empty());
        });

        save(&state, &original).unwrap();
        crate::config::with_test("version = 1\n", || {
            let first = load_for_launch(&state).expect("saved session");
            assert_eq!(first.tabs, original.tabs);
            assert_eq!(first.split, original.split);
            assert!(!first.reopen_once);
            let on_disk = load(&state).expect("session on disk");
            assert!(!on_disk.reopen_once);
            assert_eq!(on_disk.tabs, original.tabs);
            assert_eq!(on_disk.split, original.split);
        });
        crate::config::with_test("version = 1\nreopen-documents = false\n", || {
            let next = load_for_launch(&state).expect("saved session");
            assert!(next.tabs.is_empty() && next.split.is_none() && next.active == 0);
        });
    }

    #[test]
    fn reopen_once_is_omitted_when_false_and_older_sessions_read_as_false() {
        let off = Session { version: VERSION, ..Default::default() };
        let json = serde_json::to_string(&off).unwrap();
        assert!(!json.contains("reopen_once"), "false reopen_once must be omitted: {json}");
        let on = Session { version: VERSION, reopen_once: true, ..Default::default() };
        let back: Session = serde_json::from_slice(&serde_json::to_vec(&on).unwrap()).unwrap();
        assert!(back.reopen_once);
        let older: Session = serde_json::from_slice(br#"{"version":1,"active":0,"sidebar":false,"tabs":[]}"#).unwrap();
        assert!(!older.reopen_once);
        let explicit: Session = serde_json::from_slice(br#"{"version":1,"active":0,"sidebar":false,"tabs":[],"reopen_once":false}"#).unwrap();
        assert!(!explicit.reopen_once);
    }

    fn app_tab(id: u64, path: &str, zoom: f32, page: usize, offset: f32, viewport: [f32; 2]) -> crate::tab::Tab {
        let sizes = std::sync::Arc::new(vec![reader_core::Size::new(612.0, 792.0); 10]);
        let mut tab = crate::tab::Tab::new(id, path.into());
        tab.view.layout = crate::layout::Layout::new(sizes, zoom, viewport, 1.0);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        let l = &tab.view.layout;
        let h = l.sizes[page].h * l.zoom + crate::layout::GAP;
        tab.view.scroll = [0.0, l.tops[page] - crate::layout::GAP + offset * h];
        tab
    }

    /// #867 end to end: a normal save drops tabs with `reopen-documents` off; a cancelled or
    /// failed update restart leaves no `reopen_once`; a successful restart saves tabs, active
    /// tab, split and cameras once, and the launch restores them once and scrubs the disk.
    #[test]
    fn update_restart_saves_from_app_and_reopens_once() {
        let root = TempRoot::new("update-restart-app");
        let state = root.dirs().state().to_path_buf();
        let viewport = [500.0, 500.0];
        let mut app = crate::app::init_headless();
        app.dirs = Some(root.dirs());
        app.headless = false;
        app.tabs = vec![
            app_tab(1, "/a.pdf", 1.25, 1, 0.25, viewport),
            app_tab(2, "/b.pdf", 0.75, 3, 0.5, viewport),
        ];
        app.next_id = 3;
        crate::split::restore(&mut app, &SavedSplit { tabs: [0, 1], focus: 1, stacked: true, ratio: 0.4, ..Default::default() }, [1, 2]);
        app.active = 1;

        crate::config::with_test("version = 1\nreopen-documents = false\n", || {
            app.save_session(true);
            let normal = load(&state).expect("normal save");
            assert!(normal.tabs.is_empty() && normal.split.is_none() && normal.active == 0);
            assert!(!normal.reopen_once);

            app.updates.restarting = true;
            crate::updater::view::quit_cancelled(&mut app);
            assert!(!app.updates.restarting, "cancel keeps the window on the old version");
            let asked = std::cell::Cell::new(None);
            crate::quit_session_and_update(&mut app, |relaunch| {
                asked.set(Some(relaunch));
                true
            });
            assert_eq!(asked.get(), Some(false));
            let cancelled = load(&state).expect("cancelled save");
            assert!(cancelled.tabs.is_empty() && cancelled.split.is_none() && cancelled.active == 0);
            assert!(!cancelled.reopen_once);

            app.updates.restarting = true;
            let asked = std::cell::Cell::new(None);
            crate::quit_session_and_update(&mut app, |relaunch| {
                asked.set(Some(relaunch));
                false
            });
            assert_eq!(asked.get(), Some(true), "the restart asks the updater to relaunch");
            let after_failed = load(&state).expect("failed save");
            assert!(!after_failed.reopen_once);
            assert!(after_failed.tabs.is_empty() && after_failed.split.is_none() && after_failed.active == 0);

            app.updates.restarting = true;
            crate::quit_session_and_update(&mut app, |relaunch| {
                assert!(relaunch);
                true
            });
            let saved = load(&state).expect("restart save");
            assert!(saved.reopen_once);
            assert_eq!(saved.tabs.len(), 2);
            assert_eq!((saved.tabs[0].path.as_path(), saved.tabs[1].path.as_path()), (Path::new("/a.pdf"), Path::new("/b.pdf")));
            assert_eq!((saved.tabs[0].page, saved.tabs[1].page), (1, 3));
            assert!((saved.tabs[0].page_offset - 0.25).abs() < 0.01 && (saved.tabs[1].page_offset - 0.5).abs() < 0.01);
            assert!((saved.tabs[0].zoom - 1.25).abs() < 0.01 && (saved.tabs[1].zoom - 0.75).abs() < 0.01);
            assert_eq!(saved.active, 1);
            assert_eq!(saved.split.as_ref().map(|sp| (sp.tabs, sp.focus, sp.stacked)), Some(([0, 1], 1, true)));

            let first = load_for_launch(&state).expect("saved session");
            assert_eq!(first.tabs, saved.tabs);
            assert_eq!((first.active, first.split.clone()), (1, saved.split.clone()));
            assert!(!first.reopen_once);
            let scrubbed = load(&state).expect("session on disk");
            assert!(!scrubbed.reopen_once);
            assert!(scrubbed.tabs.is_empty() && scrubbed.split.is_none() && scrubbed.active == 0);
            let second = load_for_launch(&state).expect("saved session");
            assert!(second.tabs.is_empty() && second.split.is_none() && second.active == 0);
        });
    }

    /// #522, #529: a session saved before the switches were turned off (in a settings file
    /// edited while the app was closed) loses the recent files and tabs on disk at the launch,
    /// not only on screen.
    #[test]
    fn a_launch_with_the_switches_off_scrubs_the_saved_session() {
        let state = std::env::temp_dir().join(format!("reader-session-scrub-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let old = Session { version: VERSION, tabs: vec![SavedTab { path: "/a.pdf".into(), ..Default::default() }], recent: vec!["/b.pdf".into()], ..Default::default() };
        save(&state, &old).unwrap();
        crate::config::with_test("version = 1\n", || assert_eq!(load_for_launch(&state), Some(old.clone())));
        assert_eq!(load(&state), Some(old), "the defaults rewrote the session");
        crate::config::with_test("version = 1\nreopen-documents = false\nrecent-files = false\n", || {
            let s = load_for_launch(&state).unwrap();
            assert!(s.tabs.is_empty() && s.recent.is_empty());
        });
        let on_disk = load(&state).unwrap();
        let _ = std::fs::remove_dir_all(&state);
        assert!(on_disk.tabs.is_empty() && on_disk.recent.is_empty());
    }

    fn tab(per_row: u8, per_row_locked: bool) -> SavedTab {
        SavedTab { per_row, per_row_locked, zoom: 0.25, ..Default::default() }
    }

    /// A locked count survives a round trip, and a session written before it existed reads as
    /// Auto (one page per row, unlocked).
    #[test]
    fn a_locked_count_round_trips_and_older_sessions_read_as_auto() {
        for (n, locked) in [(1, true), (2, true), (1, false), (8, true)] {
            let s = Session { version: VERSION, tabs: vec![tab(n, locked)], ..Default::default() };
            let bytes = serde_json::to_vec(&s).unwrap();
            let back: Session = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(back, s);
            assert_eq!((back.tabs[0].per_row, back.tabs[0].per_row_locked), (n, locked));
            assert_eq!(back.tabs[0].restore().per_row_locked, locked);
        }
        let older: Session = serde_json::from_slice(br#"{"version":1,"active":0,"sidebar":false,"tabs":[{"path":"a.pdf","page":0,"page_offset":0.0,"zoom":1.0,"fit":"width"}]}"#).unwrap();
        assert_eq!((older.tabs[0].per_row, older.tabs[0].per_row_locked), (1, false));
    }

    /// #677: a second window's state round-trips beside the first, single-window sessions
    /// stay byte-compatible (no `windows` field), and `reopen-documents = false` drops extra
    /// windows like the first window's tabs, one-shot after an update restart.
    #[test]
    fn multi_window_session_round_trip_and_legacy_compat() {
        let legacy: Session = serde_json::from_slice(br#"{"version":1,"active":0,"sidebar":false,"tabs":[]}"#).unwrap();
        assert!(legacy.windows.is_empty());
        let single = Session { version: VERSION, tabs: vec![SavedTab { path: "/a.pdf".into(), ..Default::default() }], ..Default::default() };
        let json = serde_json::to_string(&single).unwrap();
        assert!(!json.contains("\"windows\""), "single-window session must omit windows: {json}");
        assert_eq!(serde_json::from_slice::<Session>(json.as_bytes()).unwrap(), single);

        let extra = SavedWindowSession {
            active: 1,
            sidebar: true,
            sidebar_panel: "outline".into(),
            sidebar_w: Some(312.0),
            tabs: vec![
                SavedTab { path: "/x.pdf".into(), page: 3, page_offset: 0.5, zoom: 1.5, fit: "page".into(), ..Default::default() },
                SavedTab { path: "/y.pdf".into(), ..Default::default() },
            ],
            split: Some(SavedSplit { tabs: [0, 1], focus: 0, stacked: true, ratio: 0.6, ..Default::default() }),
            tab_layout: Some(TabLayout { vertical: true, width: 260.0, pinned: false }),
            tab_groups: Vec::new(),
            window: Some(SavedWindow { position: (40, 60), size: (1000, 700), scale: 1.5, maximized: true }),
        };
        let mut multi = restart_session();
        multi.reopen_once = false;
        multi.windows = vec![extra.clone()];
        assert!(serde_json::to_string(&multi).unwrap().contains("\"windows\""));

        let root = TempRoot::new("multi-window");
        let state = root.0.join("state");
        save(&state, &multi).unwrap();
        assert_eq!(load(&state), Some(multi.clone()), "extra window round-trips through save/load");

        let mut once = multi.clone();
        once.reopen_once = true;
        save(&state, &once).unwrap();
        crate::config::with_test("version = 1\nreopen-documents = false\n", || {
            let first = load_for_launch(&state).expect("saved session");
            assert_eq!(first.windows, vec![extra.clone()]);
            assert_eq!(first.tabs, once.tabs);
            assert!(!first.reopen_once);
            assert!(load(&state).expect("session on disk").windows.is_empty());
            let second = load_for_launch(&state).expect("saved session");
            assert!(second.windows.is_empty() && second.tabs.is_empty());
        });

        save(&state, &multi).unwrap();
        crate::config::with_test("version = 1\nreopen-documents = false\n", || {
            let first = load_for_launch(&state).expect("saved session");
            assert!(first.windows.is_empty() && first.tabs.is_empty());
            assert!(load(&state).expect("session on disk").windows.is_empty());
        });
    }
}
