//! Multiple peer windows in one process, driven as a person does through the real app on Rune's
//! headless Runtime: opening windows, routing file opens and commands to the focused window,
//! focusing windows, moving tabs between windows and out into a new one, undoing and keeping page,
//! dirty state and undo history across moves, deferring and answering unsaved-changes prompts when
//! closing a window (including the primary one while a peer stays alive), saving and restoring the
//! whole multi-window session on disk, and the Window menu, switch picker and a11y while menus are
//! open. After every step: the live window order and app/Rune window agreement, unique tab ids,
//! each window's tabs, titles, active tab, sidebar, geometry, dirty and undo state, page, and the
//! closing prompt, against a reference model.
//!
//! --plant-bug routes commands meant for the focused peer window to the first (primary) window:
//! the per-window state diverges at once. The other planted fault, by --bug-name:
//! `multi-window-drops-session-windows` (saving a session drops every secondary window, so the
//! round-trip restores only the primary one).

use super::{Desktop, FRAME, Pdf, Rt, WINDOW, page, page_text, settle, stream};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::commands;
use reader_desktop::edit::{self, Closing};
use reader_desktop::menu;
use reader_desktop::own_menu::{self, Row};
use reader_desktop::rune::{Env, Tx, rune_json};
use reader_desktop::session::{self, SavedWindow};
use reader_desktop::windows::{self, PRIMARY_KEY};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const HOST: &str = "desktop-ui-multi-window";
const BUG_ROUTES: &str = "multi-window-routes-to-primary";
const BUG_DROPS_WINDOWS: &str = "multi-window-drops-session-windows";
const BUG_DROP_APPENDS: &str = "multi-window-drop-appends-ignoring-slot";
const NAMES: [&str; 4] = ["alpha.pdf", "beta.pdf", "gamma.pdf", "delta.pdf"];
const MAX_WINDOWS: usize = 4;
const MAX_STEPS: usize = 10;

