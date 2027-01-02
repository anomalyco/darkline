//! Multiple peer desktop windows in one process (`#677`).
//!
//! `App` always keeps one live window's per-window fields directly in its own fields (the window
//! named by `Windows::current`, initially `"main"`), and parks every other live window in
//! `Windows::parked`. Rune's `App::turn_scope_with_key` calls `enter` and `leave` around every
//! view build, poll, input handler, hook and compositor frame, swapping the target window's
//! `WindowState` in with `std::mem::swap` (no cloning, and a zero-cost no-op when only one window
//! is open). Between turns, `order[0]` stays resident so callers inspecting `App` at rest see a
//! deterministic live window.
//!
//! Invariant: `order` has no duplicates, `order.len() == 1 + parked.len()`, `current` is in
//! `order` and not in `parked`, and `focused` is in `order`.
//!
//! On `wasm32`, native shared windows do not exist; the browser manages its own windows and tabs
//! (OS-API exclusion, see `docs/plans.md`), so `Windows` stays a single `"main"` window and
//! multi-window commands are gated behind `commands::Needs::MultiWindow`.

use crate::app::{Announced, App};
use crate::brand;
use crate::session::{self, SavedWindow, SavedWindowSession};
#[cfg(not(target_arch = "wasm32"))]
use crate::tab::Fit;
use crate::tab::Tab;
#[cfg(not(target_arch = "wasm32"))]
use crate::tiles;
use crate::tiles::Shown;
use reader_core::tabs::TabGroup;
use reader_core::{TileJob, TileKey};
use reader_i18n::t;
use rune::time::Instant;
use rune::{TextEdit, Tx};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

/// The primary window's key (matches Rune's default). Peer windows use monotonic `win-2`, `win-3`,
/// … keys and never reuse a closed window's key.
pub const PRIMARY_KEY: &str = "main";

/// Cascade offset (logical points) when opening a new window from a placed window.
#[cfg(not(target_arch = "wasm32"))]
const CASCADE_PT: f64 = 28.0;

/// Extra vertical slack (logical points) below the titlebar when matching a torn-out tab drop
/// against another window's tab strip.
#[cfg(not(target_arch = "wasm32"))]
const DROP_STRIP_SLACK: f64 = 16.0;

/// Per-window fields of `App`, swapped in and out by `WindowState::swap`.
/// Boxed inside `Windows::parked` so `App` stays small on the stack (Windows' 1 MB main thread).
pub struct WindowState {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub tab_groups: Vec<TabGroup>,
    pub tiles: HashMap<TileKey, Shown>,
    pub staged: HashMap<TileKey, Shown>,
    pub viewport: [f32; 2],
    pub scale: f32,
    pub text_scale: f32,
    pub observed_text_scale: Cell<f32>,
    pub sync_color_scheme: bool,
    pub sync_wheel_glide: bool,
    pub copy_rx: Option<Receiver<String>>,
    pub export: crate::export::State,
    pub image_export: crate::image_export::State,
    pub snapshot: crate::snapshot::State,
    pub sidebar: bool,
    pub sidebar_w: f32,
    pub search_open: bool,
    pub search_edit: TextEdit,
    pub search_sidebar: crate::search_sidebar::State,
    pub goto_open: bool,
    pub goto_edit: TextEdit,
    pub drive_name: Option<TextEdit>,
    pub announced: Announced,
    pub quit_requested: bool,
    pub title: String,
    pub document_edited: bool,
    pub sharp: Option<(u64, u32)>,
    pub sharp_since: Option<((u64, u32), Instant)>,
    pub jump: Option<(usize, Instant, bool)>,
    pub tab_drag: rune_kit::shell::TabDragState,
    pub rail: crate::rail::State,
    pub reveal_tab: bool,
    pub start: crate::start::Start,
    pub custom: crate::tools::Custom,
    pub palette: crate::palette::Palette,
    pub viewer: crate::reading::images::Viewer,
    pub drop_hover: bool,
    pub document_focused: bool,
    pub popup: Option<rune::PopupMenuRequest>,
    pub own_menu: Option<crate::own_menu::Open>,
    pub keyed: bool,
    pub space: Option<bool>,
    pub held: Option<(&'static crate::commands::Command, rune::Key)>,
    pub scroll_keys: Vec<crate::app::ScrollKey>,
    pub key_trigger: Option<crate::app::KeyTrigger>,
    pub panning: Option<[f32; 2]>,
    pub split: Option<crate::split::Split>,
    pub compare: Option<crate::compare::Compare>,
    pub overlay: crate::overlay::State,
    pub canvas: [f32; 2],
    pub canvas_at: [f32; 2],
    pub split_drop: Option<usize>,
    pub prev_tab: Option<u64>,
    pub following: bool,
    pub in_other: Option<bool>,
    pub window: Option<SavedWindow>,
    pub edit: Box<crate::edit::Edit>,
    pub settings: crate::settings::Settings,
    pub about: crate::about::About,
    pub(crate) signatures: Box<crate::signatures::Viewer>,
    pub layout_open: bool,
    pub aa_open: bool,
    pub alt_tap: Option<crate::keymap::AltTap>,
    pub alt_carry: crate::keymap::AltCarry,
    pub window_focused: bool,
    pub sharp_scale: Option<(u64, u32)>,
    pub zoom_since: Option<(u64, u32, Instant)>,
    pub present: crate::present::PresentState,
    pub rename: Option<Box<crate::rename::State>>,
    pub pending_gotor: Option<crate::nav::PendingGoToR>,
    pub pending_gotor_pick_dest: Option<reader_core::gotor::RemoteDest>,
    pub gotor_notice: Option<(String, Option<crate::nav::PendingGoToR>)>,
    pub link_preview: crate::link_preview::State,
    pub gpu: Option<crate::gpu::Scenes>,
    pub tiles_dirty: bool,
    pub wanted_tiles: Vec<TileJob>,
    pub minimized: bool,
}

impl WindowState {
    /// A fresh empty window inheriting non-document layout defaults from `s`.
    pub fn fresh(s: &App, placement: Option<SavedWindow>) -> Box<Self> {
        let mut edit = Box::<crate::edit::Edit>::default();
        edit.preferred_panel = s.edit.preferred_panel;
        edit.panel = s.edit.preferred_panel;
        let mut settings = crate::settings::Settings::default();
        settings.restore(&s.settings.page_id());
        Box::new(Self {
            tabs: Vec::new(),
            active: 0,
            tab_groups: Vec::new(),
            tiles: HashMap::new(),
            staged: HashMap::new(),
            viewport: [0.0, 0.0],
            scale: s.scale,
            text_scale: s.text_scale,
            observed_text_scale: Cell::new(s.text_scale),
            sync_color_scheme: false,
            sync_wheel_glide: false,
            copy_rx: None,
            export: Default::default(),
            image_export: Default::default(),
            snapshot: Default::default(),
            sidebar: false,
            sidebar_w: s.sidebar_w,
            search_open: false,
            search_edit: TextEdit::new(""),
            search_sidebar: Default::default(),
            goto_open: false,
            goto_edit: TextEdit::new(""),
            drive_name: None,
            announced: Default::default(),
            quit_requested: false,
            title: brand::NAME.to_string(),
            document_edited: false,
            sharp: None,
            sharp_since: None,
            jump: None,
            tab_drag: Default::default(),
            rail: Default::default(),
            reveal_tab: true,
            start: Default::default(),
            custom: Default::default(),
            palette: Default::default(),
            viewer: Default::default(),
            drop_hover: false,
            document_focused: false,
            popup: None,
            own_menu: None,
            keyed: false,
            space: None,
            held: None,
            scroll_keys: Vec::new(),
            key_trigger: None,
            panning: None,
            split: None,
            compare: None,
            overlay: Default::default(),
            canvas: [0.0, 0.0],
            canvas_at: [0.0, 0.0],
            split_drop: None,
            prev_tab: None,
            following: false,
            in_other: None,
            window: placement.filter(SavedWindow::valid),
            edit,
            settings,
            about: Default::default(),
            signatures: Default::default(),
            layout_open: false,
            aa_open: false,
            alt_tap: None,
            alt_carry: crate::keymap::AltCarry::None,
            window_focused: false,
            sharp_scale: None,
            zoom_since: None,
            present: Default::default(),
            rename: None,
            pending_gotor: None,
            pending_gotor_pick_dest: None,
            gotor_notice: None,
            link_preview: Default::default(),
            gpu: s.gpu.as_ref().map(|g| g.for_window(s.headless)),
            tiles_dirty: false,
            wanted_tiles: Vec::new(),
            minimized: false,
        })
    }

