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
use reader_core::tabs::{TabGroup, TabLayout};
use reader_core::{TileJob, TileKey};
use reader_i18n::t;
use rune::time::Instant;
use rune::{Cx, El, TextEdit, Tx};
use rune_kit::Kit;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

/// The primary window's key (matches Rune's default). Peer windows use monotonic `win-2`, `win-3`,
/// … keys and never reuse a closed window's key.
pub const PRIMARY_KEY: &str = "main";

/// Cascade offset (logical points) when opening a new window from a placed window.
#[cfg(not(target_arch = "wasm32"))]
const CASCADE_PT: f64 = 28.0;

/// Extra cross-axis slack (logical points) when matching a dragged tab against a peer window's
/// horizontal tab strip or vertical tab rail.
#[cfg(not(target_arch = "wasm32"))]
const DROP_STRIP_SLACK: f32 = 16.0;

/// Distance (logical points) a pointer must travel outside the source strip in either axis before
/// the transfer recognizer claims a tab drag (handles straight-line drags into an adjacent window
/// where Rune's cross-axis-only `TearOutSpec` never triggers).
#[cfg(not(target_arch = "wasm32"))]
const ARENA_DETACH_CROSS: f32 = 24.0;
#[cfg(not(target_arch = "wasm32"))]
const ARENA_DETACH_ALONG: f32 = 16.0;

/// Minimum distance (logical points) outside the source window's content bounds required to tear a
/// tab off into a brand-new window (prevents accidental window creation from short drags onto the
/// source window's own document interior or toolbar).
#[cfg(not(target_arch = "wasm32"))]
const TEAR_OFF_OUTSIDE_PT: f32 = 8.0;

/// Measured window-local geometry of one window's tab strip / rail (in view logical points).
/// Tab and group rects are frozen while an incoming cross-window preview is open on this window so
/// the opened insertion gap never causes slot-boundary oscillation under a stationary pointer.
/// Map of tab or group IDs to measured window-local `[x, y, w, h]` rects.
pub type RectMap = HashMap<u64, [f32; 4]>;

#[derive(Clone, Debug, Default)]
pub struct StripGeom {
    pub titlebar: Option<[f32; 4]>,
    pub strip: Option<[f32; 4]>,
    pub vertical: bool,
    pub new_tab: Option<[f32; 4]>,
    pub tabs: HashMap<u64, [f32; 4]>,
    pub closes: HashMap<u64, [f32; 4]>,
    pub groups: HashMap<u64, [f32; 4]>,
    /// Frozen snapshot of `tabs` and `groups` taken when an incoming cross-window preview begins,
    /// so `resolve_peer_slot` never oscillates as the gap opens while `tabs`/`groups` still absorb
    /// every `on_layout_tx` report (Rune does not re-fire `on_layout_tx` when a dropped tab stays
    /// at the exact rect the gap already pushed its neighbours to).
    pub resting: Option<(RectMap, RectMap)>,
    /// Tab and grab offset captured on `Down` by `TabExitRecognizer`, stored here rather than in a
    /// per-build closure `Rc` so a view rebuild between `Down` and `Began` (such as pressing an
    /// inactive tab to select it) never loses the picked tab.
    pub picked: Option<(u64, [f32; 2])>,
}

impl StripGeom {
    pub fn prune(&mut self, tabs: &[Tab], groups: &[TabGroup]) {
        let visible = |id: &u64| {
            tabs.iter().any(|t| {
                t.id == *id
                    && !t.group.is_some_and(|gid| groups.iter().any(|g| g.id == gid && g.collapsed))
            })
        };
        self.tabs.retain(|id, _| visible(id));
        self.closes.retain(|id, _| visible(id));
        self.groups.retain(|id, _| groups.iter().any(|g| g.id == *id));
        if let Some((rt, rg)) = &mut self.resting {
            rt.retain(|id, _| tabs.iter().any(|t| t.id == *id));
            rg.retain(|id, _| groups.iter().any(|g| g.id == *id));
        }
    }

    pub fn freeze_resting(&mut self) {
        if self.resting.is_none() {
            self.resting = Some((self.tabs.clone(), self.groups.clone()));
        }
    }

    pub fn thaw_resting(&mut self) {
        self.resting = None;
    }

    pub fn clear_for_orientation(&mut self, vertical: bool) {
        if self.vertical != vertical {
            self.vertical = vertical;
            self.strip = None;
            self.new_tab = None;
            self.tabs.clear();
            self.closes.clear();
            self.groups.clear();
            self.resting = None;
        }
    }
}

/// Resolved drop target for a live cross-window tab drag.
#[derive(Clone, Debug, PartialEq)]
pub enum DropTarget {
    /// Open in Split View on side `0` (leading) or `1` (trailing) of the source window.
    Split(usize),
    /// Insert into a peer window's horizontal strip or vertical rail at `slot` (with optional
    /// destination group membership when landing inside an expanded group or on a group header).
    Peer {
        key: String,
        slot: usize,
        group: Option<u64>,
        /// Pointer position in the destination window's view-local logical points.
        local: [f32; 2],
        vertical: bool,
    },
    /// Tear off into a brand-new peer window placed near the drop cursor.
    NewWindow,
}

/// Active cross-window tab drag transaction owned by `Windows`. The source tab stays in place
/// until release; hover updates only presentation (peer incoming gap, ghost pill, split tint).
#[derive(Clone, Debug, PartialEq)]
pub struct TabTransfer {
    pub source: String,
    pub tab_id: u64,
    pub title: String,
    pub dirty: bool,
    /// Pointer offset inside the dragged tab pill when pressed (logical points).
    pub grab: [f32; 2],
    /// Latest pointer position in the source window's view-local logical points.
    pub source_pt: [f32; 2],
    /// True once the root `GestureArena` recognizer claimed this drag (so legacy cancelled `Up`
    /// callbacks from `TabStrip` / `rail` / `rename_title_trigger` do not clear it).
    pub arena_owned: bool,
    /// True when initiated by `TabStrip::on_tear_move` (before the arena takes over), so `poll`
    /// can clear it if Rune's `escape_drag` / capture-loss cancels `TabStrip` without firing
    /// `on_tear_move(torn: false)` or `on_tear_out`.
    pub from_tab_strip: bool,
    /// Currently resolved drop intent.
    pub target: Option<DropTarget>,
}

/// Snapshot of where a torn-off tab came from so an immediate or async window-creation failure
/// restores it to its original window, index, and group.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
struct TransferOrigin {
    source_key: String,
    index: usize,
    group: Option<u64>,
    prev_active_id: Option<u64>,
}