/// A real, three-page PDF with distinct text, so each fixture has distinct bytes.
fn fixture_pdf(label: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>");
    p.str(3, page(600.0, 800.0, 6, 7, &[]));
    p.str(4, page(600.0, 800.0, 6, 8, &[]));
    p.str(5, page(600.0, 800.0, 6, 9, &[]));
    p.str(
        6,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    p.str(7, stream(&page_text(&format!("{label} first page")), ""));
    p.str(8, stream(&page_text(&format!("{label} second page")), ""));
    p.str(9, stream(&page_text(&format!("{label} third page")), ""));
    p.finish()
}

fn fixtures() -> [(&'static str, Vec<u8>); 4] {
    [
        (NAMES[0], fixture_pdf("Alpha")),
        (NAMES[1], fixture_pdf("Beta")),
        (NAMES[2], fixture_pdf("Gamma")),
        (NAMES[3], fixture_pdf("Delta")),
    ]
}

fn file_name_str(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn session_geom(i: usize) -> SavedWindow {
    SavedWindow {
        position: (30 + 70 * i as i32, 40 + 50 * i as i32),
        size: (920 + 30 * i as u32, 700 + 20 * i as u32),
        scale: 1.0,
        maximized: false,
    }
}

fn cascade(from: Option<SavedWindow>) -> Option<SavedWindow> {
    let w = from.filter(SavedWindow::valid)?;
    if w.maximized {
        return None;
    }
    let delta = (28.0 * w.scale).round() as i32;
    Some(SavedWindow {
        position: (
            w.position.0.saturating_add(delta),
            w.position.1.saturating_add(delta),
        ),
        ..w
    })
}

// ---- The app on its thread, driven through Rune's headless Runtime ----------------------------

fn with_runtime<R>(rt: &mut Rt, key: &str, f: impl FnOnce(&mut Rt) -> R) -> Result<R, String> {
    if key == PRIMARY_KEY && !rt.window_closed() && rt.state.windows.contains(key) {
        return Ok(f(rt));
    }
    let mut out: Option<R> = None;
    let _ = rt.with_window(key, |wrt| {
        out = Some(f(wrt));
    });
    out.ok_or_else(|| format!("window {key} is not open"))
}

fn with_key<R>(
    rt: &mut Rt,
    key: &str,
    f: impl FnOnce(&mut App, &mut Tx) -> R,
) -> Result<R, String> {
    with_runtime(rt, key, |wrt| {
        let mut out: Option<R> = None;
        wrt.update(|s, tx| {
            out = Some(f(s, tx));
        });
        out.expect("Runtime::update always runs its action")
    })
}

fn settle_key(rt: &mut Rt, key: &str, frames: usize) -> Result<(), String> {
    with_runtime(rt, key, |wrt| {
        wrt.invalidate();
        for _ in 0..frames {
            wrt.frame(FRAME);
        }
    })
}

// ---- Snapshots the host reads back ------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TabSnap {
    id: u64,
    path: String,
    dirty: bool,
    can_undo: bool,
    page: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WinSnap {
    key: String,
    tabs: Vec<TabSnap>,
    active: usize,
    sidebar: bool,
    vertical: bool,
    window: Option<SavedWindow>,
    closing: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RestoredWin {
    tabs: Vec<String>,
    active: usize,
    sidebar: bool,
    vertical: bool,
    window: Option<SavedWindow>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RestoredSnap {
    wins: Vec<RestoredWin>,
    same_sessions: bool,
    saved_windows: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snap {
    wins: Vec<WinSnap>,
    order: Vec<String>,
    focused: String,
    restored: Option<RestoredSnap>,
}

fn check_invariants(rt: &Rt) -> Result<(), String> {
    let s = &rt.state;
    let w = &s.windows;
    let mut keys = HashSet::new();
    for k in &w.order {
        if !keys.insert(k.as_str()) {
            return Err(format!("duplicate window key {k} in order"));
        }
    }
    if w.order.len() != 1 + w.parked.len() {
        return Err(format!(
            "order has {} windows but parked has {}",
            w.order.len(),
            w.parked.len()
        ));
    }
    if !w.contains(&w.current) {
        return Err(format!(
            "current window {:?} is not in order {:?}",
            w.current, w.order
        ));
    }
    if w.parked.contains_key(&w.current) {
        return Err(format!("current window {:?} is also parked", w.current));
    }
    if !w.contains(&w.focused) {
        return Err(format!(
            "focused window {:?} is not in order {:?}",
            w.focused, w.order
        ));
    }
    let mut tab_ids = HashSet::new();
    for key in &w.order {
        let tabs = if *key == w.current {
            &s.tabs
        } else {
            &w.parked
                .get(key)
                .ok_or_else(|| format!("window {key} in order is missing from parked"))?
                .tabs
        };
        for t in tabs {
            if !tab_ids.insert(t.id) {
                return Err(format!("tab id {} appears in more than one place", t.id));
            }
        }
    }
    let mut rune_live = Vec::new();
    if w.contains(PRIMARY_KEY) && !rt.window_closed() {
        rune_live.push(PRIMARY_KEY.to_string());
    }
    for k in rt.shared_window_keys() {
        rune_live.push(k.to_string());
    }
    if rune_live != w.order {
        return Err(format!(
            "app window order {:?} differs from Rune's live windows {:?}",
            w.order, rune_live
        ));
    }
    if rt.quitted() {
        return Err("app quit while windows should stay open".into());
    }
    if w.contains(PRIMARY_KEY) && rt.window_closed() {
        return Err("primary window is live but Rune reports it closed".into());
    }
    if !w.contains(PRIMARY_KEY) && !rt.window_closed() {
        return Err("primary window is gone but Rune does not report it closed".into());
    }
    if w.transfer.is_some() {
        return Err(format!("tab transfer lingered at rest: {:?}", w.transfer));
    }
    if s.split_drop.is_some() || w.current_incoming_active || s.rail.incoming_peek || w.current_strip_geom.borrow().resting.is_some() {
        return Err(format!("resident window {} kept stale drag preview state at rest", w.current));
    }
    for (k, pw) in &w.parked {
        if pw.split_drop.is_some() || pw.incoming_active || pw.rail.incoming_peek || pw.strip_geom.borrow().resting.is_some() {
            return Err(format!("parked window {k} kept stale drag preview state at rest"));
        }
    }
    Ok(())
}

fn snapshot_window_at(rt: &mut Rt, key: &str) -> Result<WinSnap, String> {
    with_key(rt, key, |s, _| WinSnap {
        key: key.to_string(),
        tabs: s
            .tabs
            .iter()
            .map(|t| TabSnap {
                id: t.id,
                path: file_name_str(&t.path),
                dirty: t.edit.dirty(),
                can_undo: t.edit.editor.as_ref().is_some_and(|ed| ed.doc.can_undo()),
                page: if t.view.layout.is_empty() {
                    0
                } else {
                    t.view.current_page(s.viewport)
                },
            })
            .collect(),
        active: s.active,
        sidebar: s.sidebar,
        vertical: s.tab_layout.vertical,
        window: s.window,
        closing: matches!(s.edit.closing, Some(Closing::Window)),
    })
}

fn take_snap(rt: &mut Rt, restored: Option<RestoredSnap>) -> Result<Snap, String> {
    check_invariants(rt)?;
    let order = rt.state.windows.order.clone();
    let focused = rt.state.windows.focused.clone();
    let mut wins = Vec::with_capacity(order.len());
    for key in &order {
        wins.push(snapshot_window_at(rt, key)?);
    }
    Ok(Snap {
        wins,
        order,
        focused,
        restored,
    })
}

// ---- Accessibility tree helpers ---------------------------------------------------------------

fn a11y_node<'a>(v: &'a rune_json::Value, wanted: &str) -> Option<&'a rune_json::Value> {
    match v {
        rune_json::Value::Object(pairs) => {
            if pairs
                .iter()
                .any(|(k, val)| k == "key" && val.as_str() == Some(wanted))
            {
                return Some(v);
            }
            pairs.iter().find_map(|(_, val)| a11y_node(val, wanted))
        }
        rune_json::Value::Array(items) => items.iter().find_map(|it| a11y_node(it, wanted)),
        _ => None,
    }
}

fn a11y_has_state(v: &rune_json::Value, state: &str) -> bool {
    match v {
        rune_json::Value::Object(pairs) => pairs.iter().any(|(k, val)| {
            k == "states"
                && val
                    .as_array()
                    .is_some_and(|items| items.iter().any(|s| s.as_str() == Some(state)))
        }),
        _ => false,
    }
}

fn a11y_clean(rt: &mut Rt, key: &str, context: &str) -> Result<(), String> {
    with_runtime(rt, key, |wrt| -> Result<(), String> {
        let issues = wrt.a11y_audit();
        if issues.is_empty() {
            return Ok(());
        }
        let found: Vec<String> = issues
            .iter()
            .map(|i| {
                format!(
                    "{} key={:?} role={} detail={}",
                    i.rule, i.key, i.role, i.detail
                )
            })
            .collect();
        Err(format!("a11y audit with the {context} open: {found:?}"))
    })?
}

fn check_checked_rows(
    rt: &mut Rt,
    focused: &str,
    keys: &[String],
    prefix: &str,
) -> Result<(), String> {
    with_runtime(rt, focused, |wrt| -> Result<(), String> {
        let json = wrt.accessibility_json();
        for k in keys {
            let want = k == focused;
            let id = format!("{prefix}{k}");
            let node = a11y_node(&json, &id)
                .ok_or_else(|| format!("menu row {id} is missing from the accessibility tree"))?;
            let got = a11y_has_state(node, "checked");
            if got != want {
                return Err(format!("menu row {id} checked={got}, expected {want}"));
            }
        }
        Ok(())
    })?
}

// ---- The actions -------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    NewWindow,
    OpenInFocused { doc: u8 },
    FocusWindow { idx: u8 },
    RotateInFocused,
    ToggleSidebarInFocused,
    ToggleVerticalInFocused,
    GoToPageInFocused,
    MoveTabToNewWindow,
    MoveTabToWindow { target: u8 },
    DragTabToWindowSlot { target: u8, slot: u8, cancel: bool },
    UndoInFocused,
    CloseWindow { idx: u8 },
    CloseAnswer { discard: bool },
    SessionRoundTrip,
    CheckMenusAndA11y,
}

fn run_session_roundtrip(rt: &mut Rt, bug: Option<&str>) -> Result<RestoredSnap, String> {
    let order = rt.state.windows.order.clone();
    for (i, key) in order.iter().enumerate() {
        let geom = session_geom(i);
        let sidebar = i % 2 == 0;
        with_key(rt, key, |s, _| {
            s.window = Some(geom);
            s.sidebar = sidebar;
            let n = s.tabs.len();
            s.active = if n == 0 { 0 } else { (i + 1) % n };
        })?;
    }
    for key in &order {
        settle_key(rt, key, 1)?;
    }
    let sess = rt.state.session();
    for key in &order {
        let other = with_key(rt, key, |s, _| s.session())?;
        if other != sess {
            return Err(format!(
                "session snapshot from window {key} differs from the primary's"
            ));
        }
    }
    let state_dir = rt
        .state
        .dirs
        .as_ref()
        .map(|d| d.state().to_path_buf())
        .ok_or("the app has no state folder")?;
    let mut to_save = sess;
    // Exercise non-zero page_offset restoration across both the primary and secondary windows.
    const PRIMARY_OFFSET: f32 = 0.017;
    const PEER_OFFSET: f32 = 0.5;
    if let Some(t) = to_save.tabs.get_mut(to_save.active) {
        t.page = 0;
        t.page_offset = PRIMARY_OFFSET;
        t.fit = "width".into();
    }
    for (wi, w) in to_save.windows.iter_mut().enumerate() {
        if let Some(t) = w.tabs.get_mut(w.active) {
            t.page = 0;
            t.page_offset = if wi % 2 == 0 { PEER_OFFSET } else { PRIMARY_OFFSET };
            t.fit = "width".into();
        }
    }
    if bug == Some(BUG_DROPS_WINDOWS) {
        to_save.windows.clear();
    }
    session::save(&state_dir, &to_save).map_err(|e| format!("session save: {e}"))?;
    let loaded =
        session::load_for_launch(&state_dir).ok_or("session load_for_launch returned nothing")?;
    if let Some(t) = loaded.tabs.get(loaded.active)
        && (t.page_offset - PRIMARY_OFFSET).abs() > 1e-4
    {
        return Err(format!(
            "primary session page_offset {} did not round-trip {PRIMARY_OFFSET}",
            t.page_offset
        ));
    }
    let expected_peer_offsets: Vec<f32> = loaded
        .windows
        .iter()
        .enumerate()
        .map(|(wi, _)| if wi % 2 == 0 { PEER_OFFSET } else { PRIMARY_OFFSET })
        .collect();
    for (wi, (w, &want)) in loaded.windows.iter().zip(&expected_peer_offsets).enumerate() {
        if let Some(t) = w.tabs.get(w.active)
            && (t.page_offset - want).abs() > 1e-4
        {
            return Err(format!(
                "peer window {wi} session page_offset {} did not round-trip {want}",
                t.page_offset
            ));
        }
    }
    let primary_paths: Vec<PathBuf> = loaded.tabs.iter().map(|t| t.path.clone()).collect();
    let extra = loaded.windows.clone();
    let loaded_active = loaded.active;
    let loaded_sidebar = loaded.sidebar;
    let loaded_layout = loaded.tab_layout;
    let loaded_window = loaded.window;
    let saved_windows = loaded.windows.len();

    let built = reader_desktop::build_headless_app(WINDOW);
    let mut fresh = built.headless_runtime(WINDOW, Env::new(false, 1.0));
    fresh.frame(FRAME);
    fresh.update(|s, _| {
        for p in &primary_paths {
            s.open_path(p.clone());
        }
        if !s.tabs.is_empty() {
            s.active = loaded_active.min(s.tabs.len() - 1);
        }
        s.sidebar = loaded_sidebar;
        s.tab_layout = loaded_layout;
        s.window = loaded_window;
        s.windows.pending_restore = extra;
    });
    fresh.frame(0.0);
    fresh.frame(FRAME);
    fresh.frame(FRAME);
    let peer_keys: Vec<String> = fresh
        .shared_window_keys()
        .into_iter()
        .filter(|k| *k != PRIMARY_KEY)
        .map(str::to_string)
        .collect();
    for k in &peer_keys {
        let _ = fresh.with_window(k, |w| {
            w.invalidate();
            for _ in 0..4 {
                w.frame(FRAME);
            }
        });
    }
    let fresh_order = fresh.state.windows.order.clone();
    let mut wins = Vec::with_capacity(fresh_order.len());
    for (idx, key) in fresh_order.iter().enumerate() {
        let rw = with_key(&mut fresh, key, |s, _| -> Result<RestoredWin, String> {
            let tab = s
                .tabs
                .get(s.active)
                .ok_or_else(|| format!("restored window {key} has no active tab"))?;
            if tab.doc.is_none() {
                return Err(format!("restored window {key} active tab did not load"));
            }
            let vh = s.viewport[1].max(1.0);
            let vis = tab.view.layout.range(tab.view.scroll[1], tab.view.scroll[1] + vh);
            if vis.is_empty() {
                return Err(format!(
                    "restored window {key} has empty visible page range at scroll {:?} viewport {:?} placed={} pages={}",
                    tab.view.scroll, s.viewport, tab.view.placed, tab.view.layout.len()
                ));
            }
            if let Some(&want) = idx.checked_sub(1).and_then(|i| expected_peer_offsets.get(i))
                && tab.view.scroll[1] <= 0.0
            {
                return Err(format!(
                    "restored peer window {key} lost non-zero page_offset {want}: scroll_y={}",
                    tab.view.scroll[1]
                ));
            }
            Ok(RestoredWin {
                tabs: s.tabs.iter().map(|t| file_name_str(&t.path)).collect(),
                active: s.active,
                sidebar: s.sidebar,
                vertical: s.tab_layout.vertical,
                window: s.window,
            })
        })??;
        wins.push(rw);
    }
    Ok(RestoredSnap {
        wins,
        same_sessions: true,
        saved_windows,
    })
}

fn apply(rt: &mut Rt, action: &Action, bug: Option<&str>, dir: &Path) -> Result<Snap, String> {
    let mut restored = None;
    match action {
        Action::NewWindow => {
            let focused = rt.state.windows.focused.clone();
            let before = rt.state.windows.order.clone();
            with_key(rt, &focused, |s, tx| {
                if let Some(c) = commands::by_id("new-window") {
                    c.run(s, tx);
                }
            })?;
            if let Some(new_key) = rt
                .state
                .windows
                .order
                .iter()
                .find(|k| !before.contains(k))
                .cloned()
            {
                settle_key(rt, &new_key, 1)?;
            }
        }
        Action::OpenInFocused { doc } => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let fault = bug == Some(BUG_ROUTES) && first != focused;
            let target = if fault { first } else { focused };
            let path = dir.join(NAMES[*doc as usize]);
            let focus_key = with_key(rt, &target, |s, tx| {
                s.windows.focused = target.clone();
                windows::open_paths_in_focused(s, std::slice::from_ref(&path), tx)
            })?;
            settle_key(rt, &target, 2)?;
            if focus_key != target && rt.state.windows.contains(&focus_key) {
                settle_key(rt, &focus_key, 1)?;
            }
        }
        Action::FocusWindow { idx } => {
            let keys = rt.state.windows.order.clone();
            let target = keys
                .get(*idx as usize)
                .cloned()
                .ok_or("focus target index out of range")?;
            let old = rt.state.windows.focused.clone();
            with_key(rt, &old, |s, tx| windows::focus(s, &target, tx))?;
            if rt.focused_window_key() != Some(target.as_str()) {
                return Err(format!(
                    "focused_window_key() is {:?} after focusing {target}",
                    rt.focused_window_key()
                ));
            }
            if rt.state.windows.focused != target {
                return Err(format!(
                    "app focused window is {} after focusing {target}",
                    rt.state.windows.focused
                ));
            }
            settle_key(rt, &target, 1)?;
        }
        Action::RotateInFocused => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            with_key(rt, &runner, |s, tx| {
                if let Some(c) = commands::by_id("rotate-right") {
                    c.run(s, tx);
                }
            })?;
            settle_key(rt, &runner, 1)?;
        }
        Action::ToggleSidebarInFocused => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            with_key(rt, &runner, |s, tx| {
                if let Some(c) = commands::by_id("toggle-sidebar") {
                    c.run(s, tx);
                }
            })?;
            settle_key(rt, &runner, 1)?;
        }
        Action::ToggleVerticalInFocused => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            with_key(rt, &runner, |s, tx| {
                if let Some(c) = commands::by_id("toggle-vertical-tabs") {
                    c.run(s, tx);
                }
            })?;
            settle_key(rt, &runner, 2)?;
        }
        Action::DragTabToWindowSlot { target, slot, cancel } => {
            let src_key = rt.state.windows.focused.clone();
            let order = rt.state.windows.order.clone();
            let dst_key = order
                .get(*target as usize)
                .cloned()
                .ok_or("drag target index out of range")?;
            // Place all live windows cleanly side by side (non-overlapping) for the drag, then
            // restore their original saved geometry so the model's geometry invariant stays exact.
            let mut saved_geoms = Vec::with_capacity(order.len());
            for (i, k) in order.iter().enumerate() {
                let prev = with_key(rt, k, |s, _| {
                    let prev = s.window;
                    s.window = Some(SavedWindow {
                        position: (i as i32 * 1300, 0),
                        size: (WINDOW.0 as u32, WINDOW.1 as u32),
                        scale: 1.0,
                        maximized: false,
                    });
                    s.windows.current_live_placement = None;
                    prev
                })?;
                saved_geoms.push((k.clone(), prev));
                settle_key(rt, k, 2)?;
            }
            let src_idx = order.iter().position(|k| *k == src_key).unwrap();
            let dst_idx = order.iter().position(|k| *k == dst_key).unwrap();
            let dx_win = (dst_idx as f32 - src_idx as f32) * 1300.0;

            let tab_id = with_key(rt, &src_key, |s, _| s.tab().map(|t| t.id))?
                .ok_or("no active tab to drag")?;
            let src_rect = with_runtime(rt, &src_key, |wrt| {
                wrt.presented(&format!("t-{tab_id}")).map(|p| p.0)
            })?
            .ok_or_else(|| format!("source tab t-{tab_id} not presented in {src_key}"))?;

            let (dst_vertical, dst_ids, dst_strip) = with_key(rt, &dst_key, |s, _| {
                (
                    s.tab_layout.vertical,
                    s.tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
                    s.windows.current_strip_geom.borrow().strip,
                )
            })?;
            let dst_rects: Vec<[f32; 4]> = with_runtime(rt, &dst_key, |wrt| {
                dst_ids
                    .iter()
                    .filter_map(|id| wrt.presented(&format!("t-{id}")).map(|p| p.0))
                    .collect()
            })?;

            let want_slot = (*slot as usize).min(dst_rects.len());
            let dst_local = if dst_rects.is_empty() {
                let sr = dst_strip.unwrap_or([120.0, 0.0, 400.0, 36.0]);
                [sr[0] + 40.0, sr[1] + 18.0]
            } else if want_slot < dst_rects.len() {
                let r = dst_rects[want_slot];
                if dst_vertical {
                    [r[0] + r[2] * 0.4, r[1] + r[3] * 0.2]
                } else {
                    [r[0] + r[2] * 0.2, r[1] + r[3] * 0.5]
                }
            } else {
                let r = *dst_rects.last().unwrap();
                if dst_vertical {
                    [r[0] + r[2] * 0.4, r[1] + r[3] * 0.85]
                } else {
                    [r[0] + r[2] * 0.85, r[1] + r[3] * 0.5]
                }
            };

            let sx = src_rect[0] + src_rect[2] * 0.35;
            let sy = src_rect[1] + src_rect[3] * 0.5;
            let tx_pt = dx_win + dst_local[0];
            let ty_pt = dst_local[1];

            with_runtime(rt, &src_key, |wrt| {
                wrt.pointer_move(sx, sy);
                wrt.pointer_down(sx, sy);
                wrt.frame(FRAME);
                wrt.pointer_move(tx_pt, ty_pt);
                wrt.frame(FRAME);
            })?;
            settle_key(rt, &dst_key, 2)?;

            let has_ghost = with_runtime(rt, &dst_key, |wrt| wrt.find("tab-transfer-ghost").is_some())?;
            if !has_ghost {
                return Err(format!(
                    "missing live ghost tab in {dst_key} (vertical={dst_vertical}) for slot {want_slot}"
                ));
            }
            let got_slot = with_key(rt, &dst_key, |s, _| s.tab_drag.incoming_slot())?;
            if !dst_rects.is_empty() && got_slot != Some(want_slot) {
                return Err(format!(
                    "incoming_slot in {dst_key} (vertical={dst_vertical}) is {got_slot:?}, expected Some({want_slot})"
                ));
            }

            if *cancel {
                with_runtime(rt, &src_key, |wrt| {
                    wrt.key(reader_desktop::rune::KeyEvent {
                        key: reader_desktop::rune::Key::Escape,
                        mods: reader_desktop::rune::Mods::default(),
                    });
                    wrt.frame(FRAME);
                    wrt.pointer_up(tx_pt, ty_pt);
                    wrt.frame(FRAME);
                })?;
                settle_key(rt, &dst_key, 2)?;
                let ghost_left = with_runtime(rt, &dst_key, |wrt| wrt.find("tab-transfer-ghost").is_some())?;
                let slot_left = with_key(rt, &dst_key, |s, _| s.tab_drag.incoming_slot())?;
                if ghost_left || slot_left.is_some() {
                    return Err(format!("ghost or incoming slot survived Escape cancel in {dst_key}"));
                }
            } else if bug == Some(BUG_DROP_APPENDS) {
                with_runtime(rt, &src_key, |wrt| {
                    wrt.update(|s, tx| {
                        windows::cancel_transfer(s);
                        windows::move_tab_to_window(s, tab_id, &dst_key, tx);
                    });
                    wrt.pointer_up(tx_pt, ty_pt);
                    wrt.frame(FRAME);
                })?;
            } else {
                with_runtime(rt, &src_key, |wrt| {
                    wrt.pointer_up(tx_pt, ty_pt);
                    wrt.frame(FRAME);
                })?;
            }

            if !*cancel
                && rt.state.windows.contains(PRIMARY_KEY)
                && rt.state.tabs.is_empty()
                && rt.state.windows.order.len() > 1
            {
                let _ = rt.request_close();
            }
            for (k, prev) in saved_geoms {
                if rt.state.windows.contains(&k) {
                    with_key(rt, &k, |s, _| {
                        s.window = prev;
                        s.windows.current_live_placement = None;
                    })?;
                    settle_key(rt, &k, 2)?;
                }
            }
            if rt.state.windows.contains(&dst_key) {
                let ghost_left = with_runtime(rt, &dst_key, |wrt| wrt.find("tab-transfer-ghost").is_some())?;
                let slot_left = with_key(rt, &dst_key, |s, _| s.tab_drag.incoming_slot())?;
                if ghost_left || slot_left.is_some() {
                    return Err(format!("ghost or incoming slot lingered after drop in {dst_key}"));
                }
            }
        }
        Action::GoToPageInFocused => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            settle_key(rt, &runner, 1)?;
            with_key(rt, &runner, |s, _| s.go_to_page(1, None))?;
            settle_key(rt, &runner, 2)?;
        }
        Action::MoveTabToNewWindow => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first.clone()
            } else {
                focused
            };
            let before = rt.state.windows.order.clone();
            with_key(rt, &runner, |s, tx| {
                if let Some(c) = commands::by_id("move-tab-to-new-window") {
                    c.run(s, tx);
                }
            })?;
            if let Some(new_key) = rt
                .state
                .windows
                .order
                .iter()
                .find(|k| !before.contains(k))
                .cloned()
            {
                settle_key(rt, &new_key, 2)?;
            }
            if rt.state.windows.contains(&runner) {
                settle_key(rt, &runner, 1)?;
            }
        }
        Action::MoveTabToWindow { target } => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            let target_key = rt
                .state
                .windows
                .order
                .get(*target as usize)
                .cloned()
                .ok_or("move target index out of range")?;
            with_key(rt, &runner, |s, tx| {
                menu::pick(s, &format!("move-win-{target_key}"), tx);
            })?;
            // Headless runtimes do not drain the primary window's own close request from tx:
            // complete it here when moving its only tab left the primary empty.
            if rt.state.windows.contains(PRIMARY_KEY)
                && rt.state.tabs.is_empty()
                && rt.state.windows.order.len() > 1
            {
                let _ = rt.request_close();
            }
            if rt.state.windows.contains(&target_key) {
                settle_key(rt, &target_key, 1)?;
            }
            if rt.state.windows.contains(&runner) {
                settle_key(rt, &runner, 1)?;
            }
        }
        Action::UndoInFocused => {
            let focused = rt.state.windows.focused.clone();
            let first = rt
                .state
                .windows
                .order
                .first()
                .cloned()
                .ok_or("no open windows")?;
            let runner = if bug == Some(BUG_ROUTES) && first != focused {
                first
            } else {
                focused
            };
            with_key(rt, &runner, |s, tx| {
                if let Some(c) = commands::by_id("undo") {
                    c.run(s, tx);
                }
            })?;
            settle_key(rt, &runner, 1)?;
        }
        Action::CloseWindow { idx } => {
            let keys = rt.state.windows.order.clone();
            let key = keys
                .get(*idx as usize)
                .cloned()
                .ok_or("close window index out of range")?;
            if key == PRIMARY_KEY {
                let _ = rt.request_close();
            } else {
                let _ = rt.request_close_window(&key);
            }
        }
        Action::CloseAnswer { discard } => {
            let keys = rt.state.windows.order.clone();
            let mut found = None;
            for k in &keys {
                if with_key(rt, k, |s, _| {
                    matches!(s.edit.closing, Some(Closing::Window))
                })? {
                    if found.is_some() {
                        return Err("more than one window shows the closing prompt".into());
                    }
                    found = Some(k.clone());
                }
            }
            let key = found.ok_or("no window shows the closing prompt")?;
            if !discard {
                with_key(rt, &key, |s, tx| edit::settle(s, None, tx))?;
            } else if key == PRIMARY_KEY {
                let mut guard = 0;
                loop {
                    if !rt.state.windows.contains(PRIMARY_KEY) {
                        break;
                    }
                    let closing_now = with_key(rt, PRIMARY_KEY, |s, _| {
                        matches!(s.edit.closing, Some(Closing::Window))
                    })?;
                    if closing_now {
                        with_key(rt, PRIMARY_KEY, |s, tx| edit::settle(s, Some(false), tx))?;
                    } else {
                        let _ = rt.request_close();
                        break;
                    }
                    guard += 1;
                    if guard > 16 {
                        return Err(
                            "discarding unsaved changes did not close the primary window".into(),
                        );
                    }
                }
                if rt.state.windows.contains(PRIMARY_KEY) {
                    return Err("primary window stayed open after discarding its changes".into());
                }
            } else {
                let mut guard = 0;
                loop {
                    if !rt.state.windows.contains(&key) {
                        break;
                    }
                    let stepped = with_key(rt, &key, |s, tx| {
                        if matches!(s.edit.closing, Some(Closing::Window)) {
                            edit::settle(s, Some(false), tx);
                            true
                        } else {
                            false
                        }
                    })?;
                    if !stepped {
                        return Err(format!("window {key} has no closing prompt left to answer"));
                    }
                    if rt.state.windows.contains(&key) {
                        let closing_now = with_key(rt, &key, |s, _| {
                            matches!(s.edit.closing, Some(Closing::Window))
                        })?;
                        if !closing_now {
                            settle_key(rt, &key, 1)?;
                            if rt.state.windows.contains(&key) {
                                return Err(format!(
                                    "window {key} stayed open after discarding its changes"
                                ));
                            }
                        }
                    }
                    guard += 1;
                    if guard > 16 {
                        return Err(format!(
                            "discarding unsaved changes did not close window {key}"
                        ));
                    }
                }
            }
        }
        Action::SessionRoundTrip => {
            restored = Some(run_session_roundtrip(rt, bug)?);
        }
        Action::CheckMenusAndA11y => {
            let focused = rt.state.windows.focused.clone();
            let keys = rt.state.windows.order.clone();
            if !cfg!(target_os = "macos") {
                with_key(rt, &focused, |s, _| -> Result<(), String> {
                    let rows = menu::popup(s);
                    let window_row = rows
                        .iter()
                        .find_map(|r| match r {
                            Row::Item(it) if it.item_id() == "Window" => Some(it),
                            _ => None,
                        })
                        .ok_or_else(|| "popup has no Window submenu".to_string())?;
                    let subs = window_row.children();
                    let move_row = subs
                        .iter()
                        .find_map(|r| match r {
                            Row::Item(it) if it.item_id() == "move-tab-to-window" => Some(it),
                            _ => None,
                        })
                        .ok_or_else(|| "Window submenu has no move-tab-to-window".to_string())?;
                    let mut move_targets = HashSet::new();
                    for r in move_row.children() {
                        if let Row::Item(it) = r
                            && let Some(k) = it.item_id().strip_prefix("move-win-")
                        {
                            move_targets.insert(k.to_string());
                        }
                    }
                    for k in &keys {
                        if k != &focused && !move_targets.contains(k) {
                            return Err(format!("Window submenu misses move-win-{k}"));
                        }
                    }
                    let mut focus_rows = HashSet::new();
                    for r in subs {
                        if let Row::Item(it) = r
                            && let Some(k) = it.item_id().strip_prefix("focus-win-")
                        {
                            focus_rows.insert(k.to_string());
                        }
                    }
                    for k in &keys {
                        if !focus_rows.contains(k) {
                            return Err(format!("Window submenu misses focus-win-{k}"));
                        }
                    }
                    own_menu::open(
                        s,
                        "Main menu",
                        rows,
                        own_menu::At::Under("app-menu".into()),
                        |s: &mut App, picked: &str, tx: &mut Tx| menu::pick(s, picked, tx),
                    );
                    own_menu::show_sub(s, "Window");
                    Ok(())
                })??;
                settle_key(rt, &focused, 3)?;
                check_checked_rows(rt, &focused, &keys, "own-menu-focus-win-")?;
                with_key(rt, &focused, |s, _| own_menu::close(s))?;
                settle_key(rt, &focused, 1)?;
            }
            with_key(rt, &focused, |s, tx| windows::open_switch_picker(s, tx))?;
            settle_key(rt, &focused, 3)?;
            a11y_clean(rt, &focused, "switch picker")?;
            check_checked_rows(rt, &focused, &keys, "own-menu-")?;
            with_key(rt, &focused, |s, _| own_menu::close(s))?;
            settle_key(rt, &focused, 1)?;
        }
    }
    take_snap(rt, restored)
}