    /// Exchange every per-window field between `self` and `s`. Cannot panic.
    fn swap(&mut self, s: &mut App) {
        use std::mem::swap;
        swap(&mut self.tabs, &mut s.tabs);
        swap(&mut self.active, &mut s.active);
        swap(&mut self.tab_groups, &mut s.tab_groups);
        swap(&mut self.tiles, &mut s.tiles);
        swap(&mut self.staged, &mut s.staged);
        swap(&mut self.viewport, &mut s.viewport);
        swap(&mut self.scale, &mut s.scale);
        swap(&mut self.text_scale, &mut s.text_scale);
        swap(&mut self.observed_text_scale, &mut s.observed_text_scale);
        swap(&mut self.sync_color_scheme, &mut s.sync_color_scheme);
        swap(&mut self.sync_wheel_glide, &mut s.sync_wheel_glide);
        swap(&mut self.copy_rx, &mut s.copy_rx);
        swap(&mut self.export, &mut s.export);
        swap(&mut self.image_export, &mut s.image_export);
        swap(&mut self.snapshot, &mut s.snapshot);
        swap(&mut self.sidebar, &mut s.sidebar);
        swap(&mut self.sidebar_w, &mut s.sidebar_w);
        swap(&mut self.search_open, &mut s.search_open);
        swap(&mut self.search_edit, &mut s.search_edit);
        swap(&mut self.search_sidebar, &mut s.search_sidebar);
        swap(&mut self.goto_open, &mut s.goto_open);
        swap(&mut self.goto_edit, &mut s.goto_edit);
        swap(&mut self.drive_name, &mut s.drive_name);
        swap(&mut self.announced, &mut s.announced);
        swap(&mut self.quit_requested, &mut s.quit_requested);
        swap(&mut self.title, &mut s.title);
        swap(&mut self.document_edited, &mut s.document_edited);
        swap(&mut self.sharp, &mut s.sharp);
        swap(&mut self.sharp_since, &mut s.sharp_since);
        swap(&mut self.jump, &mut s.jump);
        swap(&mut self.tab_drag, &mut s.tab_drag);
        swap(&mut self.rail, &mut s.rail);
        swap(&mut self.reveal_tab, &mut s.reveal_tab);
        swap(&mut self.start, &mut s.start);
        swap(&mut self.custom, &mut s.custom);
        swap(&mut self.palette, &mut s.palette);
        swap(&mut self.viewer, &mut s.viewer);
        swap(&mut self.drop_hover, &mut s.drop_hover);
        swap(&mut self.document_focused, &mut s.document_focused);
        swap(&mut self.popup, &mut s.popup);
        swap(&mut self.own_menu, &mut s.own_menu);
        swap(&mut self.keyed, &mut s.keyed);
        swap(&mut self.space, &mut s.space);
        swap(&mut self.held, &mut s.held);
        swap(&mut self.scroll_keys, &mut s.scroll_keys);
        swap(&mut self.key_trigger, &mut s.key_trigger);
        swap(&mut self.panning, &mut s.panning);
        swap(&mut self.split, &mut s.split);
        swap(&mut self.compare, &mut s.compare);
        swap(&mut self.overlay, &mut s.overlay);
        swap(&mut self.canvas, &mut s.canvas);
        swap(&mut self.canvas_at, &mut s.canvas_at);
        swap(&mut self.split_drop, &mut s.split_drop);
        swap(&mut self.prev_tab, &mut s.prev_tab);
        swap(&mut self.following, &mut s.following);
        swap(&mut self.in_other, &mut s.in_other);
        swap(&mut self.window, &mut s.window);
        swap(&mut self.edit, &mut s.edit);
        swap(&mut self.settings, &mut s.settings);
        swap(&mut self.about, &mut s.about);
        swap(&mut self.signatures, &mut s.signatures);
        swap(&mut self.layout_open, &mut s.layout_open);
        swap(&mut self.aa_open, &mut s.aa_open);
        swap(&mut self.alt_tap, &mut s.alt_tap);
        swap(&mut self.alt_carry, &mut s.alt_carry);
        swap(&mut self.window_focused, &mut s.window_focused);
        swap(&mut self.sharp_scale, &mut s.sharp_scale);
        swap(&mut self.zoom_since, &mut s.zoom_since);
        swap(&mut self.present, &mut s.present);
        swap(&mut self.rename, &mut s.rename);
        swap(&mut self.pending_gotor, &mut s.pending_gotor);
        swap(&mut self.pending_gotor_pick_dest, &mut s.pending_gotor_pick_dest);
        swap(&mut self.gotor_notice, &mut s.gotor_notice);
        swap(&mut self.link_preview, &mut s.link_preview);
        swap(&mut self.gpu, &mut s.gpu);
        swap(&mut self.tiles_dirty, &mut s.windows.current_tiles_dirty);
        swap(&mut self.wanted_tiles, &mut s.windows.current_wanted);
        swap(&mut self.minimized, &mut s.windows.current_minimized);
    }
}

/// Registry of all live windows in this process.
pub struct Windows {
    /// Key of the window currently resident in `App`'s fields.
    pub current: String,
    /// Key of the most recently focused live window.
    pub focused: String,
    /// All live window keys in creation order.
    pub order: Vec<String>,
    /// Every live window except `current`.
    pub parked: HashMap<String, Box<WindowState>>,
    /// Monotonic counter for `win-N` peer keys (never reused).
    #[cfg(not(target_arch = "wasm32"))]
    next_seq: u64,
    /// True once `"main"` closed while at least one peer remained alive (Rune keeps the primary
    /// host as a windowless app owner with `window_key() == None`).
    pub primary_retired: bool,
    /// True once the app is quitting so `on_close` preserves windows for the quit session save.
    pub quitting: bool,
    /// Extra windows loaded from `session.json`, spawned on the first `poll` that has a `Tx`.
    pub pending_restore: Vec<SavedWindowSession>,
    /// Window key to activate on the next `poll` (set by `open_path` without a `Tx`).
    pub pending_focus: Option<String>,
    /// Whether the resident window needs `tiles::sync` after a shared renderer/GPU landing.
    pub current_tiles_dirty: bool,
    /// The resident window's last submitted `PageRenderer` job list.
    pub current_wanted: Vec<TileJob>,
    /// Whether the resident window is currently minimized (excluded from cross-window tab drops).
    pub current_minimized: bool,
    /// Set by the wrapped process `Waker` on every external background wake so whichever host
    /// receives Rune's primary-slot wake fans it out to live peer windows once without spinning.
    pub ext_wake: Arc<AtomicBool>,
    /// Handles of live peer windows.
    #[cfg(not(target_arch = "wasm32"))]
    pub handles: HashMap<String, rune::WindowHandle>,
}

impl Default for Windows {
    fn default() -> Self {
        Self {
            current: PRIMARY_KEY.to_string(),
            focused: PRIMARY_KEY.to_string(),
            order: vec![PRIMARY_KEY.to_string()],
            parked: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_seq: 2,
            primary_retired: false,
            quitting: false,
            pending_restore: Vec::new(),
            pending_focus: None,
            current_tiles_dirty: false,
            current_wanted: Vec::new(),
            current_minimized: false,
            ext_wake: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_arch = "wasm32"))]
            handles: HashMap::new(),
        }
    }
}

impl Windows {
    /// Number of live windows.
    pub fn count(&self) -> usize {
        self.order.len()
    }

    /// Whether the resident window is the most recently focused live window.
    pub fn is_focused(&self) -> bool {
        self.current == self.focused
    }

    /// Whether `key` names a currently live window.
    pub fn contains(&self, key: &str) -> bool {
        self.order.iter().any(|k| k == key)
    }