/// Per-window fields of `App`, swapped in and out by `WindowState::swap`.
/// Boxed inside `Windows::parked` so `App` stays small on the stack (Windows' 1 MB main thread).
pub struct WindowState {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub tab_layout: TabLayout,
    pub tab_groups: Vec<TabGroup>,
    pub tiles: HashMap<TileKey, Shown>,
    pub staged: HashMap<TileKey, Shown>,
    pub viewport: [f32; 2],
    pub scale: f32,
    pub text_scale: f32,
    pub observed_text_scale: Cell<f32>,
    pub reduced_motion: Cell<bool>,
    pub a11y_active: Cell<bool>,
    pub hover_none: Cell<bool>,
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
    pub finger: Option<crate::viewer::Finger>,
    pub finger_hold: Option<(u64, Option<usize>, Option<usize>)>,
    pub finger_click_offset: u32,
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
    pub live_placement: Option<rune::WindowPlacement>,
    pub strip_geom: Rc<RefCell<StripGeom>>,
    pub incoming_active: bool,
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
            tab_layout: s.tab_layout,
            tab_groups: Vec::new(),
            tiles: HashMap::new(),
            staged: HashMap::new(),
            viewport: [0.0, 0.0],
            scale: s.scale,
            text_scale: s.text_scale,
            observed_text_scale: Cell::new(s.text_scale),
            reduced_motion: Cell::new(s.reduced_motion.get()),
            a11y_active: Cell::new(s.a11y_active.get()),
            hover_none: Cell::new(s.hover_none.get()),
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
            finger: None,
            finger_hold: None,
            finger_click_offset: 0,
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
            live_placement: None,
            strip_geom: Rc::new(RefCell::new(StripGeom { vertical: s.tab_layout.vertical, ..Default::default() })),
            incoming_active: false,
        })
    }

    /// Exchange every per-window field between `self` and `s`. Cannot panic.
    fn swap(&mut self, s: &mut App) {
        use std::mem::swap;
        swap(&mut self.tabs, &mut s.tabs);
        swap(&mut self.active, &mut s.active);
        swap(&mut self.tab_layout, &mut s.tab_layout);
        swap(&mut self.tab_groups, &mut s.tab_groups);
        swap(&mut self.tiles, &mut s.tiles);
        swap(&mut self.staged, &mut s.staged);
        swap(&mut self.viewport, &mut s.viewport);
        swap(&mut self.scale, &mut s.scale);
        swap(&mut self.text_scale, &mut s.text_scale);
        swap(&mut self.observed_text_scale, &mut s.observed_text_scale);
        swap(&mut self.reduced_motion, &mut s.reduced_motion);
        swap(&mut self.a11y_active, &mut s.a11y_active);
        swap(&mut self.hover_none, &mut s.hover_none);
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
        swap(&mut self.finger, &mut s.finger);
        swap(&mut self.finger_hold, &mut s.finger_hold);
        swap(&mut self.finger_click_offset, &mut s.finger_click_offset);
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
        swap(&mut self.live_placement, &mut s.windows.current_live_placement);
        swap(&mut self.strip_geom, &mut s.windows.current_strip_geom);
        swap(&mut self.incoming_active, &mut s.windows.current_incoming_active);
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
    /// Most recent live `WindowPlacement` reported by Rune for the resident window (includes
    /// `content_position`, `content_size`, `work_area`, and maximized/fullscreen state).
    pub current_live_placement: Option<rune::WindowPlacement>,
    /// Measured resting tab strip / rail geometry of the resident window.
    pub current_strip_geom: Rc<RefCell<StripGeom>>,
    /// True while a tab dragged from another window is opening an incoming gap in the resident
    /// window (freezes resting tab/group rects so the gap cannot oscillate).
    pub current_incoming_active: bool,
    /// Active cross-window tab transfer drag, if any.
    pub transfer: Option<TabTransfer>,
    /// Where a newly spawned tear-off window's tab came from, for rollback on `on_open_failed`.
    #[cfg(not(target_arch = "wasm32"))]
    pending_origins: HashMap<String, TransferOrigin>,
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
            current_live_placement: None,
            current_strip_geom: Rc::new(RefCell::new(StripGeom::default())),
            current_incoming_active: false,
            transfer: None,
            #[cfg(not(target_arch = "wasm32"))]
            pending_origins: HashMap::new(),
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

    /// Whether a cross-window tab transfer drag is currently active.
    pub fn has_transfer(&self) -> bool {
        self.transfer.is_some()
    }

    /// Whether `tab_id` is currently being dragged out of the resident window.
    pub fn is_transfer_source_tab(&self, tab_id: u64) -> bool {
        self.transfer.as_ref().is_some_and(|t| t.source == self.current && t.tab_id == tab_id)
    }

    pub fn record_titlebar_rect(&self, rect: [f32; 4]) {
        if rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            self.current_strip_geom.borrow_mut().titlebar = Some(rect);
        }
    }

    pub fn record_strip_rect(&self, rect: [f32; 4], vertical: bool) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        let mut g = self.current_strip_geom.borrow_mut();
        g.clear_for_orientation(vertical);
        g.strip = Some(rect);
    }

    pub fn record_new_tab_rect(&self, rect: [f32; 4]) {
        if rect.iter().all(|v| v.is_finite()) && rect[2] > 0.0 && rect[3] > 0.0 {
            self.current_strip_geom.borrow_mut().new_tab = Some(rect);
        }
    }

    pub fn record_tab_rect(&self, id: u64, rect: [f32; 4]) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        self.current_strip_geom.borrow_mut().tabs.insert(id, rect);
    }

    pub fn record_close_rect(&self, id: u64, rect: [f32; 4]) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        self.current_strip_geom.borrow_mut().closes.insert(id, rect);
    }

    pub fn clear_close_rect(&self, id: u64) {
        self.current_strip_geom.borrow_mut().closes.remove(&id);
    }

    pub fn note_opened(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.pending_origins.remove(&self.current);
    }

    pub fn record_group_rect(&self, id: u64, rect: [f32; 4]) {
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
            return;
        }
        self.current_strip_geom.borrow_mut().groups.insert(id, rect);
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
    windows.current_wanted = jobs.clone();
    if windows.parked.is_empty() {
        return jobs;
    }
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
        spec = spec.window_placement(p.placement()).offscreen_placement(rune::OffscreenPlacement::ClampToNearest);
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

/// Estimate the initial viewer viewport of a newly opened peer window of logical size `(w, h)`
/// before its first layout, matching `boot::viewport_guess` so frame 1 renders ready tiles/scenes
/// without a layout jump or blank frame.
#[cfg(not(target_arch = "wasm32"))]
fn seed_viewport(s: &mut App, placement: Option<SavedWindow>) {
    let k = crate::app::sanitize_text_scale(s.text_scale);
    let (rw, rh) = placement.filter(SavedWindow::valid).map_or(crate::WINDOW, |p| p.size_points());
    let (w, h) = (rw / k, rh / k);
    let bw = (w - crate::rail::reserved(s.tab_layout, w)).max(0.0);
    let side = s.sidebar.then(|| crate::chrome::sidebar_w_in(s.sidebar_w, bw, 0.0));
    let vp = crate::chrome::viewport_in_with((bw, h), side, false, s.large_icons, s.text_scale);
    if vp[0] > 0.0 && vp[1] > 0.0 {
        s.viewport = vp;
        s.canvas = vp;
    }
}

/// Extract `tab_id` from the resident window without closing its document, caches, file watcher,
/// recovery journal, dirty state, undo/redo history, or scroll/page/zoom view.
/// Returns `(tab, origin)` so a failed window open can restore it cleanly.
#[cfg(not(target_arch = "wasm32"))]
fn detach_tab(s: &mut App, tab_id: u64) -> Option<(Tab, TransferOrigin)> {
    let i = s.tabs.iter().position(|t| t.id == tab_id)?;
    if !crate::edit::commit_typing(s) || !crate::edit::can_detach_tab(s, tab_id) {
        return None;
    }
    // Re-resolve in case committing typing changed indices (it shouldn't, but stay safe).
    let i = s.tabs.iter().position(|t| t.id == tab_id).unwrap_or(i);
    if i >= s.tabs.len() {
        return None;
    }
    let prev_active_id = s.tabs.get(s.active).map(|t| t.id);
    let orig_group = s.tabs[i].group;
    s.stop_key_scroll();
    s.clear_finger();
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
    s.tab_drag.cancel();
    s.tab_drag.width_lock = None;
    crate::edit::bookmarks::clear_selection(s);
    crate::edit::sync_panel(s);
    crate::search_sidebar::sync_input(s);
    s.prune_tab_groups();
    s.windows.current_strip_geom.borrow_mut().prune(&s.tabs, &s.tab_groups);
    s.reveal_tab = true;
    tiles::sync(s);
    let surviving_group = orig_group.filter(|g| s.tab_groups.iter().any(|x| x.id == *g));
    let origin = TransferOrigin {
        source_key: s.windows.current.clone(),
        index: i,
        group: surviving_group,
        prev_active_id,
    };
    Some((tab, origin))
}

/// Resolve the destination group for inserting at `slot` in `tabs` so group runs always remain
/// contiguous: dropping strictly inside an expanded group adopts it; dropping at a boundary stays
/// ungrouped unless `explicit` names a valid destination group (e.g. dropped on a group header).
#[cfg(not(target_arch = "wasm32"))]
fn group_for_insert(tabs: &[Tab], groups: &[TabGroup], slot: usize, explicit: Option<u64>) -> (usize, Option<u64>) {
    let slot = slot.min(tabs.len());
    if let Some(gid) = explicit.filter(|g| groups.iter().any(|x| x.id == *g)) {
        // If `slot` is already adjacent to or inside `gid`, keep it; otherwise append to `gid`.
        let prev_in = slot > 0 && tabs[slot - 1].group == Some(gid);
        let next_in = slot < tabs.len() && tabs[slot].group == Some(gid);
        if prev_in || next_in {
            return (slot, Some(gid));
        }
        if let Some(last) = tabs.iter().rposition(|t| t.group == Some(gid)) {
            return (last + 1, Some(gid));
        }
        return (slot, Some(gid));
    }
    if slot > 0 && slot < tabs.len() {
        let left = tabs[slot - 1].group;
        let right = tabs[slot].group;
        if let (Some(lg), Some(rg)) = (left, right)
            && lg == rg
        {
            let collapsed = groups.iter().any(|g| g.id == lg && g.collapsed);
            if !collapsed {
                return (slot, Some(lg));
            }
            // Never split a collapsed group: snap just after its last member.
            let end = tabs.iter().rposition(|t| t.group == Some(lg)).map_or(slot, |j| j + 1);
            return (end, None);
        }
    }
    (slot, None)
}