// ---- The host ----------------------------------------------------------------------------------

pub struct MultiWindowHost;

impl Host for MultiWindowHost {
    type App = Desktop;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        for (name, bytes) in fixtures() {
            std::fs::write(dir.join(name), bytes)
                .map_err(|e| Failure::assert("fixture", e.to_string()))?;
        }
        let setup_dir = dir.clone();
        let app = Desktop::start(dir)?;
        app.run(move |rt| {
            rt.state.open_path(setup_dir.join(NAMES[0]));
            settle(rt);
            if rt.state.tabs.first().is_none_or(|t| t.doc.is_none()) {
                for _ in 0..200 {
                    rt.frame(FRAME);
                    if rt.state.tabs.first().is_some_and(|t| t.doc.is_some()) {
                        break;
                    }
                    std::thread::yield_now();
                }
            }
            if rt.state.tabs.len() != 1 || rt.state.tabs[0].doc.is_none() {
                return Err("alpha.pdf did not open into a loaded tab".into());
            }
            rt.invalidate();
            rt.frame(FRAME);
            rt.frame(FRAME);
            Ok(super::Snap::default())
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let bug = ctx.bug.clone();
        let dir = app.dir.clone();
        run_snap(app, move |rt| apply(rt, &action, bug.as_deref(), &dir))
            .map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &Desktop, _ctx: &HostCtx) -> Option<Snap> {
        run_snap(app, |rt| take_snap(rt, None)).ok()
    }
}

fn run_snap<F>(app: &Desktop, f: F) -> Result<Snap, String>
where
    F: FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    app.run(move |rt| {
        let out = f(rt)?;
        let _ = tx.send(out);
        Ok(super::Snap::default())
    })?;
    rx.recv()
        .map_err(|e| format!("multi-window host reply dropped: {e}"))
}