    /// Consume a pending external background wake; returns `true` when live peer windows should be
    /// woken (by returning `true` from `poll`) to inspect their own swapped-out state.
    pub fn take_peer_wake(&self) -> bool {
        self.ext_wake.swap(false, Ordering::AcqRel) && (self.order.len() > 1 || self.primary_retired)
    }

    /// Mark every live window (resident and parked) as needing `tiles::sync`.
    pub fn mark_all_tiles_dirty(&mut self) {
        self.current_tiles_dirty = true;
        for w in self.parked.values_mut() {
            w.tiles_dirty = true;
        }
    }

    /// Mark every parked window to push the current color scheme on its next `poll`.
    pub fn mark_parked_color_scheme(&mut self) {
        for w in self.parked.values_mut() {
            w.sync_color_scheme = true;
        }
    }

    /// Mark every parked window to push the current `smooth-scroll` setting on its next `poll`.
    pub fn mark_parked_wheel_glide(&mut self) {
        for w in self.parked.values_mut() {
            w.sync_wheel_glide = true;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn alloc_key(&mut self) -> String {
        loop {
            let key = format!("win-{}", self.next_seq);
            self.next_seq += 1;
            if !self.contains(&key) {
                return key;
            }
        }
    }
}

/// Make `key` the resident window in `s`. Returns `false` if `key` is not a live window.
pub fn select(s: &mut App, key: &str) -> bool {
    if s.windows.current == key {
        return true;
    }
    let Some(mut target) = s.windows.parked.remove(key) else {
        return false;
    };
    target.swap(s);
    let prev = std::mem::replace(&mut s.windows.current, key.to_string());
    s.windows.parked.insert(prev, target);
    true
}

/// `App::turn_scope_with_key` enter hook: swap `key` (or the focused live window for a retired
/// windowless primary whose `key` is `None` or already closed) into `App`.
pub fn enter(s: &mut App, key: Option<&str>) {
    if s.windows.parked.is_empty() {
        return;
    }
    if let Some(k) = key
        && select(s, k)
    {
        return;
    }
    let fallback = s.windows.focused.clone();
    if !select(s, &fallback)
        && let Some(first) = s.windows.order.first().cloned()
    {
        let _ = select(s, &first);
    }
}

/// `App::turn_scope_with_key` leave hook: restore `order[0]` as the resident window at rest so
/// headless callers reading `rt.state` between calls always see the primary (or first surviving)
/// window deterministically. Zero-cost when only one window is open.
pub fn leave(s: &mut App, _key: Option<&str>) {
    if s.windows.parked.is_empty() {
        return;
    }
    if let Some(first) = s.windows.order.first().cloned() {
        let _ = select(s, &first);
    }
}

/// Whether `tx` belongs to the currently resident live window (false when Rune polls the retired
/// windowless primary host after `"main"` closed).
pub fn is_own_tx(s: &App, tx: &Tx) -> bool {
    match tx.window_key() {
        Some(k) => k == s.windows.current,
        None => !s.windows.primary_retired,
    }
}

/// Run `f` with `key` temporarily swapped into `s`, then restore the previously resident window
/// (if it is still live). Returns `None` if `key` is not live.
pub fn with_window<R>(s: &mut App, key: &str, f: impl FnOnce(&mut App) -> R) -> Option<R> {
    if s.windows.current == key {
        return Some(f(s));
    }
    let prev = s.windows.current.clone();
    if !select(s, key) {
        return None;
    }
    let out = f(s);
    if !select(s, &prev)
        && let Some(first) = s.windows.order.first().cloned()
    {
        let _ = select(s, &first);
    }
    Some(out)
}

/// Run `f` once for every live window in creation order, restoring the original resident window.
pub fn for_each_window(s: &mut App, mut f: impl FnMut(&mut App)) {
    if s.windows.parked.is_empty() {
        f(s);
        return;
    }
    let prev = s.windows.current.clone();
    let keys = s.windows.order.clone();
    for key in keys {
        if select(s, &key) {
            f(s);
        }
    }
    let _ = select(s, &prev);
}

/// Find the live window key owning tab `tab_id`.
pub fn owner_of_tab(s: &App, tab_id: u64) -> Option<String> {
    if s.tabs.iter().any(|t| t.id == tab_id) {
        return Some(s.windows.current.clone());
    }
    s.windows
        .parked
        .iter()
        .find(|(_, w)| w.tabs.iter().any(|t| t.id == tab_id))
        .map(|(k, _)| k.clone())
}

/// Find another (parked) live window that already has `path` open as a non-Start tab.
pub fn other_window_with_path(s: &App, path: &Path) -> Option<(String, usize)> {
    for key in &s.windows.order {
        if *key == s.windows.current {
            continue;
        }
        if let Some(w) = s.windows.parked.get(key)
            && let Some(i) = w.tabs.iter().position(|t| !t.start && t.path == path)
        {
            return Some((key.clone(), i));
        }
    }
    None
}

/// Record a focus transition for the currently resident window.
pub fn note_focus(s: &mut App, focused: bool) {
    if focused && s.windows.contains(&s.windows.current) {
        s.windows.focused = s.windows.current.clone();
    }
}

/// Focus a live window by key.
pub fn focus(s: &mut App, key: &str, tx: &mut Tx) {
    if !s.windows.contains(key) {
        return;
    }
    s.windows.focused = key.to_string();
    tx.focus_window(key);
}

/// Short human-readable label for a window in menus and pickers.
pub fn window_label(tabs: &[Tab], active: usize) -> String {
    match tabs.get(active) {
        Some(tab) if tab.edit.dirty() => format!("{} •", tab.title),
        Some(tab) => tab.title.clone(),
        None => t::mobile_new_tab().to_string(),
    }
}

/// Full native window title for `tabs`/`active`.
pub fn window_title(tabs: &[Tab], active: usize) -> String {
    match tabs.get(active) {
        Some(tab) if tab.edit.dirty() => t::window_title_edited(&tab.title, brand::NAME),
        Some(tab) => format!("{} — {}", tab.title, brand::NAME),
        None => brand::NAME.to_string(),
    }
}

/// All live windows in creation order: `(key, label, is_current)`.
pub fn list(s: &App) -> Vec<(String, String, bool)> {
    s.windows
        .order
        .iter()
        .filter_map(|key| {
            if *key == s.windows.current {
                Some((key.clone(), window_label(&s.tabs, s.active), true))
            } else {
                let w = s.windows.parked.get(key)?;
                Some((key.clone(), window_label(&w.tabs, w.active), false))
            }
        })
        .collect()
}

/// All live windows except the currently resident one: `(key, label)`.
pub fn others(s: &App) -> Vec<(String, String)> {
    list(s).into_iter().filter(|(_, _, cur)| !cur).map(|(k, l, _)| (k, l)).collect()
}

/// Record the resident window's wanted tile jobs and return the combined list across all live
/// windows (resident window first, deduplicated by `TileKey`) so one window's `tiles::sync` never
/// cancels another window's in-flight renders.
pub fn combined_wanted(windows: &mut Windows, jobs: Vec<TileJob>) -> Vec<TileJob> {
    if windows.parked.is_empty() {
        windows.current_wanted.clear();
        return jobs;
    }
    windows.current_wanted = jobs.clone();
    let mut seen: HashSet<TileKey> = jobs.iter().map(|j| j.key).collect();
    let mut out = jobs;
    for key in &windows.order {
        let Some(w) = windows.parked.get(key) else { continue };
        for job in &w.wanted_tiles {
            if seen.insert(job.key) {
                out.push(job.clone());
            }
        }
    }
    out
}

/// Quantized display scales at which `doc_id` is currently shown in parked windows.
pub fn other_scales_for_doc(windows: &Windows, doc_id: u64) -> Vec<u32> {
    let mut out = Vec::new();
    for w in windows.parked.values() {
        for tab in &w.tabs {
            if tab.doc.as_ref().is_some_and(|d| d.id() == doc_id) {
                out.push(TileKey::quantize(tab.view.layout.zoom * w.scale));
                if let Some(v) = &tab.second {
                    out.push(TileKey::quantize(v.layout.zoom * w.scale));
                }
            }
        }
    }
    out
}

/// Visible (on-screen) GPU scene batches for every parked window, so one window's `tiles::sync`
/// keeps other windows' visible pages queued and pinned inside the shared `gpu::Scenes` cache.
pub fn parked_visible_scenes(windows: &Windows) -> Vec<(reader_core::Document, Vec<usize>, f32, reader_core::PageTheme)> {
    if windows.parked.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let push_view = |out: &mut Vec<_>, doc: &reader_core::Document, v: &crate::tab::View, fallback_vh: f32, scale: f32| {
        if v.layout.is_empty() || v.layout.arrange.grid() {
            return;
        }
        let vh = if v.viewport[1] > 0.0 { v.viewport[1] } else { fallback_vh };
        if vh <= 0.0 {
            return;
        }
        let pages: Vec<usize> = v.layout.range(v.scroll[1], v.scroll[1] + vh).collect();
        if !pages.is_empty() {
            out.push((doc.clone(), pages, v.layout.zoom * scale, v.page_theme));
        }
    };
    for key in &windows.order {
        let Some(w) = windows.parked.get(key) else { continue };
        if w.minimized {
            continue;
        }
        if let Some(tab) = w.tabs.get(w.active)
            && let Some(doc) = &tab.doc
        {
            push_view(&mut out, doc, &tab.view, w.viewport[1], w.scale);
        }
        if let Some(sp) = &w.split {
            let other_side = 1 - sp.focus.min(1);
            if let Some(other_id) = sp.sides[other_side]
                && let Some(tab) = w.tabs.iter().find(|t| t.id == other_id)
                && let Some(doc) = &tab.doc
            {
                let v = if sp.same() { tab.second.as_ref().unwrap_or(&tab.view) } else { &tab.view };
                push_view(&mut out, doc, v, w.viewport[1], w.scale);
            }
        }
    }
    out
}

/// Build the `SharedWindowSpec` for a peer window.
#[cfg(not(target_arch = "wasm32"))]
pub fn peer_spec(key: &str, title: &str, placement: Option<SavedWindow>, headless: bool) -> rune::SharedWindowSpec<App> {
    let valid_placement = placement.filter(SavedWindow::valid);
    let size = valid_placement.map_or(crate::WINDOW, |w| w.size_points());
    let mut spec = rune::SharedWindowSpec::new(key, title, size, crate::view)
        .keep_app_alive()
        .min_size((480.0, 360.0))
        .tab_visits_controls(true)
        .wheel_glide(crate::app::smooth_scroll())
        .color_scheme(crate::appearance::chosen())
        .modifier_keys()
        .poll(crate::app::poll)
        .on_key(crate::keymap::after)
        .on_key_capture(crate::keymap::dispatch)
        .on_key_up_capture(crate::keymap::key_up_capture)
        .on_mods(crate::on_modifiers)
        .on_popup_menu(crate::on_popup_menu)
        .on_focus(crate::on_focus)
        .on_visibility(crate::on_visibility)
        .on_close_request(crate::edit::on_close_request)
        .on_open_failed(on_open_failed)
        .on_close(on_close)
        .on_placement(App::placed);
    if !headless {
        spec = spec
            .titlebar(rune::Titlebar::new(crate::chrome::TITLEBAR_H).traffic_lights(crate::chrome::TRAFFIC_LIGHTS.0, crate::chrome::TRAFFIC_LIGHTS.1))
            .compositor(crate::compositor::compositor(std::env::var_os(brand::env_var("TRACE")).is_some()));
        spec = crate::print::attach_shared(spec);
    }
    if let Some(p) = valid_placement {
        spec = spec.window_placement(p.placement());
    }
    spec
}

#[cfg(not(target_arch = "wasm32"))]
fn cascaded_placement(from: Option<SavedWindow>) -> Option<SavedWindow> {
    let w = from.filter(SavedWindow::valid)?;
    if w.maximized {
        return None;
    }
    let delta = (CASCADE_PT * w.scale).round() as i32;
    Some(SavedWindow {
        position: (w.position.0.saturating_add(delta), w.position.1.saturating_add(delta)),
        ..w
    })
}

/// Register a fresh parked `WindowState` and return its new key.
#[cfg(not(target_arch = "wasm32"))]
fn insert_fresh(s: &mut App, placement: Option<SavedWindow>) -> String {
    let key = s.windows.alloc_key();
    let state = WindowState::fresh(s, placement);
    s.windows.order.push(key.clone());
    s.windows.parked.insert(key.clone(), state);
    with_window(s, &key, |s| {
        crate::edit::tool_palette::load(s);
    });
    key
}

/// Remove a parked window that failed to open synchronously, returning its state.
#[cfg(not(target_arch = "wasm32"))]
fn remove_parked(s: &mut App, key: &str) -> Option<Box<WindowState>> {
    if s.windows.current == key {
        return None;
    }
    s.windows.order.retain(|k| k != key);
    s.windows.handles.remove(key);
    if s.windows.focused == key {
        s.windows.focused = s.windows.current.clone();
    }
    s.windows.parked.remove(key)
}

/// Open a new empty peer window (showing the Start screen).
pub fn new_window(s: &mut App, tx: &mut Tx) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, tx);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let placement = cascaded_placement(s.window);
        let key = insert_fresh(s, placement);
        let spec = peer_spec(&key, brand::NAME, placement, s.headless);
        let handle = tx.open_shared_window(spec);
        if handle.is_closed() {
            tracing::warn!("failed to open new window {key}: {:?}", handle.failure());
            let _ = remove_parked(s, &key);
            return None;
        }
        s.windows.handles.insert(key.clone(), handle);
        s.windows.focused = key.clone();
        tx.focus_window(&key);
        s.mark_dirty();
        crate::menu::refresh();
        Some(key)
    }
}