/// Insert a detached `tab` into the resident window at `at` (`None` appends) and make it active,
/// preserving its document, dirty state, undo history, and camera while refitting to this window's
/// viewport, backing scale, and UI text scale.
#[cfg(not(target_arch = "wasm32"))]
fn attach_tab_at(s: &mut App, mut tab: Tab, at: Option<usize>, explicit_group: Option<u64>) {
    crate::settings::close(s);
    crate::link_preview::dismiss(s);
    s.stop_key_scroll();
    s.clear_finger();
    let was_split = crate::split::shown(s);
    let prev_id = s.tabs.get(s.active).map(|t| t.id);
    let vp = s.viewport;
    if !s.tabs.is_empty() {
        crate::edit::markup::leave_tab(s);
        if let Some(cur) = s.tabs.get_mut(s.active) {
            cur.view.clear_bar(vp);
            cur.view.stop_scroll_motion();
            if let Some(doc) = cur.doc.as_ref().map(|d| d.id()) {
                crate::media::hidden(&mut s.media, doc);
            }
        }
    }
    let idx = if s.tabs.len() == 1 && s.tabs[0].start && !tab.start {
        let kept_group = explicit_group.or(s.tabs[0].group).filter(|g| s.tab_groups.iter().any(|x| x.id == *g));
        tab.group = kept_group;
        s.tabs[0] = tab;
        s.prev_tab = None;
        0
    } else {
        let raw = at.unwrap_or(s.tabs.len()).min(s.tabs.len());
        let (pos, grp) = group_for_insert(&s.tabs, &s.tab_groups, raw, explicit_group);
        tab.group = grp;
        if let Some(gid) = grp
            && let Some(g) = s.tab_groups.iter_mut().find(|g| g.id == gid && g.collapsed)
        {
            g.collapsed = false;
        }
        s.tabs.insert(pos, tab);
        s.prev_tab = prev_id;
        pos
    };
    s.active = idx;
    if let Some(id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) {
        s.edit.thumbs.retain(|k, _| k.doc == id);
    } else {
        s.edit.thumbs.clear();
    }
    s.edit.fm.hover = None;
    s.search_open = false;
    s.goto_open = false;
    s.tab_drag.set_incoming(None);
    s.tab_drag.width_lock = None;
    s.windows.current_incoming_active = false;
    s.windows.current_strip_geom.borrow_mut().thaw_resting();
    s.rail.incoming_peek = false;
    s.reveal_tab = true;
    if was_split {
        crate::split::left(s);
    }
    s.prune_tab_groups();
    s.windows.current_strip_geom.borrow_mut().prune(&s.tabs, &s.tab_groups);
    crate::edit::bookmarks::clear_selection(s);
    crate::edit::sync_panel(s);
    crate::search_sidebar::sync_input(s);
    s.refit_transferred_tab(idx);
    tiles::let_go(s);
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
        let placement = cascaded_placement(s.window);
        move_tab_to_new_window_with(s, tab_id, placement, tx)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn move_tab_to_new_window_with(
    s: &mut App,
    tab_id: u64,
    placement: Option<SavedWindow>,
    tx: &mut Tx,
) -> Option<String> {
    if s.tabs.len() <= 1 {
        return None;
    }
    let (tab, origin) = detach_tab(s, tab_id)?;
    let key = insert_fresh(s, placement);
    let mut initial_title = brand::NAME.to_string();
    with_window(s, &key, |s| {
        if let Some(p) = placement.filter(SavedWindow::valid) {
            s.scale = p.scale as f32 * crate::app::sanitize_text_scale(s.text_scale);
        }
        seed_viewport(s, placement);
        attach_tab_at(s, tab, Some(0), None);
        initial_title = window_title(&s.tabs, s.active);
        s.title = initial_title.clone();
    });
    let spec = peer_spec(&key, &initial_title, placement, s.headless);
    let handle = tx.open_shared_window(spec);
    if handle.is_closed() {
        tracing::warn!("failed to open window {key} for moved tab: {:?}", handle.failure());
        if let Some(mut failed) = remove_parked(s, &key) {
            let fallback = s.windows.current.clone();
            for rescued in failed.tabs.drain(..) {
                restore_to_origin(s, rescued, &origin, &fallback);
            }
        }
        return None;
    }
    s.windows.pending_origins.insert(key.clone(), origin);
    s.windows.handles.insert(key.clone(), handle);
    s.windows.focused = key.clone();
    tx.focus_window(&key);
    s.mark_dirty();
    crate::menu::refresh();
    Some(key)
}

#[cfg(not(target_arch = "wasm32"))]
fn restore_to_origin(s: &mut App, tab: Tab, origin: &TransferOrigin, fallback: &str) {
    let dest = if s.windows.contains(&origin.source_key) {
        origin.source_key.clone()
    } else {
        fallback.to_string()
    };
    let same = dest == origin.source_key;
    with_window(s, &dest, |s| {
        let (at, grp) = if same { (Some(origin.index), origin.group) } else { (None, None) };
        attach_tab_at(s, tab, at, grp);
        if same
            && let Some(prev) = origin.prev_active_id
            && let Some(j) = s.tabs.iter().position(|t| t.id == prev)
        {
            s.active = j;
        }
    });
}

/// Move `tab_id` from the resident window into another live window `target_key` (appended).
/// If the source window is left with no tabs, it closes cleanly.
pub fn move_tab_to_window(s: &mut App, tab_id: u64, target_key: &str, tx: &mut Tx) -> bool {
    move_tab_to_window_at(s, tab_id, target_key, None, None, tx)
}

/// Move `tab_id` from the resident window into another live window `target_key` at exact `slot`
/// (`None` appends), optionally joining `group` in the destination window. If the source window is
/// left with no tabs, it closes cleanly.
pub fn move_tab_to_window_at(
    s: &mut App,
    tab_id: u64,
    target_key: &str,
    slot: Option<usize>,
    group: Option<u64>,
    tx: &mut Tx,
) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, tab_id, target_key, slot, group, tx);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if target_key == s.windows.current || !s.windows.contains(target_key) {
            return false;
        }
        let Some((tab, _origin)) = detach_tab(s, tab_id) else {
            return false;
        };
        let moved_id = tab.id;
        let emptied = s.tabs.is_empty();
        with_window(s, target_key, |s| {
            attach_tab_at(s, tab, slot, group);
        });
        let tab_key = format!("t-{moved_id}");
        tx.in_window(target_key.to_string(), move |tx| {
            tx.scroll_into_view_in("tabs-strip-scroll", tab_key);
        });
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

// ---- Cross-window coordinate mapping, drop-slot resolution, and transfer gesture ---------------

/// Effective live content origin (physical px), content size (physical px), backing scale, and
/// UI text-scale zoom for a window.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct WinFrame {
    content_pos: (f64, f64),
    content_size: (f64, f64),
    scale: f64,
    zoom: f64,
}

#[cfg(not(target_arch = "wasm32"))]
impl WinFrame {
    fn from_parts(live: Option<rune::WindowPlacement>, saved: Option<SavedWindow>, text_scale: f32) -> Option<Self> {
        let zoom = crate::app::sanitize_text_scale(text_scale) as f64;
        if let Some(p) = live
            && p.scale.is_finite()
            && p.scale > 0.0
            && p.content_size.0 > 0
            && p.content_size.1 > 0
        {
            return Some(Self {
                content_pos: (p.content_position.0 as f64, p.content_position.1 as f64),
                content_size: (p.content_size.0 as f64, p.content_size.1 as f64),
                scale: p.scale,
                zoom,
            });
        }
        let w = saved.filter(SavedWindow::valid)?;
        Some(Self {
            content_pos: (w.position.0 as f64, w.position.1 as f64),
            content_size: (w.size.0 as f64, w.size.1 as f64),
            scale: w.scale,
            zoom,
        })
    }

    /// Convert a view-local logical point to the platform's desktop space (logical points on
    /// macOS for mixed-DPI correctness; physical desktop pixels on Windows/X11).
    fn to_desktop(self, pt: [f32; 2]) -> (f64, f64) {
        if cfg!(target_os = "macos") {
            (
                self.content_pos.0 / self.scale + pt[0] as f64 * self.zoom,
                self.content_pos.1 / self.scale + pt[1] as f64 * self.zoom,
            )
        } else {
            (
                self.content_pos.0 + pt[0] as f64 * self.scale * self.zoom,
                self.content_pos.1 + pt[1] as f64 * self.scale * self.zoom,
            )
        }
    }

    /// Inverse of `to_desktop`: desktop coordinate to this window's view-local logical point.
    fn to_local(self, d: (f64, f64)) -> [f32; 2] {
        let (x, y) = if cfg!(target_os = "macos") {
            (
                (d.0 - self.content_pos.0 / self.scale) / self.zoom,
                (d.1 - self.content_pos.1 / self.scale) / self.zoom,
            )
        } else {
            (
                (d.0 - self.content_pos.0) / (self.scale * self.zoom),
                (d.1 - self.content_pos.1) / (self.scale * self.zoom),
            )
        };
        [x as f32, y as f32]
    }