// ---- The reference model -----------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelTab {
    doc: u8,
    id: Option<u64>,
    dirty: bool,
    can_undo: bool,
    page: usize,
}

impl ModelTab {
    fn name(&self) -> &'static str {
        NAMES[self.doc as usize]
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelWin {
    key: String,
    tabs: Vec<ModelTab>,
    active: usize,
    sidebar: bool,
    vertical: bool,
    window: Option<SavedWindow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Model {
    wins: Vec<ModelWin>,
    focused: usize,
    closing: Option<usize>,
    next_seq: u64,
}

impl Model {
    fn initial() -> Model {
        Model {
            wins: vec![ModelWin {
                key: PRIMARY_KEY.to_string(),
                tabs: vec![ModelTab {
                    doc: 0,
                    id: None,
                    dirty: false,
                    can_undo: false,
                    page: 0,
                }],
                active: 0,
                sidebar: false,
                vertical: false,
                window: None,
            }],
            focused: 0,
            closing: None,
            next_seq: 2,
        }
    }

    fn keys(&self) -> Vec<String> {
        self.wins.iter().map(|w| w.key.clone()).collect()
    }

    fn focused_key(&self) -> String {
        self.wins[self.focused].key.clone()
    }

    fn focused_win(&self) -> &ModelWin {
        &self.wins[self.focused]
    }

    fn remove_win(&mut self, idx: usize) {
        self.wins.remove(idx);
        if self.focused > idx {
            self.focused -= 1;
        } else if self.focused == idx {
            self.focused = 0;
        }
        self.closing = None;
    }
}

pub struct MultiWindow;

fn fail(name: &str, msg: impl std::fmt::Display) -> Failure {
    Failure::assert(name, msg.to_string())
}

impl Test for MultiWindow {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Multiple peer windows driven through the real app on Rune's headless Runtime: opening, focusing, per-window command routing, moving tabs between windows and tearing out, dirty/undo/page preservation, clean and unsaved-changes closing (including the primary window), full session save/load/restore, Window menu and switch picker, and a11y".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG_ROUTES.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MultiWindowHost)
    }

    fn state(&self) -> Model {
        Model::initial()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m: &Model = w.state;
        let mut c = Vec::new();
        if m.closing.is_some() {
            c.push(Choice::exact(CloseAnswer { discard: true }).weight(3));
            c.push(Choice::exact(CloseAnswer { discard: false }).weight(2));
            return c;
        }
        if m.wins.len() < MAX_WINDOWS {
            c.push(Choice::exact(NewWindow).weight(if m.wins.len() == 1 { 10 } else { 3 }));
        }
        for doc in 0..4u8 {
            let name = NAMES[doc as usize];
            let exists = m
                .wins
                .iter()
                .any(|w| w.tabs.iter().any(|t| t.name() == name));
            c.push(Choice::exact(OpenInFocused { doc }).weight(if exists { 2 } else { 5 }));
        }
        if m.wins.len() > 1 {
            for idx in 0..m.wins.len() {
                if idx != m.focused {
                    c.push(Choice::exact(FocusWindow { idx: idx as u8 }).weight(4));
                }
            }
        }
        let fw = m.focused_win();
        if let Some(t) = fw.tabs.get(fw.active) {
            if !t.dirty && !t.can_undo {
                c.push(Choice::exact(RotateInFocused).weight(7));
            }
            if t.can_undo && t.dirty {
                c.push(Choice::exact(UndoInFocused).weight(6));
            }
            if t.page != 1 {
                c.push(Choice::exact(GoToPageInFocused).weight(4));
            }
        }
        if !fw.tabs.is_empty() {
            c.push(Choice::exact(ToggleSidebarInFocused).weight(6));
            c.push(Choice::exact(ToggleVerticalInFocused).weight(5));
        }
        if fw.tabs.len() >= 2 && m.wins.len() < MAX_WINDOWS {
            c.push(Choice::exact(MoveTabToNewWindow).weight(5));
        }
        if m.wins.len() >= 2 && !fw.tabs.is_empty() {
            for ti in 0..m.wins.len() {
                if ti != m.focused {
                    c.push(Choice::exact(MoveTabToWindow { target: ti as u8 }).weight(3));
                    let n = m.wins[ti].tabs.len();
                    for slot in 0..=n {
                        c.push(Choice::exact(DragTabToWindowSlot { target: ti as u8, slot: slot as u8, cancel: false }).weight(5));
                    }
                    c.push(Choice::exact(DragTabToWindowSlot { target: ti as u8, slot: 0, cancel: true }).weight(3));
                }
            }
        }
        if m.wins.len() >= 2 {
            for idx in 0..m.wins.len() {
                let dirty = m.wins[idx].tabs.iter().any(|t| t.dirty);
                c.push(
                    Choice::exact(CloseWindow { idx: idx as u8 }).weight(if dirty { 4 } else { 2 }),
                );
            }
        }
        if m.wins.len() >= 2 && m.wins.iter().all(|w| !w.tabs.is_empty()) {
            c.push(Choice::exact(SessionRoundTrip).weight(8));
        }
        if m.wins.len() >= 2 && !fw.tabs.is_empty() {
            c.push(Choice::exact(CheckMenusAndA11y).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, a: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &a {
            Action::NewWindow => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/state",
                        "new window while a close prompt is open",
                    ));
                }
                if m.wins.len() >= MAX_WINDOWS {
                    return Err(fail("multi-window/state", "new window past the cap"));
                }
                let geom = cascade(m.wins[m.focused].window);
                let vertical = m.wins[m.focused].vertical;
                let key = format!("win-{}", m.next_seq);
                m.next_seq += 1;
                m.wins.push(ModelWin {
                    key,
                    tabs: Vec::new(),
                    active: 0,
                    sidebar: false,
                    vertical,
                    window: geom,
                });
                m.focused = m.wins.len() - 1;
            }
            Action::OpenInFocused { doc } => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/state",
                        "open while a close prompt is open",
                    ));
                }
                if *doc >= 4 {
                    return Err(fail("multi-window/open", format!("unknown document {doc}")));
                }
                let name = NAMES[*doc as usize];
                if let Some(i) = m.wins[m.focused].tabs.iter().position(|t| t.name() == name) {
                    m.wins[m.focused].active = i;
                } else if let Some((wi, ti)) = m.wins.iter().enumerate().find_map(|(wi, win)| {
                    if wi == m.focused {
                        None
                    } else {
                        win.tabs
                            .iter()
                            .position(|t| t.name() == name)
                            .map(|ti| (wi, ti))
                    }
                }) {
                    m.wins[wi].active = ti;
                    m.focused = wi;
                } else {
                    let tabs = &mut m.wins[m.focused].tabs;
                    tabs.push(ModelTab {
                        doc: *doc,
                        id: None,
                        dirty: false,
                        can_undo: false,
                        page: 0,
                    });
                    let n = tabs.len();
                    m.wins[m.focused].active = n - 1;
                }
            }
            Action::FocusWindow { idx } => {
                let idx = *idx as usize;
                if idx >= m.wins.len() || idx == m.focused {
                    return Err(fail(
                        "multi-window/focus",
                        format!("bad focus target {idx}"),
                    ));
                }
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/focus",
                        "focus while a close prompt is open",
                    ));
                }
                m.focused = idx;
            }
            Action::RotateInFocused => {
                let w = &mut m.wins[m.focused];
                let at = w.active;
                let tab = w
                    .tabs
                    .get_mut(at)
                    .ok_or_else(|| fail("multi-window/rotate", "no active tab"))?;
                if tab.dirty || tab.can_undo {
                    return Err(fail(
                        "multi-window/rotate",
                        format!("tab {} is already edited", tab.name()),
                    ));
                }
                tab.dirty = true;
                tab.can_undo = true;
            }
            Action::UndoInFocused => {
                let w = &mut m.wins[m.focused];
                let at = w.active;
                let tab = w
                    .tabs
                    .get_mut(at)
                    .ok_or_else(|| fail("multi-window/undo", "no active tab"))?;
                if !tab.dirty || !tab.can_undo {
                    return Err(fail(
                        "multi-window/undo",
                        format!("tab {} has nothing to undo", tab.name()),
                    ));
                }
                tab.dirty = false;
                tab.can_undo = false;
            }
            Action::ToggleSidebarInFocused => {
                let w = &mut m.wins[m.focused];
                if w.tabs.is_empty() {
                    return Err(fail(
                        "multi-window/sidebar",
                        "no document in the focused window",
                    ));
                }
                w.sidebar = !w.sidebar;
            }
            Action::ToggleVerticalInFocused => {
                if m.closing.is_some() {
                    return Err(fail("multi-window/state", "toggle vertical while a close prompt is open"));
                }
                m.wins[m.focused].vertical = !m.wins[m.focused].vertical;
            }
            Action::DragTabToWindowSlot { target, slot, cancel } => {
                if m.closing.is_some() {
                    return Err(fail("multi-window/state", "drag tab while a close prompt is open"));
                }
                let ti = *target as usize;
                let fi = m.focused;
                if m.wins.len() < 2 || ti >= m.wins.len() || ti == fi {
                    return Err(fail("multi-window/drag", format!("bad drag target {target}")));
                }
                if m.wins[fi].tabs.is_empty() {
                    return Err(fail("multi-window/drag", "nothing to drag"));
                }
                if !*cancel {
                    let at = m.wins[fi].active;
                    let tab = m.wins[fi].tabs.remove(at);
                    if m.wins[fi].active >= m.wins[fi].tabs.len() {
                        m.wins[fi].active = m.wins[fi].tabs.len().saturating_sub(1);
                    } else if at < m.wins[fi].active {
                        m.wins[fi].active -= 1;
                    }
                    let pos = (*slot as usize).min(m.wins[ti].tabs.len());
                    m.wins[ti].tabs.insert(pos, tab);
                    m.wins[ti].active = pos;
                    let target_key = m.wins[ti].key.clone();
                    if m.wins[fi].tabs.is_empty() {
                        m.wins.remove(fi);
                        m.focused = m.wins.iter().position(|w| w.key == target_key)
                            .ok_or_else(|| fail("multi-window/drag", "target disappeared"))?;
                    } else {
                        m.focused = ti;
                    }
                }
            }
            Action::GoToPageInFocused => {
                let w = &mut m.wins[m.focused];
                let at = w.active;
                let tab = w
                    .tabs
                    .get_mut(at)
                    .ok_or_else(|| fail("multi-window/page", "no active tab"))?;
                if tab.page == 1 {
                    return Err(fail(
                        "multi-window/page",
                        format!("tab {} is already on page 2", tab.name()),
                    ));
                }
                tab.page = 1;
            }
            Action::MoveTabToNewWindow => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/state",
                        "move tab while a close prompt is open",
                    ));
                }
                if m.wins.len() >= MAX_WINDOWS {
                    return Err(fail("multi-window/move", "move to new window past the cap"));
                }
                let fi = m.focused;
                if m.wins[fi].tabs.len() < 2 {
                    return Err(fail("multi-window/move", "fewer than two tabs to tear out"));
                }
                let geom = cascade(m.wins[fi].window);
                let vertical = m.wins[fi].vertical;
                let at = m.wins[fi].active;
                let tab = m.wins[fi].tabs.remove(at);
                if m.wins[fi].active >= m.wins[fi].tabs.len() {
                    m.wins[fi].active = m.wins[fi].tabs.len().saturating_sub(1);
                } else if at < m.wins[fi].active {
                    m.wins[fi].active -= 1;
                }
                let key = format!("win-{}", m.next_seq);
                m.next_seq += 1;
                m.wins.push(ModelWin {
                    key,
                    tabs: vec![tab],
                    active: 0,
                    sidebar: false,
                    vertical,
                    window: geom,
                });
                m.focused = m.wins.len() - 1;
            }
            Action::MoveTabToWindow { target } => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/state",
                        "move tab while a close prompt is open",
                    ));
                }
                let ti = *target as usize;
                let fi = m.focused;
                if m.wins.len() < 2 || ti >= m.wins.len() || ti == fi {
                    return Err(fail(
                        "multi-window/move",
                        format!("bad move target {target}"),
                    ));
                }
                if m.wins[fi].tabs.is_empty() {
                    return Err(fail("multi-window/move", "nothing to move"));
                }
                let at = m.wins[fi].active;
                let tab = m.wins[fi].tabs.remove(at);
                if m.wins[fi].active >= m.wins[fi].tabs.len() {
                    m.wins[fi].active = m.wins[fi].tabs.len().saturating_sub(1);
                } else if at < m.wins[fi].active {
                    m.wins[fi].active -= 1;
                }
                m.wins[ti].tabs.push(tab);
                m.wins[ti].active = m.wins[ti].tabs.len() - 1;
                let target_key = m.wins[ti].key.clone();
                let emptied = m.wins[fi].tabs.is_empty();
                if emptied {
                    m.wins.remove(fi);
                    m.focused = m
                        .wins
                        .iter()
                        .position(|w| w.key == target_key)
                        .ok_or_else(|| fail("multi-window/move", "target disappeared"))?;
                } else {
                    m.focused = ti;
                }
            }
            Action::CloseWindow { idx } => {
                let idx = *idx as usize;
                if m.wins.len() < 2 || idx >= m.wins.len() {
                    return Err(fail(
                        "multi-window/close",
                        format!("bad close window index {idx}"),
                    ));
                }
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/close",
                        "close while a close prompt is open",
                    ));
                }
                if let Some(first) = m.wins[idx].tabs.iter().position(|t| t.dirty) {
                    m.wins[idx].active = first;
                    m.closing = Some(idx);
                } else {
                    m.remove_win(idx);
                }
            }
            Action::CloseAnswer { discard } => {
                let idx = m
                    .closing
                    .ok_or_else(|| fail("multi-window/close", "answer without a close prompt"))?;
                if !*discard {
                    m.closing = None;
                } else {
                    m.remove_win(idx);
                }
            }
            Action::SessionRoundTrip => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/session",
                        "session round trip while a close prompt is open",
                    ));
                }
                if m.wins.len() < 2 || m.wins.iter().any(|w| w.tabs.is_empty()) {
                    return Err(fail(
                        "multi-window/session",
                        "session round trip needs two windows with documents",
                    ));
                }
                for i in 0..m.wins.len() {
                    m.wins[i].window = Some(session_geom(i));
                    m.wins[i].sidebar = i % 2 == 0;
                    let n = m.wins[i].tabs.len();
                    m.wins[i].active = (i + 1) % n;
                }
            }
            Action::CheckMenusAndA11y => {
                if m.closing.is_some() {
                    return Err(fail(
                        "multi-window/menu",
                        "menu check while a close prompt is open",
                    ));
                }
                if m.wins.len() < 2 || m.focused_win().tabs.is_empty() {
                    return Err(fail(
                        "multi-window/menu",
                        "menu check needs two windows and a document",
                    ));
                }
            }
        }
        w.send(HOST, a);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let a: Action = sent.decode()?;
        let s: Snap = serde_json::from_value(reply).map_err(|e| fail("reply", e))?;
        let m = &mut *w.state;
        let keys = m.keys();
        if s.order != keys {
            return Err(fail(
                "multi-window/order",
                format!("live windows {:?}, the model {:?}", s.order, keys),
            ));
        }
        if s.focused != m.focused_key() {
            return Err(fail(
                "multi-window/focused",
                format!(
                    "focused window {:?}, the model {:?}",
                    s.focused,
                    m.focused_key()
                ),
            ));
        }
        if s.wins.len() != m.wins.len() {
            return Err(fail(
                "multi-window/windows",
                format!(
                    "{} live windows, the model has {}",
                    s.wins.len(),
                    m.wins.len()
                ),
            ));
        }
        let strict_page = match &a {
            Action::MoveTabToNewWindow => Some((m.wins.len() - 1, 0usize)),
            Action::MoveTabToWindow { .. } | Action::DragTabToWindowSlot { cancel: false, .. } => Some((m.focused, m.wins[m.focused].active)),
            Action::GoToPageInFocused => Some((m.focused, m.wins[m.focused].active)),
            _ => None,
        };
        let closing_idx = m.closing;
        for (i, (mw, sw)) in m.wins.iter_mut().zip(&s.wins).enumerate() {
            if sw.key != mw.key {
                return Err(fail(
                    "multi-window/order",
                    format!("window {i} is {:?}, the model {:?}", sw.key, mw.key),
                ));
            }
            if sw.closing != (closing_idx == Some(i)) {
                return Err(fail(
                    "multi-window/closing",
                    format!(
                        "window {} closing={}, model closing={}",
                        mw.key,
                        sw.closing,
                        closing_idx == Some(i)
                    ),
                ));
            }
            if sw.sidebar != mw.sidebar {
                return Err(fail(
                    "multi-window/sidebar",
                    format!(
                        "window {} sidebar={}, the model {}",
                        mw.key, sw.sidebar, mw.sidebar
                    ),
                ));
            }
            if sw.vertical != mw.vertical {
                return Err(fail(
                    "multi-window/vertical",
                    format!(
                        "window {} vertical={}, the model {}",
                        mw.key, sw.vertical, mw.vertical
                    ),
                ));
            }
            if sw.window != mw.window {
                return Err(fail(
                    "multi-window/geometry",
                    format!(
                        "window {} geometry {:?}, the model {:?}",
                        mw.key, sw.window, mw.window
                    ),
                ));
            }
            if sw.active != mw.active {
                return Err(fail(
                    "multi-window/active",
                    format!(
                        "window {} active tab {}, the model {}",
                        mw.key, sw.active, mw.active
                    ),
                ));
            }
            if sw.tabs.len() != mw.tabs.len() {
                let got: Vec<&str> = sw.tabs.iter().map(|t| t.path.as_str()).collect();
                let want: Vec<&str> = mw.tabs.iter().map(|t| t.name()).collect();
                return Err(fail(
                    "multi-window/tabs",
                    format!("window {} tabs {got:?}, the model {want:?}", mw.key),
                ));
            }
            for (j, (mt, st)) in mw.tabs.iter_mut().zip(&sw.tabs).enumerate() {
                if let Some(id) = mt.id {
                    if st.id != id {
                        return Err(fail(
                            "multi-window/tab-id",
                            format!("window {} tab {j} id {}, expected {id}", mw.key, st.id),
                        ));
                    }
                } else {
                    mt.id = Some(st.id);
                }
                if st.path != mt.name() {
                    return Err(fail(
                        "multi-window/path",
                        format!(
                            "window {} tab {j} is {:?}, the model {:?}",
                            mw.key,
                            st.path,
                            mt.name()
                        ),
                    ));
                }
                if st.dirty != mt.dirty {
                    return Err(fail(
                        "multi-window/dirty",
                        format!(
                            "window {} tab {} ({}) dirty={}, the model {}",
                            mw.key, j, st.path, st.dirty, mt.dirty
                        ),
                    ));
                }
                if st.can_undo != mt.can_undo {
                    return Err(fail(
                        "multi-window/undo",
                        format!(
                            "window {} tab {} ({}) can_undo={}, the model {}",
                            mw.key, j, st.path, st.can_undo, mt.can_undo
                        ),
                    ));
                }
                if strict_page == Some((i, j)) {
                    if st.page != mt.page {
                        return Err(fail(
                            "multi-window/page",
                            format!(
                                "window {} tab {} ({}) page {}, the model {}",
                                mw.key, j, st.path, st.page, mt.page
                            ),
                        ));
                    }
                } else {
                    mt.page = st.page;
                }
            }
        }
        if let Some(r) = &s.restored {
            if !r.same_sessions {
                return Err(fail(
                    "multi-window/session-snapshot",
                    "session snapshots differed between windows",
                ));
            }
            if r.saved_windows + 1 != m.wins.len() {
                return Err(fail(
                    "multi-window/session-windows",
                    format!(
                        "saved {} extra windows, expected {}",
                        r.saved_windows,
                        m.wins.len() - 1
                    ),
                ));
            }
            if r.wins.len() != m.wins.len() {
                return Err(fail(
                    "multi-window/session-windows",
                    format!(
                        "restored {} windows, expected {}",
                        r.wins.len(),
                        m.wins.len()
                    ),
                ));
            }
            for (i, (mw, rw)) in m.wins.iter().zip(&r.wins).enumerate() {
                let paths: Vec<String> = mw.tabs.iter().map(|t| t.name().to_string()).collect();
                if rw.tabs != paths {
                    return Err(fail(
                        "multi-window/session-tabs",
                        format!(
                            "restored window {i} tabs {:?}, the model {paths:?}",
                            rw.tabs
                        ),
                    ));
                }
                if rw.active != mw.active {
                    return Err(fail(
                        "multi-window/session-active",
                        format!(
                            "restored window {i} active {}, the model {}",
                            rw.active, mw.active
                        ),
                    ));
                }
                if rw.sidebar != mw.sidebar {
                    return Err(fail(
                        "multi-window/session-sidebar",
                        format!(
                            "restored window {i} sidebar {}, the model {}",
                            rw.sidebar, mw.sidebar
                        ),
                    ));
                }
                if rw.vertical != mw.vertical {
                    return Err(fail(
                        "multi-window/session-vertical",
                        format!(
                            "restored window {i} vertical {}, the model {}",
                            rw.vertical, mw.vertical
                        ),
                    ));
                }
                if rw.window != mw.window {
                    return Err(fail(
                        "multi-window/session-geometry",
                        format!(
                            "restored window {i} geometry {:?}, the model {:?}",
                            rw.window, mw.window
                        ),
                    ));
                }
            }
        } else if matches!(a, Action::SessionRoundTrip) {
            return Err(fail(
                "multi-window/session-roundtrip",
                "the action reported no restored session",
            ));
        }
        Ok(())
    }
}