/// Close the currently resident window without re-running `on_close_request`. When `tx` belongs
/// to a different host (such as the retired windowless primary receiving a fallback native menu
/// action), route the close through `Tx::in_window` so it hits the resident peer window.
pub(crate) fn close_resident_window(s: &App, tx: &mut Tx) {
    if is_own_tx(s, tx) {
        tx.close_window();
    } else {
        tx.in_window(s.windows.current.clone(), |tx| tx.close_window());
    }
}

/// Close the currently resident window, running `edit::on_close_request` first because
/// `Tx::close_window` bypasses it.
pub fn close_current_window(s: &mut App, tx: &mut Tx) {
    if matches!(crate::edit::on_close_request(s, tx), rune::CloseResponse::Close) {
        close_resident_window(s, tx);
    }
}

/// Extract `tab_id` from the resident window without closing its document, caches, file watcher,
/// recovery journal, dirty state, undo/redo history, or scroll/page/zoom view.
#[cfg(not(target_arch = "wasm32"))]
fn detach_tab(s: &mut App, tab_id: u64) -> Option<Tab> {
    let i = s.tabs.iter().position(|t| t.id == tab_id)?;
    if !crate::edit::commit_typing(s) || !crate::edit::can_detach_tab(s, tab_id) {
        return None;
    }
    // Re-resolve in case committing typing changed indices (it shouldn't, but stay safe).
    let i = s.tabs.iter().position(|t| t.id == tab_id).unwrap_or(i);
    if i >= s.tabs.len() {
        return None;
    }
    if i == s.active || s.split.is_some() {
        crate::edit::markup::leave_tab(s);
    }
    crate::link_preview::dismiss(s);
    // Return lent tile pixels to the shared renderer cache BEFORE removing the tab so `give_back`
    // still sees the tab's document and the destination window reuses them with zero copy.
    tiles::let_go(s);
    let in_split = s.split.is_some();
    let keep = crate::split::closing(s, tab_id);
    let mut tab = s.tabs.remove(i);
    tab.view.stop_scroll_motion();
    tab.group = None;
    // A self-split's second pane belongs to the source window's split, which just ended.
    tab.second = None;
    if let Some(doc) = &tab.doc {
        let doc_id = doc.id();
        s.edit.thumbs.retain(|k, _| k.doc != doc_id);
        s.edit.pi.forget_doc(doc_id);
        crate::link_preview::forget_doc(s, doc_id);
    }
    crate::edit::on_tab_detached(s, tab_id);
    crate::edit::replace_pages::on_tab_closed(s, tab_id);
    crate::rename::on_tab_closed(s, tab_id);
    if s.prev_tab == Some(tab_id) {
        s.prev_tab = None;
    }
    if s.active >= s.tabs.len() {
        s.active = s.tabs.len().saturating_sub(1);
    } else if i < s.active {
        s.active -= 1;
    }
    if let Some(j) = keep.and_then(|k| s.tabs.iter().position(|t| t.id == k)) {
        s.active = j;
    }
    if in_split {
        crate::split::arrange(s);
    }
    crate::edit::bookmarks::clear_selection(s);
    crate::edit::sync_panel(s);
    crate::search_sidebar::sync_input(s);
    s.prune_tab_groups();
    s.reveal_tab = true;
    tiles::sync(s);
    Some(tab)
}