    /// Content size in view-local logical points.
    fn view_size(self) -> [f32; 2] {
        [
            (self.content_size.0 / (self.scale * self.zoom)) as f32,
            (self.content_size.1 / (self.scale * self.zoom)) as f32,
        ]
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn rect_contains(r: [f32; 4], pt: [f32; 2]) -> bool {
    pt[0] >= r[0] && pt[0] <= r[0] + r[2] && pt[1] >= r[1] && pt[1] <= r[1] + r[3]
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn rect_expand(r: [f32; 4], dx: f32, dy: f32) -> [f32; 4] {
    [r[0] - dx, r[1] - dy, r[2] + 2.0 * dx, r[3] + 2.0 * dy]
}

/// Compute a new window's placement anchored under the drop cursor `src_pt` (minus `grab` and the
/// leading chrome inset), clamped to the usable work area of the display under the cursor.
#[cfg(not(target_arch = "wasm32"))]
fn cursor_placement(s: &App, src_pt: [f32; 2], grab: [f32; 2]) -> Option<SavedWindow> {
    if !src_pt[0].is_finite() || !src_pt[1].is_finite() {
        return cascaded_placement(s.window);
    }
    let src_frame = WinFrame::from_parts(s.windows.current_live_placement, s.window, s.text_scale)?;
    let (dx, dy) = src_frame.to_desktop(src_pt);
    // Normal (unmaximized) logical size of the source window.
    let (mut lw, mut lh) = s
        .window
        .filter(SavedWindow::valid)
        .map_or(crate::WINDOW, |w| w.size_points());
    lw = lw.max(480.0);
    lh = lh.max(360.0);

    // Anchor the first tab's pill near the pointer: account for macOS traffic lights + leading
    // buttons in horizontal mode, or the rail's top inset in vertical mode.
    let (anchor_x, anchor_y) = if s.tab_layout.vertical {
        let gx = grab[0].clamp(12.0, 140.0) as f64;
        let gy = (crate::chrome::TITLEBAR_H + 8.0 + grab[1].clamp(6.0, 26.0)) as f64;
        (gx, gy)
    } else {
        let lead = if cfg!(target_os = "macos") { 148.0 } else { 72.0 };
        let gx = lead + grab[0].clamp(12.0, 140.0) as f64;
        let gy = grab[1].clamp(6.0, crate::chrome::TITLEBAR_H - 6.0) as f64;
        (gx, gy)
    };

    // Pick the display containing the cursor (if Rune reports displays) for work-area clamping.
    let displays = rune::displays();
    let mut target_scale = src_frame.scale;
    let mut work_desktop: Option<[f64; 4]> = None;
    for disp in &displays {
        let b = disp.native_bounds();
        if dx >= b[0] && dx < b[0] + b[2] && dy >= b[1] && dy < b[1] + b[3] {
            let ds = if disp.scale.is_finite() && disp.scale > 0.0 { disp.scale } else { src_frame.scale };
            target_scale = ds;
            let ((wx, wy), (ww, wh)) = disp.work_area();
            if ww > 0 && wh > 0 {
                work_desktop = Some(if cfg!(target_os = "macos") {
                    [wx as f64 / ds, wy as f64 / ds, ww as f64 / ds, wh as f64 / ds]
                } else {
                    [wx as f64, wy as f64, ww as f64, wh as f64]
                });
            }
            break;
        }
    }
    if work_desktop.is_none()
        && let Some(((wx, wy), (ww, wh))) = s.windows.current_live_placement.and_then(|p| p.work_area)
        && ww > 0
        && wh > 0
    {
        work_desktop = Some(if cfg!(target_os = "macos") {
            [wx as f64 / src_frame.scale, wy as f64 / src_frame.scale, ww as f64 / src_frame.scale, wh as f64 / src_frame.scale]
        } else {
            [wx as f64, wy as f64, ww as f64, wh as f64]
        });
    }

    let (mut ox, mut oy, sw, sh) = if cfg!(target_os = "macos") {
        let mut w = lw as f64;
        let mut h = lh as f64;
        if let Some([_, _, ww, wh]) = work_desktop {
            w = w.min(ww.max(480.0));
            h = h.min(wh.max(360.0));
        }
        let mut x = dx - anchor_x * src_frame.zoom;
        let mut y = dy - anchor_y * src_frame.zoom;
        if let Some([wx, wy, ww, wh]) = work_desktop {
            x = x.clamp(wx, (wx + ww - w).max(wx));
            y = y.clamp(wy, (wy + wh - h).max(wy));
        }
        (x * target_scale, y * target_scale, w * target_scale, h * target_scale)
    } else {
        let mut w = lw as f64 * target_scale;
        let mut h = lh as f64 * target_scale;
        if let Some([_, _, ww, wh]) = work_desktop {
            w = w.min(ww.max(480.0 * target_scale));
            h = h.min(wh.max(360.0 * target_scale));
        }
        let mut x = dx - anchor_x * target_scale * src_frame.zoom;
        let mut y = dy - anchor_y * target_scale * src_frame.zoom;
        if let Some([wx, wy, ww, wh]) = work_desktop {
            x = x.clamp(wx, (wx + ww - w).max(wx));
            y = y.clamp(wy, (wy + wh - h).max(wy));
        }
        (x, y, w, h)
    };
    if !ox.is_finite() || !oy.is_finite() || !sw.is_finite() || !sh.is_finite() {
        return cascaded_placement(s.window);
    }
    ox = ox.clamp(i32::MIN as f64, i32::MAX as f64);
    oy = oy.clamp(i32::MIN as f64, i32::MAX as f64);
    let saved = SavedWindow {
        position: (ox.round() as i32, oy.round() as i32),
        size: (sw.round().max(1.0) as u32, sh.round().max(1.0) as u32),
        scale: target_scale,
        maximized: false,
    };
    saved.valid().then_some(saved).or_else(|| cascaded_placement(s.window))
}

/// Resolve the exact insertion `(slot, group)` inside a parked peer window `w` at view-local point
/// `local`, using the window's frozen resting tab/group rects (so an opened incoming gap cannot
/// shift boundaries under a stationary pointer).
#[cfg(not(target_arch = "wasm32"))]
fn resolve_peer_slot(w: &WindowState, local: [f32; 2], geom: &StripGeom) -> (usize, Option<u64>) {
    if w.tabs.is_empty() || (w.tabs.len() == 1 && w.tabs[0].start) {
        return (0, None);
    }
    let (tab_rects, group_rects) = match &geom.resting {
        Some((rt, rg)) => (rt, rg),
        None => (&geom.tabs, &geom.groups),
    };
    // Dropping directly on a group header appends into that group.
    for g in &w.tab_groups {
        if let Some(&r) = group_rects.get(&g.id)
            && rect_contains(r, local)
        {
            let end = w.tabs.iter().rposition(|t| t.group == Some(g.id)).map_or(w.tabs.len(), |j| j + 1);
            return (end, Some(g.id));
        }
    }
    let vertical = w.tab_layout.vertical;
    let rtl = !vertical && crate::i18n::direction() == rune::Direction::Rtl;
    let mut measured: Vec<(usize, [f32; 4])> = Vec::with_capacity(w.tabs.len());
    for (i, tab) in w.tabs.iter().enumerate() {
        let hidden = tab.group.is_some_and(|gid| w.tab_groups.iter().any(|g| g.id == gid && g.collapsed));
        if hidden {
            continue;
        }
        if let Some(&r) = tab_rects.get(&tab.id) {
            measured.push((i, r));
        }
    }
    let raw_slot = if !measured.is_empty() {
        // Compute resting pitches from measured rects in logical tab order, matching
        // `rune_kit::headless::tab_strip::landing_slot_along` (midpoint comparison).
        let mut chosen = w.tabs.len();
        for &(i, r) in &measured {
            let before = if vertical {
                local[1] < r[1] + r[3] * 0.5
            } else if rtl {
                local[0] > r[0] + r[2] * 0.5
            } else {
                local[0] < r[0] + r[2] * 0.5
            };
            if before {
                chosen = i;
                break;
            }
        }
        chosen
    } else if let Some(slot) = w.tab_drag.incoming_slot() {
        slot.min(w.tabs.len())
    } else {
        w.tabs.len()
    };
    group_for_insert(&w.tabs, &w.tab_groups, raw_slot, None)
}

/// Check whether `local` (in peer window `w`'s view-local logical points) hits `w`'s tab strip or
/// vertical tab rail.
#[cfg(not(target_arch = "wasm32"))]
fn peer_strip_hit(w: &WindowState, view_size: [f32; 2], local: [f32; 2], geom: &StripGeom) -> bool {
    let vertical = w.tab_layout.vertical;
    if vertical {
        let hit_rect = if let Some(r) = geom.strip.filter(|_| geom.vertical) {
            rect_expand(r, DROP_STRIP_SLACK, 4.0)
        } else {
            let rw = crate::rail::reserved(w.tab_layout, view_size[0]);
            let rtl = crate::i18n::direction() == rune::Direction::Rtl;
            let x = if rtl { (view_size[0] - rw).max(0.0) } else { 0.0 };
            let y = crate::chrome::titlebar_h(w.text_scale);
            rect_expand([x, y, rw, (view_size[1] - y).max(0.0)], DROP_STRIP_SLACK, 4.0)
        };
        return rect_contains(hit_rect, local);
    }
    // Horizontal tab strip: use measured titlebar/strip band, keeping the full titlebar usable for
    // empty (Start-screen) windows whose `tabs-strip-scroll` may be narrow or zero-width.
    let bar_h = geom.titlebar.map_or_else(|| crate::chrome::titlebar_h(w.text_scale), |r| r[3]);
    let band = if !w.tabs.is_empty()
        && let Some(r) = geom.strip.filter(|_| !geom.vertical)
    {
        // Extend slightly below the strip and to the end of the titlebar's tab area.
        [r[0] - 8.0, 0.0, r[2] + 16.0, (r[1] + r[3]).max(bar_h) + DROP_STRIP_SLACK]
    } else {
        [0.0, 0.0, view_size[0], bar_h + DROP_STRIP_SLACK]
    };
    rect_contains(band, local)
}

/// Map a window-local logical drop point `pt` in the resident window to a peer window's tab strip
/// or vertical rail and its exact insertion slot.
/// Returns `None` on Wayland (where compositors do not expose global window coordinates).
#[cfg(not(target_arch = "wasm32"))]
pub fn window_at_drop_slot(s: &App, pt: [f32; 2]) -> Option<DropTarget> {
    if !pt[0].is_finite() || !pt[1].is_finite() {
        return None;
    }
    let src = WinFrame::from_parts(s.windows.current_live_placement, s.window, s.text_scale)?;
    let desktop = src.to_desktop(pt);
    // Check most recently focused peer first, then reverse creation order.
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
        let Some(dst) = WinFrame::from_parts(w.live_placement, w.window, w.text_scale) else { continue };
        let local = dst.to_local(desktop);
        let vs = dst.view_size();
        if local[0] < 0.0 || local[0] > vs[0] || local[1] < 0.0 || local[1] > vs[1] {
            continue;
        }
        if w.settings.open {
            return None;
        }
        let geom = w.strip_geom.borrow();
        if peer_strip_hit(w, vs, local, &geom) {
            let (slot, group) = resolve_peer_slot(w, local, &geom);
            return Some(DropTarget::Peer {
                key: key.clone(),
                slot,
                group,
                local,
                vertical: w.tab_layout.vertical,
            });
        }
        // Pointer is inside a peer window's document interior (not its tab strip): stop checking
        // windows behind it and do not treat it as a strip drop.
        return None;
    }
    None
}

/// True when `pt` (source view-local logical points) lies inside any non-minimized peer window's
/// content bounds (used to avoid tearing off a new window when dropping on a peer's body).
#[cfg(not(target_arch = "wasm32"))]
fn over_any_peer_body(s: &App, pt: [f32; 2]) -> bool {
    let Some(src) = WinFrame::from_parts(s.windows.current_live_placement, s.window, s.text_scale) else {
        return false;
    };
    let desktop = src.to_desktop(pt);
    for key in &s.windows.order {
        if *key == s.windows.current {
            continue;
        }
        let Some(w) = s.windows.parked.get(key) else { continue };
        if w.minimized {
            continue;
        }
        let Some(dst) = WinFrame::from_parts(w.live_placement, w.window, w.text_scale) else { continue };
        let local = dst.to_local(desktop);
        let vs = dst.view_size();
        if local[0] >= 0.0 && local[0] <= vs[0] && local[1] >= 0.0 && local[1] <= vs[1] {
            return true;
        }
    }
    false
}

/// True when `pt` lies outside the resident window's measured tab strip / rail in either axis.
pub fn outside_source_strip(s: &App, pt: [f32; 2]) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (s, pt);
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return false;
        }
        let g = s.windows.current_strip_geom.borrow();
        let Some(r) = g.strip else { return false };
        let (dx, dy) = if g.vertical {
            (ARENA_DETACH_CROSS, ARENA_DETACH_ALONG)
        } else {
            (ARENA_DETACH_ALONG, ARENA_DETACH_CROSS)
        };
        !rect_contains(rect_expand(r, dx, dy), pt)
    }
}

