//! The pages grid and the pages sidebar through the real desktop app on Rune's headless
//! Runtime. In the grid, plain, Shift and Cmd/Ctrl clicks pick pages together and Esc clears the
//! selection: every selected visible page gets its own highlight inside the page, the highlights
//! follow the window's active focus colour and don't overlap, unselected pages have none, and the
//! selection strip shows exactly when something is selected. In the sidebar, hovering gap 0's
//! `+` above page 1 keeps its full height below the Pages | Outline header and inside the thumbs
//! viewport, its lower half stays clickable, and inserting a blank page there keeps gap 0
//! unclipped; the gaps after the first three rows have full-height, unclipped `+` buttons too.
//!
//! --plant-bug (`grid-selection-no-highlight`) redraws the grid with only the current page's
//! highlight before the check reads the last frame, as #793 did when non-current selected pages
//! omitted `sel-{i}`; the checks must fail. By --bug-name, `sidebar-gap0-clipped` moves gap 0's
//! `+` 10 pt up into the header, as #794's bottom-aligned top edge did; the checks must fail.

use super::{Desktop, FRAME, Rt, settle};
use crate::common;
use reader_desktop::chrome;
use reader_desktop::edit::{self, page_commands, pages};
use reader_desktop::rune::{Key, KeyEvent, Mods, PhysicalInput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-pages-ui";
const BUG: &str = "grid-selection-no-highlight";
const BUG_SIDEBAR_GAP0: &str = "sidebar-gap0-clipped";
const PDF: &str = "pages.pdf";
const PAGES: usize = 16;
const MAX_PAGES: usize = 20;

/// A small, deterministic sixteen-page PDF: blank pages of one size, each sharing an empty content
/// stream.
fn pdf16() -> Vec<u8> {
    let content = 3 + PAGES;
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..PAGES).map(|i| format!("{} 0 R", 3 + i)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {PAGES} >>", kids.join(" ")));
    for _ in 0..PAGES {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents {content} 0 R >>"));
    }
    objs.push("<< /Length 0 >>\nstream\n\nendstream".to_string());
    common::pdf(&objs)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    /// Pages per row: 4, 8 or 16 (grid view).
    SetGrid(u8),
    /// A plain click on visible grid page `p`.
    GridClick(usize),
    /// Shift+click on visible grid page `p`: the run from the anchor.
    GridShiftClick(usize),
    /// Cmd/Ctrl+click on visible grid page `p`: pick or unpick it.
    GridCmdClick(usize),
    /// Esc in the grid: clear the selection.
    GridEscape,
    /// The window gains or loses focus.
    SetWindowFocus(bool),
    /// Sidebar Pages: gap 0's `+` sits unclipped below the header and inside the thumbs
    /// viewport, keeps gap 0 hovered on its lower half, and opens Insert before page 1 there.
    SidebarCheckGap0,
    /// Sidebar Pages: Insert blank page from gap 0 adds one page and leaves gap 0 unclipped.
    SidebarInsertGap0,
    /// Sidebar Pages: the gap after visible row `i` has a full-height, unclipped `+`.
    SidebarCheckGapAfter(usize),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct SelSnap {
    path_ok: bool,
    exiting: bool,
    opacity: f32,
    border: Option<[f32; 4]>,
    fill_alpha: f32,
    rect: [f32; 4],
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PageSel {
    page: usize,
    sels: Vec<SelSnap>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    pages: usize,
    per_row: u8,
    selected: Vec<usize>,
    anchor: Option<usize>,
    count: usize,
    window_focused: bool,
    sidebar_pages: bool,
    pages_strip: bool,
    visible: Vec<usize>,
    clickable: Vec<usize>,
    page_sel: Vec<PageSel>,
    gap: Option<(usize, usize)>,
    gap_menu: Option<usize>,
    error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    pages: usize,
    per_row: u8,
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    window_focused: bool,
    sidebar_pages: bool,
}

pub(super) struct PagesUi;
pub(super) struct PagesUiHost;

fn snap_of(rt: &Rt) -> Result<Snap, String> {
    let s = &rt.state;
    let t = s.tab().ok_or("no tab")?;
    let elements = rt.elements();
    let mut visible = Vec::new();
    let mut clickable = Vec::new();
    for e in &elements {
        if e.exiting {
            continue;
        }
        let Some(key) = e.key.as_deref() else { continue };
        let Some(rest) = key.strip_prefix("page-") else { continue };
        let Ok(p) = rest.parse::<usize>() else { continue };
        let vis = e.visible;
        if vis[2] <= 0.5 || vis[3] <= 0.5 {
            continue;
        }
        visible.push(p);
        let (cx, cy) = (e.rect[0] + e.rect[2] * 0.5, e.rect[1] + e.rect[3] * 0.5);
        let in_window = cx >= 0.0 && cx <= super::WINDOW.0 && cy >= 0.0 && cy <= super::WINDOW.1;
        let in_shown = cx >= vis[0] && cx <= vis[0] + vis[2] && cy >= vis[1] && cy <= vis[1] + vis[3];
        let page_key = format!("page-{p}");
        let on_page = rt.element_at(cx, cy).is_some_and(|hit| hit.path().split('/').any(|seg| seg == page_key));
        if in_window && in_shown && on_page {
            clickable.push(p);
        }
    }
    visible.sort_unstable();
    visible.dedup();
    clickable.sort_unstable();
    clickable.dedup();
    let page_sel = visible
        .iter()
        .map(|&p| {
            let page_key = format!("page-{p}");
            let sel_key = format!("sel-{p}");
            let sels = elements
                .iter()
                .filter(|e| e.key.as_deref() == Some(sel_key.as_str()))
                .map(|e| SelSnap {
                    path_ok: e.path.split('/').any(|seg| seg == page_key),
                    exiting: e.exiting,
                    opacity: e.opacity,
                    border: e.border_color.map(|c| [c.r, c.g, c.b, c.a]),
                    fill_alpha: e.fill.a,
                    rect: e.rect,
                })
                .collect();
            PageSel { page: p, sels }
        })
        .collect();
    Ok(Snap {
        pages: t.view.layout.len(),
        per_row: t.view.layout.arrange.per_row,
        selected: t.edit.selected.iter().copied().collect(),
        anchor: t.edit.anchor,
        count: page_commands::count(s),
        window_focused: s.window_focused,
        sidebar_pages: pages::open(s),
        pages_strip: rt.presented("pages-strip").is_some(),
        visible,
        clickable,
        page_sel,
        gap: s.edit.gap,
        gap_menu: s.edit.gap_menu.as_ref().map(|m| m.gap),
        error: s.edit.error.clone(),
    })
}

/// The platform's primary shortcut modifier for Cmd/Ctrl+click: Cmd on macOS, Cmd+Ctrl
/// elsewhere (the same chord the app's commands use).
fn primary() -> Mods {
    if cfg!(target_os = "macos") { Mods { cmd: true, ..Mods::default() } } else { Mods { cmd: true, ctrl: true, ..Mods::default() } }
}

fn click_page(rt: &mut Rt, p: usize, mods: Mods) -> Result<(), String> {
    let key = format!("page-{p}");
    let (x, y) = rt.find(&key).ok_or_else(|| format!("{key} isn't visible"))?;
    rt.physical_with_fallback(PhysicalInput::Modifiers(mods), None);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(FRAME);
    rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
    // Well past the double-click interval before the next press.
    rt.frame(1.0);
    settle(rt);
    Ok(())
}

fn ensure_sidebar_pages(rt: &mut Rt) -> Result<(), String> {
    if !pages::open(&rt.state) {
        edit::show_panel(&mut rt.state, edit::Panel::Pages);
        rt.invalidate();
        settle(rt);
    }
    if !pages::open(&rt.state) {
        return Err("the pages sidebar didn't open".into());
    }
    Ok(())
}

/// Hover `p0/gap-before`, so gap 0's `+` shows, and check it sits whole below the Pages | Outline
/// header and inside the `thumbs` scroll viewport. Returns the `+` rect for the click checks.
fn gap0_plus(rt: &mut Rt, bug: Option<&str>) -> Result<[f32; 4], String> {
    ensure_sidebar_pages(rt)?;
    let (gap, _) = rt.presented("p0/gap-before").ok_or("p0/gap-before isn't presented")?;
    rt.pointer_move(gap[0] + gap[2] * 0.5, gap[1] + gap[3] * 0.5);
    rt.frame(FRAME);
    settle(rt);
    if rt.state.edit.gap != Some((0, 0)) {
        return Err(format!("hovering p0/gap-before left gap {:?}, not Some((0, 0))", rt.state.edit.gap));
    }
    let (header, _) = rt.presented("sidebar-switch").ok_or("sidebar-switch isn't presented")?;
    let (thumbs, _) = rt.presented("thumbs").ok_or("thumbs isn't presented")?;
    let (mut plus, _) = rt.presented("gap-plus").ok_or("gap-plus isn't presented")?;
    if bug == Some(BUG_SIDEBAR_GAP0) {
        // The pre-#794 layout bottom-aligned the 20 pt + in the 10 pt top edge row, so it
        // overhung 10 pt above the thumbs viewport into the Pages | Outline header.
        plus[1] -= 10.0;
    }
    let header_bottom = header[1] + header[3];
    let thumbs_top = thumbs[1];
    let thumbs_bottom = thumbs[1] + thumbs[3];
    if plus[3] < 19.5 {
        return Err(format!("gap 0 + has height {}, not at least 19.5 ({plus:?})", plus[3]));
    }
    if plus[1] < header_bottom - 0.5 {
        return Err(format!("gap 0 + top {} overlaps sidebar-switch bottom {header_bottom} (plus {plus:?}, header {header:?})", plus[1]));
    }
    if plus[1] < thumbs_top - 0.5 || plus[1] + plus[3] > thumbs_bottom + 0.5 {
        return Err(format!("gap 0 + ({}..{}) is clipped outside thumbs viewport ({thumbs_top}..{thumbs_bottom})", plus[1], plus[1] + plus[3]));
    }
    Ok(plus)
}

/// The lower half of gap 0's +, a little left of its centre: the thumbs' scroll bar overlays the
/// sidebar's right edge after its hover-reveal delay, and the + sits flush to that edge.
fn plus_lower(plus: [f32; 4]) -> (f32, f32) {
    (plus[0] + plus[2] * 0.25, plus[1] + plus[3] * 0.75)
}

/// Simulates #793 in the view: redraw with only the current page highlighted (if it's selected),
/// then put the real selection back without another frame, so the last frame's elements omit
/// the non-current selected pages' `sel-{i}` highlights while the app's state keeps them.
fn plant_grid_bug(rt: &mut Rt) -> Result<(), String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    let orig = tab.edit.selected.clone();
    let anchor = tab.edit.anchor;
    let cur = tab.view.vis.current;
    let buggy: BTreeSet<usize> = orig.contains(&cur).then_some(cur).into_iter().collect();
    if buggy == orig {
        return Ok(());
    }
    if let Some(t) = rt.state.tab_mut() {
        t.edit.selected = buggy;
    }
    rt.invalidate();
    rt.frame(FRAME);
    if let Some(t) = rt.state.tab_mut() {
        t.edit.selected = orig;
        t.edit.anchor = anchor;
    }
    Ok(())
}

fn apply(rt: &mut Rt, action: Action, bug: Option<&str>) -> Result<(), String> {
    match action {
        Action::SetGrid(n) => {
            if !matches!(n, 4 | 8 | 16) {
                return Err(format!("{n} pages per row isn't a grid"));
            }
            reader_desktop::arrange::set(&mut rt.state, n);
            if let Some(t) = rt.state.tab_mut() {
                t.view.flips.clear();
            }
            settle(rt);
        }
        Action::GridClick(p) => click_page(rt, p, Mods::default())?,
        Action::GridShiftClick(p) => click_page(rt, p, Mods { shift: true, ..Mods::default() })?,
        Action::GridCmdClick(p) => click_page(rt, p, primary())?,
        Action::GridEscape => {
            rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
            rt.frame(FRAME);
            settle(rt);
        }
        Action::SetWindowFocus(on) => {
            // Queue a preceding routed modifier event on focus regain to guard against
            // on_window_focus skipping the commit via tx.live_only().
            if on {
                rt.physical_with_fallback(PhysicalInput::Modifiers(Mods::default()), None);
            }
            rt.window_focus(on);
            rt.frame(FRAME);
            rt.frame(FRAME);
        }
        Action::SidebarCheckGap0 => {
            let plus = gap0_plus(rt, bug)?;
            let (cx, cy) = plus_lower(plus);
            rt.pointer_move(cx, cy);
            rt.frame(FRAME);
            settle(rt);
            if rt.state.edit.gap != Some((0, 0)) {
                return Err(format!("moving to the lower half ({cx}, {cy}) of gap 0 + {plus:?} left gap {:?}", rt.state.edit.gap));
            }
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(FRAME);
            rt.frame(1.0);
            settle(rt);
            if rt.state.edit.gap_menu.as_ref().map(|m| m.gap) != Some(0) {
                return Err(format!("clicking the lower half of gap 0 + gave menu {:?}, not gap 0", rt.state.edit.gap_menu.as_ref().map(|m| m.gap)));
            }
            rt.state.edit.gap_menu = None;
            rt.invalidate();
            settle(rt);
            if rt.state.edit.gap_menu.is_some() {
                return Err("gap 0's menu stayed open after closing".into());
            }
        }
        Action::SidebarInsertGap0 => {
            let before = rt.state.tab().map_or(0, |t| t.view.layout.len());
            let plus = gap0_plus(rt, bug)?;
            let (cx, cy) = plus_lower(plus);
            rt.pointer_move(cx, cy);
            rt.frame(FRAME);
            settle(rt);
            if rt.state.edit.gap != Some((0, 0)) {
                return Err(format!("moving to the lower half of gap 0 + left gap {:?}", rt.state.edit.gap));
            }
            rt.pointer_down(cx, cy);
            rt.pointer_up(cx, cy);
            rt.frame(FRAME);
            rt.frame(1.0);
            settle(rt);
            if rt.state.edit.gap_menu.as_ref().map(|m| m.gap) != Some(0) {
                return Err(format!("clicking gap 0 + gave menu {:?}, not gap 0", rt.state.edit.gap_menu.as_ref().map(|m| m.gap)));
            }
            rt.try_click("page-cmd-insert-blank-page").map_err(|e| format!("the gap 0 menu's Insert blank page: {e}"))?;
            rt.frame(1.0);
            settle(rt);
            let after = rt.state.tab().map_or(0, |t| t.view.layout.len());
            if after != before + 1 {
                return Err(format!("Insert blank page changed the page count from {before} to {after}"));
            }
            // Gap 0 must still sit unclipped after the page is in.
            gap0_plus(rt, bug)?;
        }
        Action::SidebarCheckGapAfter(i) => {
            if i > 2 {
                return Err(format!("row {i} isn't one of the visible sidebar rows"));
            }
            ensure_sidebar_pages(rt)?;
            let key = format!("p{i}/gap-after");
            let (gap, _) = rt.presented(&key).ok_or_else(|| format!("{key} isn't presented"))?;
            rt.pointer_move(gap[0] + gap[2] * 0.5, gap[1] + gap[3] * 0.5);
            rt.frame(FRAME);
            settle(rt);
            if rt.state.edit.gap != Some((i + 1, i)) {
                return Err(format!("hovering {key} left gap {:?}, not Some(({}, {i}))", rt.state.edit.gap, i + 1));
            }
            let (thumbs, _) = rt.presented("thumbs").ok_or("thumbs isn't presented")?;
            let (plus, _) = rt.presented("gap-plus").ok_or("gap-plus isn't presented")?;
            if plus[3] < 19.5 {
                return Err(format!("{key}'s + has height {}, not at least 19.5 ({plus:?})", plus[3]));
            }
            if plus[1] < thumbs[1] - 0.5 || plus[1] + plus[3] > thumbs[1] + thumbs[3] + 0.5 {
                return Err(format!("{key}'s + ({plus:?}) is clipped outside thumbs viewport {thumbs:?}"));
            }
        }
    }
    if bug == Some(BUG) {
        plant_grid_bug(rt)?;
    }
    Ok(())
}

/// Run `f` on the app's thread and bring back this suite's snapshot from the same quiet frame.
fn run_snap<F>(app: &Desktop, f: F) -> Result<Snap, String>
where
    F: FnOnce(&mut Rt) -> Result<(), String> + Send + 'static,
{
    let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let put = slot.clone();
    app.run(move |rt| {
        f(rt)?;
        let snap = snap_of(rt)?;
        *put.lock().unwrap() = Some(snap);
        Ok(super::snap(rt))
    })?;
    slot.lock().unwrap().take().ok_or_else(|| "no pages snapshot".to_string())
}

impl Host for PagesUiHost {
    type App = Desktop;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(PDF);
        std::fs::write(&path, pdf16()).map_err(|e| Failure::assert("fixture", e.to_string()))?;
        let app = Desktop::start(dir)?;
        run_snap(&app, move |rt| {
            rt.set_system_reduced_motion(true);
            rt.state.reduced_motion.set(true);
            rt.state.open_path(path);
            settle(rt);
            let Some(t) = rt.state.tab() else { return Err("the sixteen-page PDF didn't open".into()) };
            if t.doc.is_none() || t.view.layout.len() != PAGES {
                return Err(format!("the PDF should open with {PAGES} pages, has {}", t.view.layout.len()));
            }
            rt.set_system_reduced_motion(true);
            rt.state.reduced_motion.set(true);
            if rt.state.tab().is_some_and(|t| t.view.layout.arrange.per_row != 1) {
                reader_desktop::arrange::set(&mut rt.state, 1);
            }
            if let Some(t) = rt.state.tab_mut() {
                t.view.flips.clear();
            }
            settle(rt);
            if let Some(t) = rt.state.tab_mut() {
                t.view.flips.clear();
            }
            Ok(())
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let bug = ctx.bug.clone();
        run_snap(app, move |rt| apply(rt, action, bug.as_deref())).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &Desktop, _ctx: &HostCtx) -> Option<Snap> {
        run_snap(app, |_| Ok(())).ok()
    }
}

fn snapshot(w: &World<'_, Model>) -> Option<Snap> {
    w.snapshot(HOST).cloned().and_then(|v| serde_json::from_value(v).ok())
}

impl Test for PagesUi {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("The pages grid's multi-page selection (plain, Shift and Cmd/Ctrl clicks, Esc, active and inactive window colours, non-overlapping highlights, the selection strip) and the pages sidebar's gap 0 + button below the header and inside the thumbs viewport, clickable and surviving an Insert blank page".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PagesUiHost)
    }

    fn state(&self) -> Model {
        Model { pages: PAGES, per_row: 1, selected: BTreeSet::new(), anchor: None, window_focused: true, sidebar_pages: false }
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut out = Vec::new();
        for n in [4u8, 8, 16] {
            if m.per_row != n {
                out.push(Choice::exact(Action::SetGrid(n)).weight(3));
            }
        }
        if m.per_row >= 4 {
            let clickable: BTreeSet<usize> = snapshot(w).map(|s| s.clickable.into_iter().collect()).unwrap_or_else(|| (0..8).collect());
            for p in 0..8usize {
                if !clickable.contains(&p) {
                    continue;
                }
                out.push(Choice::exact(Action::GridClick(p)).weight(2));
                out.push(Choice::exact(Action::GridShiftClick(p)).weight(3));
                out.push(Choice::exact(Action::GridCmdClick(p)).weight(3));
            }
            out.push(Choice::exact(Action::GridEscape).weight(1));
        }
        out.push(Choice::exact(Action::SetWindowFocus(!m.window_focused)).weight(1));
        out.push(Choice::exact(Action::SidebarCheckGap0).weight(3));
        if m.pages < MAX_PAGES {
            out.push(Choice::exact(Action::SidebarInsertGap0).weight(3));
        }
        for i in 0..=2usize {
            out.push(Choice::exact(Action::SidebarCheckGapAfter(i)).weight(1));
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match action {
            Action::SetGrid(n) => m.per_row = n,
            Action::GridClick(p) => {
                m.selected = [p].into();
                m.anchor = Some(p);
            }
            Action::GridShiftClick(p) => {
                let a = m.anchor.unwrap_or(p);
                m.selected = (a.min(p)..=a.max(p)).collect();
            }
            Action::GridCmdClick(p) => {
                if !m.selected.remove(&p) {
                    m.selected.insert(p);
                }
                m.anchor = Some(p);
            }
            Action::GridEscape => m.selected.clear(),
            Action::SetWindowFocus(on) => m.window_focused = on,
            Action::SidebarCheckGap0 | Action::SidebarCheckGapAfter(_) => {
                m.sidebar_pages = true;
            }
            Action::SidebarInsertGap0 => {
                m.sidebar_pages = true;
                if m.pages < MAX_PAGES {
                    m.pages += 1;
                    m.selected = [0].into();
                    m.anchor = Some(0);
                }
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null)).map_err(|e| Failure::assert(HOST, format!("snapshot: {e}")))?;
        let m = &*w.state;
        let fail = |name: &str, what: String| Err(Failure::assert(name, format!("{what}; app: {snap:?}")));
        if let Some(e) = &snap.error {
            return fail("no-error", format!("an edit failed: {e}"));
        }
        if snap.pages != m.pages {
            return fail("pages", format!("the document should have {} pages, has {}", m.pages, snap.pages));
        }
        if snap.per_row != m.per_row {
            return fail("per-row", format!("pages per row should be {}, is {}", m.per_row, snap.per_row));
        }
        let selected: Vec<usize> = m.selected.iter().copied().collect();
        if snap.selected != selected {
            return fail("selected", format!("the selected pages should be {selected:?}"));
        }
        if snap.count != m.selected.len() {
            return fail("count", format!("page_commands::count should be {}, is {}", m.selected.len(), snap.count));
        }
        if snap.anchor != m.anchor {
            return fail("anchor", format!("the anchor should be {:?}, is {:?}", m.anchor, snap.anchor));
        }
        if snap.window_focused != m.window_focused {
            return fail("window-focus", format!("window focus should be {}", m.window_focused));
        }
        if snap.sidebar_pages != m.sidebar_pages {
            return fail("sidebar", format!("the pages sidebar open should be {}, is {}", m.sidebar_pages, snap.sidebar_pages));
        }
        if m.per_row < 4 {
            return Ok(());
        }
        let k = chrome::kit(false);
        let want_border = if m.window_focused { k.c.border_focus } else { k.c.icon_muted };
        let want_rgba = [want_border.r, want_border.g, want_border.b, want_border.a];
        let mut rects: Vec<(usize, [f32; 4])> = Vec::new();
        for ps in &snap.page_sel {
            let p = ps.page;
            if m.selected.contains(&p) {
                let Some(sel) = ps.sels.iter().find(|s| !s.exiting) else {
                    return fail("grid-selection", format!("selected page {p} has no live sel-{p} highlight ({} matching elements)", ps.sels.len()));
                };
                if !sel.path_ok {
                    return fail("grid-selection-path", format!("sel-{p} isn't painted inside page-{p}"));
                }
                if sel.opacity <= 0.99 {
                    return fail("grid-selection-opacity", format!("sel-{p} opacity {} is not above 0.99", sel.opacity));
                }
                let Some(border) = sel.border else {
                    return fail("grid-selection-border", format!("sel-{p} has no border colour"));
                };
                if border[3] <= 0.5 {
                    return fail("grid-selection-border", format!("sel-{p} border alpha {} is not above 0.5", border[3]));
                }
                if sel.fill_alpha <= 0.05 {
                    return fail("grid-selection-fill", format!("sel-{p} fill alpha {} is not above 0.05", sel.fill_alpha));
                }
                if (border[0] - want_rgba[0]).abs() > 0.01
                    || (border[1] - want_rgba[1]).abs() > 0.01
                    || (border[2] - want_rgba[2]).abs() > 0.01
                    || (border[3] - want_rgba[3]).abs() > 0.01
                {
                    return fail("grid-selection-color", format!("sel-{p} border {border:?} should be {want_rgba:?} with window_focused {}", m.window_focused));
                }
                rects.push((p, sel.rect));
            } else if !ps.sels.is_empty() {
                return fail("grid-unselected", format!("unselected page {p} has {} sel-{p} element(s)", ps.sels.len()));
            }
        }
        rects.sort_by(|a, b| {
            a.1[1].partial_cmp(&b.1[1]).unwrap_or(std::cmp::Ordering::Equal).then(a.1[0].partial_cmp(&b.1[0]).unwrap_or(std::cmp::Ordering::Equal))
        });
        for w in rects.windows(2) {
            if (w[0].1[1] - w[1].1[1]).abs() <= 0.5 {
                let right0 = w[0].1[0] + w[0].1[2];
                let left1 = w[1].1[0];
                if right0 > left1 + 0.5 {
                    return fail("grid-selection-overlap", format!("sel-{} right edge {right0} overlaps sel-{} left edge {left1} in the same row", w[0].0, w[1].0));
                }
            }
        }
        let want_strip = !m.selected.is_empty();
        if snap.pages_strip != want_strip {
            return fail("pages-strip", format!("pages-strip should be presented {want_strip} for selection {selected:?}"));
        }
        Ok(())
    }
}