/// Insert a detached `tab` into the resident window and make it active, preserving its document,
/// dirty state, undo history, and camera.
#[cfg(not(target_arch = "wasm32"))]
fn attach_tab(s: &mut App, mut tab: Tab) {
    crate::settings::close(s);
    crate::link_preview::dismiss(s);
    if !s.tabs.is_empty() {
        crate::edit::markup::leave_tab(s);
        if let Some(cur) = s.tabs.get_mut(s.active) {
            cur.view.stop_scroll_motion();
        }
    }
    tab.group = None;
    let idx = if s.tabs.len() == 1 && s.tabs[0].start && !tab.start {
        s.tabs[0] = tab;
        0
    } else {
        s.tabs.push(tab);
        s.tabs.len() - 1
    };
    s.active = idx;
    s.search_open = false;
    s.reveal_tab = true;
    crate::split::left(s);
    crate::edit::bookmarks::clear_selection(s);
    crate::edit::sync_panel(s);
    crate::search_sidebar::sync_input(s);
    s.windows.current_tiles_dirty = true;
    if s.viewport[0] > 0.0 && s.viewport[1] > 0.0 {
        tiles::sync(s);
        s.windows.current_tiles_dirty = false;
    }
}

/// Move the active tab of the resident window into a new peer window.
pub fn move_active_to_new_window(s: &mut App, tx: &mut Tx) {
    if let Some(id) = s.tab().map(|t| t.id) {
        let _ = move_tab_to_new_window(s, id, tx);
    }
}

/// Move `tab_id` from the resident window into a new peer window (requires 2+ tabs in the source
/// window so a sole tab isn't pointlessly recreated in a new window).
pub fn move_tab_to_new_window(s: &mut App, tab_id: u64, tx: &mut Tx) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, tab_id, tx);
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if s.tabs.len() <= 1 {
            return None;
        }
        let placement = cascaded_placement(s.window);
        let tab = detach_tab(s, tab_id)?;
        let key = insert_fresh(s, placement);
        let mut initial_title = brand::NAME.to_string();
        with_window(s, &key, |s| {
            attach_tab(s, tab);
            initial_title = window_title(&s.tabs, s.active);
            s.title = initial_title.clone();
        });
        let spec = peer_spec(&key, &initial_title, placement, s.headless);
        let handle = tx.open_shared_window(spec);
        if handle.is_closed() {
            tracing::warn!("failed to open window {key} for moved tab: {:?}", handle.failure());
            if let Some(mut failed) = remove_parked(s, &key) {
                for rescued in failed.tabs.drain(..) {
                    attach_tab(s, rescued);
                }
            }
            return None;
        }
        s.windows.handles.insert(key.clone(), handle);
        s.windows.focused = key.clone();
        tx.focus_window(&key);
        s.mark_dirty();
        crate::menu::refresh();
        Some(key)
    }
}

/// Move `tab_id` from the resident window into another live window `target_key`. If the source
/// window is left with no tabs, it closes cleanly.
pub fn move_tab_to_window(s: &mut App, tab_id: u64, target_key: &str, tx: &mut Tx) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, tab_id, target_key, tx);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if target_key == s.windows.current || !s.windows.contains(target_key) {
            return false;
        }
        let Some(tab) = detach_tab(s, tab_id) else {
            return false;
        };
        let emptied = s.tabs.is_empty();
        with_window(s, target_key, |s| attach_tab(s, tab));
        s.windows.focused = target_key.to_string();
        tx.focus_window(target_key);
        if emptied && s.windows.count() > 1 {
            close_resident_window(s, tx);
        }
        s.mark_dirty();
        crate::menu::refresh();
        true
    }
}

/// Map a window-local logical drop point `pt` in the resident window to another live window whose
/// top tab-strip band contains it, using `SavedWindow` placements reported by Rune.
/// Returns `None` on Wayland (where compositors do not expose global window coordinates).
#[cfg(not(target_arch = "wasm32"))]
fn window_at_drop(s: &App, pt: [f32; 2]) -> Option<String> {
    let src = s.window.filter(SavedWindow::valid)?;
    if !pt[0].is_finite() || !pt[1].is_finite() {
        return None;
    }
    // On macOS, `SavedWindow` stores logical desktop coordinates multiplied by each window's own
    // display scale, so normalize to logical points for mixed-DPI setups. On Windows and X11,
    // `position` and `size` share one physical desktop pixel space.
    let (sx, sy) = if cfg!(target_os = "macos") {
        (src.position.0 as f64 / src.scale + pt[0] as f64, src.position.1 as f64 / src.scale + pt[1] as f64)
    } else {
        (src.position.0 as f64 + pt[0] as f64 * src.scale, src.position.1 as f64 + pt[1] as f64 * src.scale)
    };
    // Check most recently focused window first, then reverse creation order.
    let mut candidates: Vec<&String> = s.windows.order.iter().filter(|k| **k != s.windows.current).rev().collect();
    if let Some(pos) = candidates.iter().position(|k| **k == s.windows.focused) {
        let f = candidates.remove(pos);
        candidates.insert(0, f);
    }
    for key in candidates {
        let Some(w) = s.windows.parked.get(key) else { continue };
        if w.minimized {
            continue;
        }
        let Some(dst) = w.window.filter(SavedWindow::valid) else { continue };
        let (left, top, right, strip_h) = if cfg!(target_os = "macos") {
            let l = dst.position.0 as f64 / dst.scale;
            let t = dst.position.1 as f64 / dst.scale;
            (l, t, l + dst.size.0 as f64 / dst.scale, crate::chrome::TITLEBAR_H as f64 + DROP_STRIP_SLACK)
        } else {
            let l = dst.position.0 as f64;
            let t = dst.position.1 as f64;
            (l, t, l + dst.size.0 as f64, (crate::chrome::TITLEBAR_H as f64 + DROP_STRIP_SLACK) * dst.scale)
        };
        if sx >= left && sx <= right && sy >= top && sy <= top + strip_h {
            return Some(key.clone());
        }
    }
    None
}