/// Single unified drop-intent resolver shared by live hover (`tear_move_tab`) and release
/// (`tear_out_tab`).
#[cfg(not(target_arch = "wasm32"))]
fn resolve_drop_intent(s: &App, tab_id: u64, pt: [f32; 2]) -> Option<DropTarget> {
    if !pt[0].is_finite() || !pt[1].is_finite() {
        return None;
    }
    let src_size = WinFrame::from_parts(s.windows.current_live_placement, s.window, s.text_scale)
        .map(WinFrame::view_size)
        .unwrap_or_else(|| {
            let w = if s.canvas[0] > 0.0 { s.canvas_at[0] + s.canvas[0] } else { crate::WINDOW.0 };
            let h = if s.canvas[1] > 0.0 { s.canvas_at[1] + s.canvas[1] } else { crate::WINDOW.1 };
            [w, h]
        });
    let in_source = pt[0] >= 0.0 && pt[0] <= src_size[0] && pt[1] >= 0.0 && pt[1] <= src_size[1];
    if in_source {
        // Inside the source window's own strip: stay put (cancel transfer).
        if let Some(r) = s.windows.current_strip_geom.borrow().strip
            && rect_contains(r, pt)
        {
            return None;
        }
        // Valid outer-third split drop in the source window.
        if let Some(side) = crate::split::drop_side(s, tab_id, pt) {
            return Some(DropTarget::Split(side));
        }
        // Source window interior/controls: cancel rather than spawning an accidental window.
        return None;
    }
    // Outside the source window: check peer tab strips / vertical rails first.
    if let Some(peer) = window_at_drop_slot(s, pt) {
        return Some(peer);
    }
    // Dropping on a peer window's document body cancels cleanly instead of spawning a 3rd window.
    if over_any_peer_body(s, pt) {
        return None;
    }
    // Clearly outside the source window into empty desktop space: tear off into a new window when
    // the source has 2+ tabs.
    let outside_by = (-pt[0])
        .max(pt[0] - src_size[0])
        .max(-pt[1])
        .max(pt[1] - src_size[1]);
    if outside_by >= TEAR_OFF_OUTSIDE_PT && s.tabs.len() > 1 {
        return Some(DropTarget::NewWindow);
    }
    None
}

/// Clear every peer window's incoming insertion gap and temporary rail peek.
#[cfg(not(target_arch = "wasm32"))]
fn clear_all_incoming(s: &mut App) {
    if s.windows.current_incoming_active {
        s.tab_drag.set_incoming(None);
        s.windows.current_incoming_active = false;
        s.windows.current_strip_geom.borrow_mut().thaw_resting();
        s.rail.incoming_peek = false;
    }
    for w in s.windows.parked.values_mut() {
        if w.incoming_active || w.rail.incoming_peek {
            w.tab_drag.set_incoming(None);
            w.incoming_active = false;
            w.strip_geom.borrow_mut().thaw_resting();
            w.rail.incoming_peek = false;
        }
    }
}

/// Apply `target` to the source window's `split_drop` and the target peer's `TabDragState`
/// incoming gap, clearing any previously hovered peer immediately.
#[cfg(not(target_arch = "wasm32"))]
fn apply_transfer_preview(s: &mut App, target: Option<&DropTarget>) {
    let want_peer = match target {
        Some(DropTarget::Peer { key, local, .. }) => Some((key.as_str(), *local)),
        _ => None,
    };
    s.split_drop = match target {
        Some(DropTarget::Split(side)) => Some(*side),
        _ => None,
    };
    if s.windows.current_incoming_active {
        s.tab_drag.set_incoming(None);
        s.windows.current_incoming_active = false;
        s.windows.current_strip_geom.borrow_mut().thaw_resting();
        s.rail.incoming_peek = false;
    }
    for (k, w) in s.windows.parked.iter_mut() {
        if let Some((pk, local)) = want_peer
            && k == pk
        {
            if !w.incoming_active {
                w.strip_geom.borrow_mut().freeze_resting();
                w.incoming_active = true;
            }
            w.tab_drag.set_incoming(Some(local));
            if w.tab_layout.vertical && !w.tab_layout.pinned {
                w.rail.incoming_peek = true;
            }
        } else if w.incoming_active || w.rail.incoming_peek {
            w.tab_drag.set_incoming(None);
            w.incoming_active = false;
            w.strip_geom.borrow_mut().thaw_resting();
            w.rail.incoming_peek = false;
        }
    }
}

/// True when the root `GestureArena` currently owns the active tab transfer drag.
pub fn transfer_owned_by_arena(s: &App) -> bool {
    s.windows.transfer.as_ref().is_some_and(|t| t.arena_owned)
}

/// Cancel any active tab transfer drag, clearing all incoming gaps, ghosts, temporary rail peeks,
/// and split-drop tints. Returns `true` if a transfer or split preview was active.
pub fn cancel_transfer(s: &mut App) -> bool {
    let had = s.windows.transfer.take().is_some() || s.split_drop.take().is_some();
    #[cfg(not(target_arch = "wasm32"))]
    clear_all_incoming(s);
    had
}

/// Cancel the active tab transfer if `key` is either its source or its currently hovered target.
pub fn cancel_transfer_from(s: &mut App, key: &str) {
    let matches = s.windows.transfer.as_ref().is_some_and(|t| {
        t.source == key
            || matches!(&t.target, Some(DropTarget::Peer { key: pk, .. }) if pk == key)
    });
    if matches {
        cancel_transfer(s);
    } else if s.windows.current == key {
        s.split_drop = None;
    }
}

/// Update the live preview for a tab being dragged off the resident window's strip.
/// Like `tear_move_tab`, tagged as originating from `TabStrip::on_tear_move` so `flush_pending`
/// detects silent `TabStrip` cancellation (e.g. Escape while the arena is still pending).
pub fn tear_move_from_strip(s: &mut App, tab_id: u64, pt: [f32; 2], torn: bool) {
    tear_move_tab_inner(s, tab_id, pt, torn, true);
}

pub fn tear_move_tab(s: &mut App, tab_id: u64, pt: [f32; 2], torn: bool) {
    tear_move_tab_inner(s, tab_id, pt, torn, false);
}

