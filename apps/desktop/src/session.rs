//! Open tabs, each tab's page and zoom, saved off the UI thread and restored on launch.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 1;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SavedTab {
    pub path: PathBuf,
    /// 0-based page at the top of the view, and how far down it the view starts (0..1).
    pub page: usize,
    pub page_offset: f32,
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
    pub tabs: Vec<SavedTab>,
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

pub fn load(state_dir: &Path) -> Option<Session> {
    let bytes = std::fs::read(file(state_dir)).ok()?;
    let s: Session = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("the saved session in {} doesn't read, starting without it: {e}", file(state_dir).display());
            return None;
        }
    };
    tracing::debug!("restoring {} tab(s)", s.tabs.len());
    Some(s)
}

/// Write atomically (temp file and rename). Call off the UI thread, or at quit.
pub fn save(state_dir: &Path, s: &Session) -> std::io::Result<()> {
    // A temporary file under a random name, created new: never one a fixed name lets someone
    // plant ahead (a symlink there would be written through), nor one two instances share.
    reader_core::private::dir(state_dir)?;
    reader_core::private::write(&file(state_dir), &serde_json::to_vec_pretty(s).map_err(std::io::Error::other)?)
}

pub fn save_or_log(state_dir: &Path, s: &Session) {
    if let Err(e) = save(state_dir, s) {
        tracing::warn!("can't save the session in {}: {e}", state_dir.display());
    }
}

/// Browser-only UI flags from the session (`sidebar`, `sync_two`, `settings_page`). Never stores
/// documents, file paths, recent files, tabs, outline folds or reading-mode document lists.
#[cfg(target_arch = "wasm32")]
static LAST_WEB_UI: std::sync::Mutex<Option<(bool, bool, String)>> = std::sync::Mutex::new(None);

#[cfg(target_arch = "wasm32")]
pub fn load_web() -> Option<Session> {
    let st = crate::config::state();
    let sidebar = st.get::<bool>("sidebar").unwrap_or(false);
    let sync_two = st.get::<bool>("sync_two").unwrap_or(false);
    let settings_page = st.get::<String>("settings_page").unwrap_or_default();
    *LAST_WEB_UI.lock().unwrap_or_else(|e| e.into_inner()) = Some((sidebar, sync_two, settings_page.clone()));
    if !sidebar && !sync_two && settings_page.is_empty() {
        return None;
    }
    Some(Session { version: VERSION, sidebar, sync_two, settings_page, ..Default::default() })
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_web() -> Option<Session> {
    None
}

/// Persists only the three non-document UI flags in the browser when one of them actually changed,
/// so scrolling or zooming a document never touches `localStorage`.
#[cfg(target_arch = "wasm32")]
pub fn save_web_ui(sidebar: bool, sync_two: bool, settings_page: String) {
    let next = (sidebar, sync_two, settings_page);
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
        let _ = st.set("sync_two", &next.1);
    }
    if prev.as_ref().is_none_or(|p| p.2 != next.2) {
        let _ = st.set("settings_page", &next.2);
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_web_ui(_sidebar: bool, _sync_two: bool, _settings_page: String) {}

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
}