/// Handle a tab torn off the tab strip (horizontal or vertical):
/// 1. Dropping on the canvas's outer thirds opens a Split View (existing behaviour).
/// 2. Dropping over another open window's tab strip (when OS placement is available) moves the
///    tab into that window.
/// 3. Otherwise, with 2+ tabs in the source window, tears the tab off into a new peer window.
pub fn tear_out_tab(s: &mut App, id: &str, at: Option<[f32; 2]>, tx: &mut Tx) {
    if crate::split::tear_out(s, id, at) {
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Ok(tab_id) = id.parse::<u64>() else { return };
        if let Some(pt) = at
            && let Some(target) = window_at_drop(s, pt)
            && move_tab_to_window(s, tab_id, &target, tx)
        {
            return;
        }
        if s.tabs.len() > 1 {
            let _ = move_tab_to_new_window(s, tab_id, tx);
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = tx;
}

/// Open a keyboard-accessible picker menu under the titlebar's menu button to move the active tab
/// into another open window (used by the command palette and custom shortcuts).
pub fn open_move_picker(s: &mut App, tx: &mut Tx) {
    let Some(tab_id) = s.tab().map(|t| t.id) else { return };
    let targets = others(s);
    if targets.is_empty() {
        return;
    }
    use crate::own_menu::{At, Item, Rows};
    let rows = targets.into_iter().fold(Rows::new(), |r, (key, label)| r.item(Item::new(key, label))).done();
    tx.focus("app-menu", true);
    crate::own_menu::open(s, t::move_tab_to_window(), rows, At::Under("app-menu".into()), move |s, picked, tx| {
        move_tab_to_window(s, tab_id, picked, tx);
    });
}

/// Open a keyboard-accessible picker menu under the titlebar's menu button to switch focus to
/// another open window (used by the command palette and custom shortcuts).
pub fn open_switch_picker(s: &mut App, tx: &mut Tx) {
    if s.windows.count() <= 1 {
        return;
    }
    use crate::own_menu::{At, Item, Rows};
    let rows = list(s)
        .into_iter()
        .fold(Rows::new(), |r, (key, label, cur)| r.item(Item::new(key, label).checked(cur)))
        .done();
    tx.focus("app-menu", true);
    crate::own_menu::open(s, t::switch_window(), rows, At::Under("app-menu".into()), |s, picked, tx| {
        focus(s, picked, tx);
    });
}

/// Route OS file-open requests (Finder, Explorer, D-Bus) into the most recently focused live
/// window (or focus the window that already has the file open). Returns the window key focused.
pub fn open_paths_in_focused(s: &mut App, files: &[PathBuf], tx: &mut Tx) -> String {
    let target = s.windows.focused.clone();
    for f in files {
        crate::files::remember_scope(f);
        let path = f.clone();
        let _ = with_window(s, &target, |s| s.open_path(path));
    }
    let focus_key = s.windows.pending_focus.take().filter(|k| s.windows.contains(k)).unwrap_or(target);
    focus(s, &focus_key, tx);
    focus_key
}

/// Rescue any tabs from a peer window whose native creation failed before `on_close` drops it,
/// so a failed window creation can never lose a moved tab or its unsaved edits.
#[cfg(not(target_arch = "wasm32"))]
pub fn on_open_failed(s: &mut App, reason: &str, tx: &mut Tx) {
    let failed_key = tx.window_key().unwrap_or(&s.windows.current).to_string();
    tracing::warn!("window {failed_key} failed to open: {reason}");
    if s.windows.count() <= 1 {
        return;
    }
    let fallback = if s.windows.focused != failed_key && s.windows.contains(&s.windows.focused) {
        s.windows.focused.clone()
    } else if let Some(k) = s.windows.order.iter().find(|k| **k != failed_key).cloned() {
        k
    } else {
        return;
    };
    let rescued: Vec<Tab> = with_window(s, &failed_key, |s| std::mem::take(&mut s.tabs)).unwrap_or_default();
    if !rescued.is_empty() {
        with_window(s, &fallback, |s| {
            for tab in rescued {
                attach_tab(s, tab);
            }
        });
    }
}

/// `on_close` hook for both the primary window and every peer window.
///
/// When quitting, or when the last remaining window closes (Rune runs `on_quit` immediately after
/// the last window's `on_close`), the window's tabs stay intact so `on_quit` saves the session.
/// When another peer window remains alive, this window's tabs and caches are released and a
/// surviving window becomes resident.
pub fn on_close(s: &mut App, tx: &mut Tx) {
    let closing_key = tx.window_key().map(str::to_owned).unwrap_or_else(|| s.windows.current.clone());
    #[cfg(not(target_arch = "wasm32"))]
    s.windows.handles.remove(&closing_key);
    if s.windows.quitting || s.windows.count() <= 1 || !s.windows.contains(&closing_key) {
        return;
    }
    // Drop an unconfirmed print-orientation prompt owned by the closing window.
    #[cfg(feature = "printing")]
    if s.print.window.as_deref() == Some(closing_key.as_str()) {
        s.print.choice = None;
        s.print.batch_choice = None;
    }
    // Release the closing window's tabs, render caches, media, 3D scenes, and untitled files.
    let _ = select(s, &closing_key);
    s.release_window_tabs();
    s.windows.current_wanted.clear();
    if closing_key == PRIMARY_KEY {
        s.windows.primary_retired = true;
    }
    s.windows.order.retain(|k| *k != closing_key);
    let survivor = if s.windows.focused != closing_key && s.windows.contains(&s.windows.focused) {
        s.windows.focused.clone()
    } else {
        s.windows.order[0].clone()
    };
    if s.windows.focused == closing_key {
        s.windows.focused = survivor.clone();
    }
    if let Some(mut next) = s.windows.parked.remove(&survivor) {
        next.swap(s);
        s.windows.current = survivor;
        // `next` now holds the closed window's emptied `WindowState`; drop it.
        drop(next);
    }
    // Re-publish the surviving windows' wanted tile jobs without the closed window's.
    let cur_wanted = s.windows.current_wanted.clone();
    let combined = combined_wanted(&mut s.windows, cur_wanted);
    s.renderer.want(combined);
    s.mark_dirty();
    crate::menu::refresh();
}

/// Spawn any extra windows queued from a restored session and drain any deferred focus request.
/// Returns `true` if visible state changed.
pub fn flush_pending(s: &mut App, tx: &mut Tx) -> bool {
    #[allow(unused_mut)]
    let mut changed = false;
    #[cfg(not(target_arch = "wasm32"))]
    if !s.windows.pending_restore.is_empty() {
        let pending = std::mem::take(&mut s.windows.pending_restore);
        for saved in pending {
            if spawn_restored(s, saved, tx).is_some() {
                changed = true;
            }
        }
        let state_dir = s.dirs.as_ref().map(|d| d.state().to_path_buf());
        session::clear_restored_locations(state_dir.as_deref());
        if changed {
            crate::menu::refresh();
        }
    }
    if let Some(key) = s.windows.pending_focus.take()
        && s.windows.contains(&key)
    {
        focus(s, &key, tx);
    }
    changed
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_restored(s: &mut App, saved: SavedWindowSession, tx: &mut Tx) -> Option<String> {
    let placement = saved.window.filter(SavedWindow::valid);
    let key = insert_fresh(s, placement);
    let mut initial_title = brand::NAME.to_string();
    let mut has_tabs = false;
    with_window(s, &key, |s| {
        apply_saved_window(s, &saved);
        has_tabs = !s.tabs.is_empty();
        initial_title = window_title(&s.tabs, s.active);
        s.title = initial_title.clone();
    });
    // Skip restoring an extra window whose saved files were all deleted on disk.
    if !saved.tabs.is_empty() && !has_tabs {
        let _ = remove_parked(s, &key);
        return None;
    }
    let spec = peer_spec(&key, &initial_title, placement, s.headless).open_inactive();
    let handle = tx.open_shared_window(spec);
    if handle.is_closed() {
        tracing::warn!("failed to restore window {key}: {:?}", handle.failure());
        let _ = remove_parked(s, &key);
        return None;
    }
    s.windows.handles.insert(key.clone(), handle);
    Some(key)
}

/// Populate the currently resident (empty) window from a `SavedWindowSession`.
#[cfg(not(target_arch = "wasm32"))]
fn apply_saved_window(s: &mut App, saved: &SavedWindowSession) {
    s.sidebar = saved.sidebar;
    s.sidebar_w = saved.sidebar_w.map_or(crate::chrome::SIDEBAR_W, crate::chrome::clamp_sidebar_w);
    crate::edit::restore_panel(s, &saved.sidebar_panel);
    s.tab_groups = saved.tab_groups.clone();
    s.window = saved.window.filter(SavedWindow::valid);
    let state_dir = s.dirs.as_ref().map(|d| d.state().to_path_buf());
    for t in &saved.tabs {
        let (path, _scope) = crate::files::resolve_scope(&t.path);
        if !path.exists() {
            continue;
        }
        let group = t.group.filter(|g| s.tab_groups.iter().any(|x| x.id == *g));
        let id = s.next_id;
        s.next_id += 1;
        let theme = s.default_page_theme();
        let mut tab = Tab::new_themed(id, path.clone(), theme);
        tab.group = group;
        tab.view.fit = Fit::parse(&t.fit);
        tab.view.restore = Some(t.restore());
        if let Some(r) = &t.second {
            let mut v = crate::tab::new_view(tab.view.page_theme);
            (v.fit, v.restore) = (Fit::parse(&r.fit), Some(r.restore()));
            tab.second = Some(v);
        }
        let restored = state_dir.as_deref().and_then(|d| session::take_restored_locations(d, &t.path));
        let (first_loc, restored_second) = restored.unwrap_or((None, None));
        tab.book.restore_location = t.location.clone().or(first_loc);
        tab.book.restore_second = t.second.as_ref().and_then(|r| r.location.clone()).or(restored_second);
        s.tabs.push(tab);
    }
    s.prune_tab_groups();
    s.active = saved.active.min(s.tabs.len().saturating_sub(1));
    if let Some(sp) = saved.split.as_ref().filter(|_| s.tabs.len() == saved.tabs.len()) {
        let ids = sp.tabs.map(|i| s.tabs.get(i).map(|t| t.id));
        if let [Some(a), Some(b)] = ids {
            crate::split::restore(s, sp, [a, b]);
        }
    }
    let mut order: Vec<(u64, PathBuf)> = s.tabs.iter().map(|t| (t.id, t.path.clone())).collect();
    if !order.is_empty() {
        order.swap(0, s.active);
    }
    for (id, path) in order {
        s.start_open(id, path);
    }
}

/// Snapshot a single window's session fields without mutating `App`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn snapshot_window(
    s: &App,
    tabs: &[Tab],
    active: usize,
    sidebar: bool,
    sidebar_panel: &str,
    sidebar_w: f32,
    tab_groups: &[TabGroup],
    split: Option<&crate::split::Split>,
    window: Option<SavedWindow>,
    viewport: [f32; 2],
    reopen: bool,
) -> SavedWindowSession {
    let kept = || tabs.iter().filter(move |t| reopen && !t.edit.untitled && !t.start);
    let saved_active = tabs.iter().take(active).filter(|t| reopen && !t.edit.untitled && !t.start).count();
    let saved_tabs: Vec<session::SavedTab> = kept()
        .map(|t| {
            let doc = t.doc.as_ref();
            let mut saved = session::SavedTab {
                group: t.group,
                second: t.second.as_ref().map(|v| Box::new(s.camera_in(v, &t.path, doc, viewport))),
                ..s.camera_in(&t.view, &t.path, doc, viewport)
            };
            if let Some((page, offset)) = crate::reading::kept_place(t) {
                (saved.page, saved.page_offset) = (page, offset);
            }
            saved
        })
        .collect();
    let clamped_w = crate::chrome::clamp_sidebar_w(sidebar_w);
    let saved_w = ((clamped_w - crate::chrome::SIDEBAR_W).abs() > f32::EPSILON).then_some(clamped_w);
    SavedWindowSession {
        active: saved_active,
        sidebar,
        sidebar_panel: sidebar_panel.into(),
        sidebar_w: saved_w,
        tabs: saved_tabs,
        split: crate::split::saved_of(split, |id| kept().position(|t| t.id == id)),
        tab_groups: tab_groups.to_vec(),
        window: window.filter(SavedWindow::valid),
    }
}

/// Snapshot all live windows in deterministic creation order (`order`), returning `(first, rest)`.
pub(crate) fn snapshot_all(s: &App, reopen: bool) -> (SavedWindowSession, Vec<SavedWindowSession>) {
    let mut all: Vec<SavedWindowSession> = s
        .windows
        .order
        .iter()
        .filter_map(|key| {
            if *key == s.windows.current {
                Some(snapshot_window(
                    s,
                    &s.tabs,
                    s.active,
                    s.sidebar,
                    s.edit.preferred_panel.as_pref_str(),
                    s.sidebar_w,
                    &s.tab_groups,
                    s.split.as_ref(),
                    s.window,
                    s.viewport,
                    reopen,
                ))
            } else {
                let w = s.windows.parked.get(key)?;
                Some(snapshot_window(
                    s,
                    &w.tabs,
                    w.active,
                    w.sidebar,
                    w.edit.preferred_panel.as_pref_str(),
                    w.sidebar_w,
                    &w.tab_groups,
                    w.split.as_ref(),
                    w.window,
                    w.viewport,
                    reopen,
                ))
            }
        })
        .collect();
    // Preserve restored secondary windows if the app quits before the first poll spawns them.
    if reopen && !s.windows.pending_restore.is_empty() {
        all.extend(s.windows.pending_restore.iter().cloned());
    }
    let mut first = if all.is_empty() { SavedWindowSession::default() } else { all.remove(0) };
    // Don't persist extra windows when `reopen` is off, and skip empty extra windows (no saved
    // document tabs). If the first window was empty while a later window has documents, promote
    // the first non-empty window so restart doesn't open a stray blank window.
    let mut rest: Vec<SavedWindowSession> = if reopen { all.into_iter().filter(|w| !w.tabs.is_empty()).collect() } else { Vec::new() };
    if reopen && first.tabs.is_empty() && !rest.is_empty() {
        first = rest.remove(0);
    }
    (first, rest)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use reader_core::Document;
    use reader_ops::edit::Op;
    use std::sync::Arc;

    const SIZE: (f32, f32) = (1180.0, 860.0);
    const FRAME: f64 = 1.0 / 60.0;

    fn pdf(n: usize, tag: &str) -> Vec<u8> {
        let content = format!("BT /F1 12 Tf 20 200 Td ({tag}) Tj ET");
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {n} >>", (0..n).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ")),
        ];
        let font_id = n + 3;
        let stream_id = n + 4;
        objs.extend((0..n).map(|_| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Resources << /Font << /F1 {font_id} 0 R >> >> /Contents {stream_id} 0 R >>")));
        objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out.extend_from_slice(format!("{} 0 obj {o} endobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).as_bytes());
        for off in at {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn runtime() -> rune::Runtime<App> {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app(SIZE).headless_runtime(SIZE, rune::Env::new(false, 1.0));
        rt.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            s.recent.clear();
            s.recents = Default::default();
            s.windows.pending_restore.clear();
        });
        rt.frame(0.0);
        rt
    }

    fn push_doc(s: &mut App, name: &str, pages: usize) -> u64 {
        let doc = Document::from_bytes(pdf(pages, name), None).expect("open pdf");
        let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
        let id = s.next_id;
        s.next_id += 1;
        let mut tab = Tab::new(id, PathBuf::from(format!("/tmp/{name}")));
        tab.doc = Some(doc);
        let vp = if s.viewport[0] > 0.0 { s.viewport } else { [800.0, 600.0] };
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, vp, 1.0);
        tab.view.placed = true;
        tab.view.viewport = vp;
        tab.view.apply_scroll(vp, 1.0);
        s.tabs.push(tab);
        s.active = s.tabs.len() - 1;
        id
    }

    fn settle_win(rt: &mut rune::Runtime<App>) {
        rt.invalidate();
        for _ in 0..3 {
            rt.frame(FRAME);
            rt.settle_all();
        }
        rt.frame(FRAME);
    }

    fn assert_a11y(label: &str, rt: &rune::Runtime<App>) {
        let issues = rt.a11y_audit();
        assert!(issues.is_empty(), "{label}: a11y_audit defects: {issues:?}");
    }

    fn assert_invariant(s: &App) {
        let uniq: HashSet<&String> = s.windows.order.iter().collect();
        assert_eq!(uniq.len(), s.windows.order.len(), "duplicate window key in order");
        assert_eq!(s.windows.order.len(), 1 + s.windows.parked.len(), "order/parked mismatch");
        assert!(s.windows.contains(&s.windows.current), "current not in order");
        assert!(!s.windows.parked.contains_key(&s.windows.current), "current is parked");
        assert!(s.windows.contains(&s.windows.focused), "focused not in order");
    }

    #[test]
    fn peer_lifecycle_transfer_dirty_close_and_a11y() {
        let dir = std::env::temp_dir().join(format!("reader-mw-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a_path = dir.join("alpha.pdf");
        let b_path = dir.join("beta.pdf");
        let c_path = dir.join("gamma.pdf");
        std::fs::write(&a_path, pdf(3, "alpha")).unwrap();
        std::fs::write(&b_path, pdf(3, "beta")).unwrap();
        std::fs::write(&c_path, pdf(2, "gamma")).unwrap();

        let mut rt = runtime();
        let mut b_id = 0;
        rt.update(|s, _| {
            s.open_path(a_path.clone());
            s.open_path(b_path.clone());
            b_id = s.tab().unwrap().id;
            crate::edit::editor_at(s, s.active).expect("editor");
            s.tab_mut().unwrap().edit.editor.as_mut().unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
            s.tab_mut().unwrap().view.scroll[1] = 420.0;
        });
        settle_win(&mut rt);

        // Move dirty tab B into a new peer window; dirty state, undo history, and scroll stay intact.
        let mut peer_key = None;
        rt.update(|s, tx| {
            peer_key = move_tab_to_new_window(s, b_id, tx);
        });
        let peer_key = peer_key.expect("peer window opened");
        assert_invariant(&rt.state);
        assert_eq!(rt.state.tabs.len(), 1);
        assert_eq!(rt.state.tabs[0].title, "alpha.pdf");
        assert!(!rt.state.tabs[0].edit.dirty());

        rt.with_window(&peer_key, |w| {
            settle_win(w);
            assert_a11y("peer window", w);
            w.update(|s, tx| {
                assert_eq!(s.windows.current, peer_key);
                assert_eq!(s.tabs.len(), 1);
                assert_eq!(s.tabs[0].id, b_id);
                assert!(s.tabs[0].edit.dirty());
                assert!(crate::edit::can_undo(s));
                // Focused-window command only toggles peer's sidebar, not primary's.
                crate::commands::by_id("toggle-sidebar").unwrap().run(s, tx);
                assert!(s.sidebar);
                // Open move & switch pickers and verify a11y.
                open_move_picker(s, tx);
            });
            settle_win(w);
            assert_a11y("move-tab-to-window picker", w);
            w.update(|s, tx| {
                crate::own_menu::close(s);
                open_switch_picker(s, tx);
            });
            settle_win(w);
            assert_a11y("switch-window picker", w);
            w.update(|s, _| crate::own_menu::close(s));
        }).expect("peer window exists");
        assert!(!rt.state.sidebar, "primary sidebar must stay untouched");

        // Opening an already-open file from primary focuses the peer instead of duplicating it.
        rt.update(|s, _| {
            s.open_path(b_path.clone());
            assert_eq!(s.tabs.len(), 1);
            assert_eq!(s.windows.pending_focus.as_deref(), Some(peer_key.as_str()));
        });
        // OS file-open routes a new file to the focused peer window.
        rt.update(|s, tx| {
            let focused = open_paths_in_focused(s, std::slice::from_ref(&c_path), tx);
            assert_eq!(focused, peer_key);
        });
        rt.with_window(&peer_key, |w| {
            w.update(|s, _| {
                assert_eq!(s.tabs.len(), 2);
                assert_eq!(s.tabs[1].title, "gamma.pdf");
            });
        }).unwrap();

        // Session snapshot is identical regardless of which window triggers it.
        let sess_from_main = rt.state.session();
        let sess_from_peer = rt.with_window(&peer_key, |w| {
            let mut out = None;
            w.update(|s, _| out = Some(s.session()));
            out.unwrap()
        }).unwrap();
        assert_eq!(sess_from_main, sess_from_peer);
        assert_eq!(sess_from_main.tabs.len(), 1);
        assert_eq!(sess_from_main.windows.len(), 1);
        assert_eq!(sess_from_main.windows[0].tabs.len(), 2);
        assert!(sess_from_main.windows[0].sidebar);

        // Dirty-close guard defers closing the peer without disturbing primary.
        assert!(!rt.request_close_window(&peer_key));
        assert!(rt.state.edit.closing.is_none());
        rt.with_window(&peer_key, |w| {
            w.update(|s, tx| {
                assert_eq!(s.edit.closing, Some(crate::edit::Closing::Window));
                crate::edit::settle(s, None, tx);
                assert!(s.edit.closing.is_none());
            });
        }).unwrap();

        // Closing clean primary retires it while keeping the peer alive and interactive.
        assert_eq!(rt.request_close(), rune::CloseResponse::Close);
        assert!(rt.window_closed() && !rt.quitted());
        assert_invariant(&rt.state);
        assert!(rt.state.windows.primary_retired);
        assert_eq!(rt.state.windows.order, vec![peer_key.clone()]);

        // Undo still works on the transferred dirty tab after primary closed.
        rt.with_window(&peer_key, |w| {
            w.update(|s, tx| {
                let i = s.tabs.iter().position(|t| t.id == b_id).unwrap();
                s.activate(i);
                crate::commands::by_id("undo").unwrap().run(s, tx);
                assert!(!s.tabs[i].edit.dirty());
            });
        }).unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cross_window_drop_hit_test_and_open_failed_rescue() {
        let mut rt = runtime();
        let mut peer_key = None;
        let mut second_id = 0;
        rt.update(|s, tx| {
            push_doc(s, "one.pdf", 1);
            second_id = push_doc(s, "two.pdf", 1);
            s.window = Some(SavedWindow { position: (0, 0), size: (800, 600), scale: 1.0, maximized: false });
            peer_key = new_window(s, tx);
            let k = peer_key.clone().unwrap();
            with_window(s, &k, |s| {
                s.window = Some(SavedWindow { position: (900, 100), size: (800, 600), scale: 1.0, maximized: false });
            });
            assert_eq!(window_at_drop(s, [950.0, 115.0]).as_deref(), Some(k.as_str()));
            assert_eq!(window_at_drop(s, [950.0, 400.0]), None);
            with_window(s, &k, |s| s.windows.current_minimized = true);
            assert_eq!(window_at_drop(s, [950.0, 115.0]), None, "minimized window must not catch drops");
            with_window(s, &k, |s| s.windows.current_minimized = false);
            // Tear-out over peer's tab strip moves tab into peer.
            tear_out_tab(s, &second_id.to_string(), Some([950.0, 115.0]), tx);
        });
        let peer_key = peer_key.unwrap();
        assert_eq!(rt.state.tabs.len(), 1);
        rt.with_window(&peer_key, |w| {
            w.update(|s, tx| {
                assert_eq!(s.tabs.len(), 1);
                assert_eq!(s.tabs[0].id, second_id);
                // Simulate native creation failure: tab is rescued back to surviving window.
                on_open_failed(s, "test failure", tx);
                assert!(s.tabs.is_empty());
            });
        }).unwrap();
        assert_eq!(rt.state.tabs.len(), 2);
        assert!(rt.state.tabs.iter().any(|t| t.id == second_id));
    }

    #[test]
    fn quit_cancel_in_second_window_keeps_first_window_dirty() {
        let mut rt = runtime();
        let mut peer_key = None;
        rt.update(|s, tx| {
            push_doc(s, "a.pdf", 1);
            crate::edit::editor_at(s, 0).unwrap();
            s.tabs[0].edit.editor.as_mut().unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
            peer_key = new_window(s, tx);
            let k = peer_key.clone().unwrap();
            with_window(s, &k, |s| {
                push_doc(s, "b.pdf", 1);
                crate::edit::editor_at(s, 0).unwrap();
                s.tabs[0].edit.editor.as_mut().unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
            });
            // Request quit from primary: defers on primary's dirty tab.
            assert_eq!(crate::edit::on_quit_request(s, tx), rune::QuitResponse::Defer);
            assert_eq!(s.edit.closing, Some(crate::edit::Closing::Quit));
            // Choose "Don't Save" on primary: must advance to peer, NOT quit yet.
            crate::edit::settle(s, Some(false), tx);
            assert!(!s.windows.quitting);
        });
        let peer_key = peer_key.unwrap();
        rt.with_window(&peer_key, |w| {
            w.update(|s, tx| {
                assert_eq!(s.edit.closing, Some(crate::edit::Closing::Quit));
                // Cancel in peer: clears pending discards across ALL windows.
                crate::edit::settle(s, None, tx);
                assert!(s.edit.closing.is_none());
                assert!(s.tabs[0].edit.dirty());
            });
        }).unwrap();
        assert!(rt.state.edit.discarding.is_empty());
        assert!(rt.state.tabs[0].edit.dirty());
        assert!(!rt.state.windows.quitting);
    }
}