fn tear_move_tab_inner(s: &mut App, tab_id: u64, pt: [f32; 2], torn: bool, from_strip: bool) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (tab_id, from_strip);
        crate::split::tear_move(s, pt, torn);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !torn {
            if !transfer_owned_by_arena(s) {
                cancel_transfer(s);
            }
            return;
        }
        let Some(tab) = s.tabs.iter().find(|t| t.id == tab_id) else {
            cancel_transfer(s);
            return;
        };
        let title = tab.title.clone();
        let dirty = tab.edit.dirty();
        let target = resolve_drop_intent(s, tab_id, pt);
        apply_transfer_preview(s, target.as_ref());
        let (grab, arena_owned) = s
            .windows
            .transfer
            .as_ref()
            .filter(|t| t.source == s.windows.current && t.tab_id == tab_id)
            .map_or(([64.0, 14.0], false), |t| (t.grab, t.arena_owned));
        s.windows.transfer = Some(TabTransfer {
            source: s.windows.current.clone(),
            tab_id,
            title,
            dirty,
            grab,
            source_pt: pt,
            arena_owned,
            from_tab_strip: !arena_owned && from_strip,
            target,
        });
    }
}

/// Handle a tab torn off the tab strip (horizontal or vertical), committing the exact same
/// `DropTarget` resolved during hover. A rejected split or peer transfer terminates cleanly
/// without falling through to create an unintended new window.
pub fn tear_out_tab(s: &mut App, id: &str, at: Option<[f32; 2]>, tx: &mut Tx) {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = tx;
        let _ = crate::split::tear_out(s, id, at);
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let prev = s.windows.transfer.take();
        let grab = prev.as_ref().map_or([64.0, 14.0], |t| t.grab);
        let Ok(tab_id) = id.parse::<u64>() else {
            s.split_drop = None;
            clear_all_incoming(s);
            return;
        };
        let Some(pt) = at else {
            s.split_drop = None;
            clear_all_incoming(s);
            return;
        };
        // Resolve against the same function as hover; if the destination already built an incoming
        // gap for the same peer and has no resting rects, `resolve_peer_slot` reads it before we
        // clear incoming state below.
        let intent = resolve_drop_intent(s, tab_id, pt);
        clear_all_incoming(s);
        match intent {
            Some(DropTarget::Split(side)) => {
                s.split_drop = Some(side);
                let _ = crate::split::tear_out(s, id, Some(pt));
            }
            Some(DropTarget::Peer { key, slot, group, .. }) => {
                s.split_drop = None;
                let _ = move_tab_to_window_at(s, tab_id, &key, Some(slot), group, tx);
            }
            Some(DropTarget::NewWindow) => {
                s.split_drop = None;
                let placement = cursor_placement(s, pt, grab);
                let _ = move_tab_to_new_window_with(s, tab_id, placement, tx);
            }
            None => {
                s.split_drop = None;
            }
        }
    }
}

/// Render the floating, inert, accessibility-hidden ghost tab pill during an active cross-window
/// tab transfer: in the destination window (snapped into the live parted insertion slot / following
/// the cursor along the strip) and in the source window while dragged off the strip.
pub fn transfer_layer(s: &App, k: &Kit, cx: &mut Cx<App>, layer: &mut Vec<El>) {
    #[cfg(target_arch = "wasm32")]
    let _ = (s, k, cx, layer);
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(tr) = &s.windows.transfer else { return };
        let cur = s.windows.current.as_str();
        // Destination window: draw the ghost tab inside the parted insertion gap (if laid out) or
        // directly at the incoming pointer coordinate inside the strip/rail.
        if let Some(DropTarget::Peer { key, local, vertical, .. }) = &tr.target
            && key == cur
        {
            let gap_rect = cx.window_layout("tabs-strip-list-incoming");
            let geom = s.windows.current_strip_geom.borrow();
            let (x, y, w, h) = if let Some(r) = gap_rect.filter(|r| r[2] > 8.0 && r[3] > 8.0) {
                if *vertical {
                    (r[0], r[1] + 1.0, r[2], (r[3] - 2.0).min(crate::rail::row_height()))
                } else {
                    let top_inset = crate::chrome::tab_bar_metrics(cx.chrome_insets(), s.observed_text_scale.get()).3;
                    let ph = 28.0_f32.min(r[3]);
                    let py = r[1] + top_inset.min((r[3] - ph).max(0.0));
                    (r[0], py, r[2], ph)
                }
            } else if *vertical {
                let sr = geom.strip.unwrap_or([0.0, crate::chrome::TITLEBAR_H, 200.0, 400.0]);
                let w = (sr[2] - 12.0).max(36.0);
                let h = crate::rail::row_height();
                (sr[0] + 6.0, (local[1] - h * 0.5).clamp(sr[1] + 4.0, (sr[1] + sr[3] - h).max(sr[1] + 4.0)), w, h)
            } else {
                let sr = geom.strip.or(geom.titlebar).unwrap_or([0.0, 0.0, 600.0, crate::chrome::TITLEBAR_H]);
                let w = 168.0_f32.min((sr[2] - 8.0).max(80.0));
                let h = 28.0;
                let x = (local[0] - tr.grab[0].clamp(12.0, w - 12.0)).clamp(sr[0], (sr[0] + sr[2] - w).max(sr[0]));
                let top_inset = crate::chrome::tab_bar_metrics(cx.chrome_insets(), s.observed_text_scale.get()).3;
                let y = sr[1] + top_inset.min((sr[3] - h).max(0.0));
                (x, y, w, h)
            };
            drop(geom);
            layer.push(ghost_pill("tab-transfer-ghost", &tr.title, tr.dirty, [x, y, w, h], true, k));
            return;
        }
        // Source window: while dragged inside the source window (e.g. toward a split edge or an
        // outer edge), show a crisp floating detached tab pill following the cursor 1:1.
        if tr.source == cur && !matches!(tr.target, Some(DropTarget::Peer { .. })) {
            let (ww, wh) = cx.window_size();
            let pt = tr.source_pt;
            if pt[0] >= -180.0 && pt[0] <= ww + 180.0 && pt[1] >= -40.0 && pt[1] <= wh + 40.0 {
                let w = 176.0;
                let h = if s.tab_layout.vertical { crate::rail::row_height() } else { 28.0 };
                let x = pt[0] - tr.grab[0].clamp(12.0, w - 12.0);
                let y = pt[1] - tr.grab[1].clamp(6.0, h - 6.0);
                layer.push(ghost_pill("tab-transfer-source-ghost", &tr.title, tr.dirty, [x, y, w, h], false, k));
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn ghost_pill(key: &'static str, title: &str, dirty: bool, r: [f32; 4], docked: bool, k: &Kit) -> El {
    use rune::{el, icon, row, text};
    use rune_theme_opencode::icons as ic;
    let c = &k.c;
    let border = if docked { c.border_focus } else { c.border_base };
    let mut pill = row()
        .key(key)
        .unmirrored()
        .absolute(r[0], r[1])
        .size(r[2], r[3])
        .radius(k.radius.md)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .fill(c.bg_base)
        .border(1.0, border)
        .opacity(if docked { 0.92 } else { 0.95 })
        .transition(rune::Transition::none())
        .child(icon(&ic::FILE_DOCUMENT, 16.0).color(if docked { c.text_accent } else { c.icon_base }))
        .child(
            text(title.to_owned())
                .font(k.ty.ui_compact)
                .color(c.text_strong)
                .truncate_middle()
                .min_w(0.0)
                .grow(1.0)
                .shrink(),
        );
    if dirty {
        pill = pill.child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent));
    }
    k.elevate(pill, &k.elevation.floating).inert()
}

/// Mouse/pen gesture-arena recognizer attached to the window root so dragging a tab straight out
/// of the horizontal strip (dy ≈ 0) or straight out of the vertical rail (dx ≈ 0) enters the
/// unified cross-window transfer transaction while leaving ordinary in-strip reorder, clicks,
/// rename clicks, close buttons, and touch scrolling completely untouched.
#[cfg(not(target_arch = "wasm32"))]
struct TabExitRecognizer {
    geom: Rc<RefCell<StripGeom>>,
    contact: Option<u64>,
    origin: (f32, f32),
    last: (f32, f32),
    last_time: f64,
    strip: [f32; 4],
    vertical: bool,
    accepted: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl rune::ArenaMember for TabExitRecognizer {
    fn name(&self) -> &'static str {
        "tab-strip-exit"
    }

    fn on_event(
        &mut self,
        event: &rune::ArenaEvent,
        _contacts: &rune::ContactTracker,
        out: &mut Vec<rune::RecognizerOutput>,
    ) -> rune::ArenaDecision {
        use rune::{ArenaDecision, ArenaEvent, ArenaPointerKind, GesturePhase, RecognizerOutput};
        match event {
            ArenaEvent::Pointer(p) => {
                if p.touch {
                    return ArenaDecision::Reject;
                }
                match p.kind {
                    ArenaPointerKind::Down => {
                        if self.contact.is_some() {
                            return ArenaDecision::Pending;
                        }
                        let pt = [p.pos.0, p.pos.1];
                        let mut g = self.geom.borrow_mut();
                        let Some(strip) = g.strip else { return ArenaDecision::Reject };
                        if !rect_contains(strip, pt) {
                            return ArenaDecision::Reject;
                        }
                        if g.new_tab.is_some_and(|r| rect_contains(r, pt)) {
                            return ArenaDecision::Reject;
                        }
                        if g.groups.values().any(|&r| rect_contains(r, pt)) {
                            return ArenaDecision::Reject;
                        }
                        let Some((&tab_id, &tr)) = g.tabs.iter().find(|(_, r)| rect_contains(**r, pt)) else {
                            return ArenaDecision::Reject;
                        };
                        // Reject presses on this tab's close button (horizontal recorded rect, or
                        // the trailing 26 pt close slot on an expanded vertical tab row).
                        if g.closes.get(&tab_id).is_some_and(|&r| rect_contains(rect_expand(r, 2.0, 2.0), pt)) {
                            return ArenaDecision::Reject;
                        }
                        if g.vertical && tr[2] > 80.0 {
                            let rtl = crate::i18n::direction() == rune::Direction::Rtl;
                            let close_x = if rtl { tr[0] } else { tr[0] + tr[2] - 26.0 };
                            if rect_contains([close_x, tr[1], 26.0, tr[3]], pt) {
                                return ArenaDecision::Reject;
                            }
                        }
                        self.contact = Some(p.contact_id);
                        self.origin = p.pos;
                        self.last = p.pos;
                        self.last_time = p.time;
                        self.strip = strip;
                        self.vertical = g.vertical;
                        g.picked = Some((tab_id, [pt[0] - tr[0], pt[1] - tr[1]]));
                        ArenaDecision::Pending
                    }
                    ArenaPointerKind::Move => {
                        if self.contact != Some(p.contact_id) {
                            return ArenaDecision::Pending;
                        }
                        let dx = p.pos.0 - self.last.0;
                        let dy = p.pos.1 - self.last.1;
                        self.last = p.pos;
                        self.last_time = p.time;
                        if self.accepted {
                            out.push(RecognizerOutput::Pan {
                                phase: GesturePhase::Moved,
                                pos: p.pos,
                                dx,
                                dy,
                                total_dx: p.pos.0 - self.origin.0,
                                total_dy: p.pos.1 - self.origin.1,
                                time: p.time,
                                cancelled: false,
                            });
                            return ArenaDecision::Accept;
                        }
                        let (ex, ey) = if self.vertical {
                            (ARENA_DETACH_CROSS, ARENA_DETACH_ALONG)
                        } else {
                            (ARENA_DETACH_ALONG, ARENA_DETACH_CROSS)
                        };
                        if !rect_contains(rect_expand(self.strip, ex, ey), [p.pos.0, p.pos.1]) {
                            ArenaDecision::Accept
                        } else {
                            ArenaDecision::Pending
                        }
                    }
                    ArenaPointerKind::Up | ArenaPointerKind::Cancel => {
                        if self.contact != Some(p.contact_id) {
                            return ArenaDecision::Pending;
                        }
                        let cancelled = p.kind == ArenaPointerKind::Cancel;
                        if self.accepted {
                            out.push(RecognizerOutput::Pan {
                                phase: GesturePhase::Ended,
                                pos: p.pos,
                                dx: p.pos.0 - self.last.0,
                                dy: p.pos.1 - self.last.1,
                                total_dx: p.pos.0 - self.origin.0,
                                total_dy: p.pos.1 - self.origin.1,
                                time: p.time,
                                cancelled,
                            });
                            self.contact = None;
                            ArenaDecision::Accept
                        } else {
                            self.contact = None;
                            self.geom.borrow_mut().picked = None;
                            ArenaDecision::Reject
                        }
                    }
                }
            }
            ArenaEvent::Blur { now } => {
                if self.accepted {
                    out.push(RecognizerOutput::Pan {
                        phase: GesturePhase::Ended,
                        pos: self.last,
                        dx: 0.0,
                        dy: 0.0,
                        total_dx: self.last.0 - self.origin.0,
                        total_dy: self.last.1 - self.origin.1,
                        time: *now,
                        cancelled: true,
                    });
                }
                self.contact = None;
                ArenaDecision::Reject
            }
            ArenaEvent::Tick { .. } => ArenaDecision::Pending,
        }
    }

    fn on_resolve(&mut self, resolution: rune::ArenaResolution, out: &mut Vec<rune::RecognizerOutput>) {
        use rune::{ArenaResolution, GesturePhase, RecognizerOutput};
        match resolution {
            ArenaResolution::Accepted => {
                if !self.accepted {
                    self.accepted = true;
                    out.push(RecognizerOutput::Pan {
                        phase: GesturePhase::Began,
                        pos: self.last,
                        dx: self.last.0 - self.origin.0,
                        dy: self.last.1 - self.origin.1,
                        total_dx: self.last.0 - self.origin.0,
                        total_dy: self.last.1 - self.origin.1,
                        time: self.last_time,
                        cancelled: false,
                    });
                }
            }
            ArenaResolution::Cancelled | ArenaResolution::Rejected => {
                if self.accepted {
                    out.push(RecognizerOutput::Pan {
                        phase: GesturePhase::Ended,
                        pos: self.last,
                        dx: 0.0,
                        dy: 0.0,
                        total_dx: self.last.0 - self.origin.0,
                        total_dy: self.last.1 - self.origin.1,
                        time: self.last_time,
                        cancelled: true,
                    });
                }
                self.accepted = false;
            }
        }
    }

    fn reset(&mut self) {
        self.contact = None;
        self.accepted = false;
    }
}

/// Attach the cross-window tab-exit gesture arena to the window root (no-op on `wasm32`).
/// Attached at the root so `RecognizerOutput::Pan::pos` is directly in window-local view points.
pub fn attach_transfer_arena(s: &App, root: El) -> El {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = s;
        root
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if s.tabs.is_empty() || (s.tabs.len() == 1 && s.windows.count() <= 1) {
            return root;
        }
        let geom = Rc::clone(&s.windows.current_strip_geom);
        root.on_gesture_arena(
            move |arena| {
                arena.add(TabExitRecognizer {
                    geom: Rc::clone(&geom),
                    contact: None,
                    origin: (0.0, 0.0),
                    last: (0.0, 0.0),
                    last_time: 0.0,
                    strip: [0.0; 4],
                    vertical: false,
                    accepted: false,
                });
            },
            move |s: &mut App, ev: rune::ArenaOutput, tx: &mut Tx| {
                let rune::RecognizerOutput::Pan { phase, pos, cancelled, .. } = ev.output else { return };
                let pt = [pos.0, pos.1];
                match phase {
                    rune::GesturePhase::Began => {
                        let Some((tab_id, grab)) = s.windows.current_strip_geom.borrow().picked else { return };
                        let Some(tab) = s.tabs.iter().find(|t| t.id == tab_id) else {
                            cancel_transfer(s);
                            return;
                        };
                        let title = tab.title.clone();
                        let dirty = tab.edit.dirty();
                        s.tab_drag.cancel();
                        let target = resolve_drop_intent(s, tab_id, pt);
                        apply_transfer_preview(s, target.as_ref());
                        s.windows.transfer = Some(TabTransfer {
                            source: s.windows.current.clone(),
                            tab_id,
                            title,
                            dirty,
                            grab,
                            source_pt: pt,
                            arena_owned: true,
                            from_tab_strip: false,
                            target,
                        });
                    }
                    rune::GesturePhase::Moved => {
                        let Some(tab_id) = s.windows.transfer.as_ref().map(|t| t.tab_id) else {
                            // Cancelled mid-drag (e.g. via Escape): ignore remaining moves.
                            tx.live_only();
                            return;
                        };
                        tear_move_tab(s, tab_id, pt, true);
                    }
                    rune::GesturePhase::Ended => {
                        let active_id = s.windows.transfer.as_ref().map(|t| t.tab_id);
                        s.windows.current_strip_geom.borrow_mut().picked = None;
                        if cancelled {
                            cancel_transfer(s);
                        } else if let Some(tab_id) = active_id {
                            tear_out_tab(s, &tab_id.to_string(), Some(pt), tx);
                        } else {
                            tx.live_only();
                        }
                    }
                }
            },
        )
    }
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
    let origin = s.windows.pending_origins.remove(&failed_key);
    let rescued: Vec<Tab> = with_window(s, &failed_key, |s| std::mem::take(&mut s.tabs)).unwrap_or_default();
    if !rescued.is_empty() {
        if let Some(origin) = origin {
            for tab in rescued {
                restore_to_origin(s, tab, &origin, &fallback);
            }
        } else {
            with_window(s, &fallback, |s| {
                for tab in rescued {
                    attach_tab_at(s, tab, None, None);
                }
            });
        }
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
    {
        s.windows.handles.remove(&closing_key);
        s.windows.pending_origins.remove(&closing_key);
    }
    cancel_transfer_from(s, &closing_key);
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
    s.clear_finger();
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
    if s.windows.transfer.as_ref().is_some_and(|t| {
        t.source == s.windows.current && t.from_tab_strip && !t.arena_owned
    }) && !s.tab_drag.torn_out()
    {
        changed |= cancel_transfer(s);
        tx.cancel_pointer();
    }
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
    if let Some(layout) = saved.tab_layout {
        s.tab_layout = layout;
        s.windows.current_strip_geom.borrow_mut().clear_for_orientation(layout.vertical);
    }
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
    tab_layout: TabLayout,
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
        tab_layout: Some(tab_layout),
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
                    s.tab_layout,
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
                    w.tab_layout,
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
            let hit_key = |s: &App, pt: [f32; 2]| match window_at_drop_slot(s, pt) {
                Some(DropTarget::Peer { key, .. }) => Some(key),
                _ => None,
            };
            assert_eq!(hit_key(s, [950.0, 115.0]).as_deref(), Some(k.as_str()));
            assert_eq!(hit_key(s, [950.0, 400.0]), None);
            with_window(s, &k, |s| s.windows.current_minimized = true);
            assert_eq!(hit_key(s, [950.0, 115.0]), None, "minimized window must not catch drops");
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

    #[test]
    fn straight_drag_live_ghost_exact_slot_horizontal_and_vertical() {
        for vertical in [false, true] {
            let mut rt = runtime();
            let mut peer_key = None;
            let mut src_a = 0;
            let mut src_b = 0;
            let mut dst_1 = 0;
            let mut dst_2 = 0;
            rt.update(|s, tx| {
                s.tab_layout.vertical = vertical;
                s.tab_layout.pinned = true;
                src_a = push_doc(s, "src-a.pdf", 1);
                src_b = push_doc(s, "src-b.pdf", 1);
                s.window = Some(SavedWindow { position: (0, 0), size: (1180, 860), scale: 1.0, maximized: false });
                peer_key = new_window(s, tx);
                let k = peer_key.clone().unwrap();
                with_window(s, &k, |s| {
                    s.tab_layout.vertical = vertical;
                    s.tab_layout.pinned = true;
                    dst_1 = push_doc(s, "dst-1.pdf", 1);
                    dst_2 = push_doc(s, "dst-2.pdf", 1);
                    s.window = Some(SavedWindow { position: (1220, 0), size: (1180, 860), scale: 1.0, maximized: false });
                });
                s.windows.focused = PRIMARY_KEY.to_string();
            });
            let peer = peer_key.unwrap();
            settle_win(&mut rt);
            rt.with_window(&peer, settle_win).unwrap();

            let src_rect = rt.presented(&format!("t-{src_b}")).expect("source tab rect").0;
            let (d1, d2, base_a11y) = rt.with_window(&peer, |w| {
                (
                    w.presented(&format!("t-{dst_1}")).expect("dst1 rect").0,
                    w.presented(&format!("t-{dst_2}")).expect("dst2 rect").0,
                    w.a11y_audit(),
                )
            }).unwrap();

            // Start real mouse drag on src_b, keeping y identical in horizontal mode (dy == 0) to
            // prove straight-line cross-window exit bypasses Rune's cross-axis-only TearOutSpec.
            let sx = src_rect[0] + src_rect[2] * 0.35;
            let sy = src_rect[1] + src_rect[3] * 0.5;
            rt.pointer_move(sx, sy);
            rt.pointer_down(sx, sy);
            rt.frame(1.0 / 60.0);

            // Hover slot 1 (just before dst_2's midpoint), then slot 0 (before dst_1's midpoint).
            let slot_pt = |r: [f32; 4], frac: f32| -> (f32, f32) {
                if vertical {
                    (1220.0 + r[0] + r[2] * 0.4, r[1] + r[3] * frac)
                } else {
                    (1220.0 + r[0] + r[2] * frac, sy)
                }
            };
            let (x1, y1) = slot_pt(d2, 0.2);
            rt.pointer_move(x1, y1);
            rt.frame(1.0 / 60.0);
            rt.with_window(&peer, |w| {
                settle_win(w);
                assert!(w.find("tab-transfer-ghost").is_some(), "vertical={vertical}: ghost must render in peer at slot 1");
                assert!(w.find("tabs-strip-list-incoming").is_some(), "vertical={vertical}: incoming gap element must exist");
                w.update(|s, _| {
                    assert_eq!(s.tab_drag.incoming_slot(), Some(1), "vertical={vertical}: incoming gap must open at slot 1");
                });
                if !vertical {
                    assert_a11y("peer with ghost", w);
                } else {
                    assert_eq!(w.a11y_audit(), base_a11y, "vertical ghost must add zero a11y defects");
                }
            }).unwrap();

            let (x0, y0) = slot_pt(d1, 0.2);
            rt.pointer_move(x0, y0);
            rt.frame(1.0 / 60.0);
            rt.with_window(&peer, |w| {
                settle_win(w);
                w.update(|s, _| {
                    assert_eq!(s.tab_drag.incoming_slot(), Some(0), "vertical={vertical}: incoming gap must move to slot 0");
                });
            }).unwrap();

            // Leave peer strip onto peer body: ghost and incoming gap clear immediately.
            rt.pointer_move(1220.0 + 600.0, 500.0);
            rt.frame(1.0 / 60.0);
            rt.with_window(&peer, |w| {
                settle_win(w);
                assert!(w.find("tab-transfer-ghost").is_none(), "vertical={vertical}: ghost must clear on leave");
                w.update(|s, _| assert_eq!(s.tab_drag.incoming_slot(), None));
            }).unwrap();

            // Return to slot 1 and release: src_b must land at exact index 1, not appended to end.
            rt.pointer_move(x1, y1);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x1, y1);
            rt.frame(1.0 / 60.0);
            rt.with_window(&peer, |w| {
                settle_win(w);
                w.update(|s, _| {
                    let ids: Vec<u64> = s.tabs.iter().map(|t| t.id).collect();
                    assert_eq!(ids, vec![dst_1, src_b, dst_2], "vertical={vertical}: tab must insert at exact slot 1");
                    assert_eq!(s.active, 1);
                });
                assert!(w.find("tab-transfer-ghost").is_none());
            }).unwrap();
            assert_eq!(rt.state.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), vec![src_a]);
        }
    }

    #[test]
    fn per_window_layout_groups_and_recovery_isolation() {
        let mut rt = runtime();
        let mut peer_key = None;
        let mut a = 0;
        let mut b = 0;
        let mut c = 0;
        rt.update(|s, tx| {
            a = push_doc(s, "a.pdf", 1);
            b = push_doc(s, "b.pdf", 1);
            crate::groups::new_group(s, a);
            s.tab_layout.vertical = false;
            peer_key = new_window(s, tx);
            let k = peer_key.clone().unwrap();
            with_window(s, &k, |s| {
                c = push_doc(s, "c.pdf", 1);
                s.tab_layout.vertical = true;
                s.tab_layout.width = 290.0;
                s.tab_layout.pinned = false;
                crate::groups::new_group(s, c);
            });
            // Recovery prompt for tab `a` must only block `main`, never `peer`.
            s.recovery.changed = Some(a);
            assert!(crate::recovery::changed_here(s));
            assert!(!s.tab_layout.vertical);
            with_window(s, &k, |s| {
                assert!(!crate::recovery::changed_here(s));
                assert!(s.tab_layout.vertical);
                assert_eq!(s.tab_layout.width, 290.0);
                assert!(!s.tab_layout.pinned);
            });
            // Moving grouped tab `a` to peer slot 0 must NOT collide with peer's group id 1.
            assert!(move_tab_to_window_at(s, a, &k, Some(0), None, tx));
            assert!(s.tab_groups.is_empty(), "emptied source group pruned");
            assert_eq!(s.tabs[0].id, b);
            with_window(s, &k, |s| {
                assert_eq!(s.tabs[0].id, a);
                assert_eq!(s.tabs[0].group, None, "must not adopt unrelated peer group id 1");
                assert_eq!(s.tabs[1].id, c);
                assert_eq!(s.tabs[1].group, Some(1));
            });
        });
        let sess = rt.state.session();
        assert!(!sess.tab_layout.vertical);
        assert_eq!(sess.windows.len(), 1);
        assert_eq!(sess.windows[0].tab_layout.map(|l| (l.vertical, l.width, l.pinned)), Some((true, 290.0, false)));
    }

    #[test]
    fn tear_off_to_empty_space_positions_near_cursor_and_body_drop_cancels() {
        let mut rt = runtime();
        let mut b = 0;
        rt.update(|s, tx| {
            push_doc(s, "a.pdf", 1);
            b = push_doc(s, "b.pdf", 1);
            s.window = Some(SavedWindow { position: (100, 80), size: (800, 600), scale: 1.0, maximized: false });
            // Dropping inside the source window's center cancels (no accidental new window).
            tear_out_tab(s, &b.to_string(), Some([400.0, 300.0]), tx);
            assert_eq!(s.windows.count(), 1);
            // Dropping clearly outside the source window tears off near the drop cursor.
            tear_out_tab(s, &b.to_string(), Some([960.0, 120.0]), tx);
            assert_eq!(s.windows.count(), 2);
            let new_key = s.windows.order[1].clone();
            with_window(s, &new_key, |s| {
                let pos = s.window.expect("placed near cursor").position;
                assert!(pos.0 > 700 && pos.0 < 1060, "expected x near drop cursor 1060, got {pos:?}");
                assert!(s.viewport[0] > 0.0 && s.viewport[1] > 0.0, "viewport seeded for frame 1");
            });
        });
    }
}
