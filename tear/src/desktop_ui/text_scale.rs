//! #693: system text scaling zooms the interface while PDF pages keep their physical size.
//! Driven through the real desktop app on Rune's headless Runtime at the 1180x860 window:
//! SetTextScale moves the system text scale, and the suite checks every step that the interface
//! zoom, viewport and titlebar scale with it, a 100% page keeps 600 * text scale physical points
//! and its native render scale, fits and zoom steps keep physical zoom, About fits inside the
//! zoomed viewport, the toolbar stays inside the window, and pointer hit-testing on page text,
//! the page menu and a link annotation works under 2x text scale.
//!
//! --plant-bug, on SetTextScale above 1.0, multiplies the page layout zoom by the scale as an
//! uncompensated page zoom would: the physical-size and render-scale checks fail at once.

use super::{FRAME, WINDOW, settle};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::rune::{Env, Key, KeyEvent, Mods, Runtime};
use reader_desktop::tab::Fit;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-text-scale";
const BUG: &str = "desktop-ui-text-scale-doubles-page";
const TEXT_SCALES: [f32; 5] = [0.85, 1.0, 1.25, 1.5, 2.0];
const ZOOMS: [f32; 4] = [0.5, 1.0, 1.5, 2.0];
const LADDER: [f32; 15] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 16.0];
const PAGE_W: f32 = 600.0;
const PAGE_H: f32 = 792.0;
const SIDEBAR_W: f32 = 260.0;
const INSET: f32 = 8.0;
const TOOLBAR_H: f32 = 40.0;
const GAP: f32 = 12.0;

type Rt = Runtime<App>;

fn text_link_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    let mut push_obj = |body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(body);
    };
    push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >> endobj\n");
    push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R /Annots [8 0 R] >> endobj\n");
    push_obj(b"4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] >> endobj\n");
    push_obj(b"5 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 792] >> endobj\n");
    let content = b"BT /F1 28 Tf 72 700 Td (Hello World) Tj ET\n";
    push_obj(format!("6 0 obj << /Length {} >>\nstream\n{}\nendstream\nendobj\n", content.len(), String::from_utf8_lossy(content)).as_bytes());
    push_obj(b"7 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj\n");
    push_obj(b"8 0 obj << /Type /Annot /Subtype /Link /Rect [60 620 320 680] /Border [0 0 0] /Dest [4 0 R /Fit] >> endobj\n");
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
    pdf
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum FitState {
    Width,
    Page,
    None,
}

impl FitState {
    fn as_str(self) -> &'static str {
        match self {
            FitState::Width => "width",
            FitState::Page => "page",
            FitState::None => "none",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    SetTextScale(usize),
    SetZoom(usize),
    ZoomStep(bool),
    FitWidth,
    FitPage,
    ToggleSidebar,
    ToggleAbout,
    RightClickPage,
    SelectText,
    Pan(i16),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    text_scale: f32,
    fit: FitState,
    user_zoom: f32,
    sidebar: bool,
    about_open: bool,
}

impl Default for Model {
    fn default() -> Self {
        Model { text_scale: 1.0, fit: FitState::None, user_zoom: 1.0, sidebar: false, about_open: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    zoom: f32,
    env_scale: f32,
    viewport: [f32; 2],
    app_viewport: [f32; 2],
    app_scale: f32,
    tabs_phys_h: f32,
    page_phys_w: f32,
    page_view_w: f32,
    page_view_h: f32,
    layout_zoom: f32,
    user_zoom: f32,
    fit: String,
    sidebar: bool,
    about_open: bool,
    about_close: Option<[f32; 4]>,
    about_card: Option<[f32; 4]>,
    toolbar: Option<[f32; 4]>,
    zoom_rect: Option<[f32; 4]>,
    find_rect: Option<[f32; 4]>,
    more_rect: Option<[f32; 4]>,
}

fn app_viewport(text_scale: f32, sidebar: bool) -> (f32, f32) {
    let side = if sidebar { SIDEBAR_W + INSET } else { 2.0 * INSET };
    let vw = WINDOW.0 / text_scale - side;
    let vh = WINDOW.1 / text_scale - reader_desktop::chrome::titlebar_h(text_scale) - INSET - TOOLBAR_H - INSET;
    (vw, vh)
}

fn fit_user_zoom(fit: FitState, text_scale: f32, sidebar: bool) -> f32 {
    let (vw, vh) = app_viewport(text_scale, sidebar);
    let zw = (vw - 2.0 * GAP) / PAGE_W;
    let zh = (vh - 2.0 * GAP) / PAGE_H;
    let layout_zoom = match fit {
        FitState::Width => zw,
        FitState::Page => zw.min(zh),
        FitState::None => return 0.0,
    };
    layout_zoom.clamp(0.1 / text_scale, 16.0 / text_scale) * text_scale
}

fn center_page_point(rt: &mut Rt, page: usize, pt: [f32; 2]) {
    rt.update(|s, _| {
        let vp = s.viewport;
        let scale = s.scale;
        if let Some(t) = s.tab_mut() {
            let r = t.view.layout.page_rect(page);
            let z = t.view.layout.zoom;
            t.view.scroll = [r.x0 + pt[0] * z - vp[0] * 0.5, r.y0 + pt[1] * z - vp[1] * 0.5];
            t.view.apply_scroll(vp, scale);
        }
    });
    settle(rt);
}

fn view_point_of(rt: &Rt, page: usize, pt: [f32; 2]) -> Result<(f32, f32), String> {
    let s = &rt.state;
    let tab = s.tab().ok_or("no tab")?;
    if page >= tab.view.layout.len() {
        return Err(format!("page {page} missing"));
    }
    let r = tab.view.layout.page_rect(page);
    let z = tab.view.layout.zoom;
    let x = s.canvas_at[0] + r.x0 + pt[0] * z - tab.view.scroll[0];
    let y = s.canvas_at[1] + r.y0 + pt[1] * z - tab.view.scroll[1];
    let inside = x >= s.canvas_at[0] - 0.5
        && x <= s.canvas_at[0] + s.viewport[0] + 0.5
        && y >= s.canvas_at[1] - 0.5
        && y <= s.canvas_at[1] + s.viewport[1] + 0.5;
    if !inside {
        return Err(format!("page {page} point {pt:?} maps to view ({x:.1},{y:.1}) outside canvas at {:?} size {:?}", s.canvas_at, s.viewport));
    }
    Ok((x, y))
}

fn menu_rect(rt: &Rt) -> Option<[f32; 4]> {
    rt.presented("own-menu-menu")
        .or_else(|| rt.presented("own-menu-content"))
        .map(|p| p.0)
        .or_else(|| rt.elements().into_iter().find(|e| !e.exiting && e.role == "menu").map(|e| e.rect))
}

fn toolbar_control(rt: &Rt, key: &str) -> Option<[f32; 4]> {
    let tb = rt.presented("toolbar")?.0;
    rt.elements().into_iter().find(|e| {
        !e.exiting
            && e.key.as_deref() == Some(key)
            && e.rect[2] > 0.0
            && e.rect[3] > 0.0
            && e.rect[3] <= tb[3] + 1.0
            && e.rect[0] + e.rect[2] > tb[0] + 0.5
            && e.rect[0] < tb[0] + tb[2] - 0.5
            && e.rect[1] + e.rect[3] * 0.5 >= tb[1] - 1.0
            && e.rect[1] + e.rect[3] * 0.5 <= tb[1] + tb[3] + 1.0
    }).map(|e| e.rect)
}

fn snap_of(rt: &Rt) -> Snap {
    let s = &rt.state;
    let env = rt.env();
    let tabs = rt.presented("tabs").map_or([0.0; 4], |p| p.0);
    let (page_phys_w, page_view_w, page_view_h, layout_zoom, user_zoom, fit) = match s.tab() {
        Some(tab) => {
            let r = tab.view.layout.page_rect(0);
            (
                r.width() * env.scale,
                r.width(),
                r.height(),
                tab.view.layout.zoom,
                tab.view.user_zoom(),
                tab.view.fit.as_str().to_string(),
            )
        }
        None => (0.0, 0.0, 0.0, 1.0, 1.0, "none".into()),
    };
    let about_open = s.about.open;
    let about_close = about_open.then(|| rt.presented("about-close").map(|p| p.0)).flatten();
    let about_card = about_open.then(|| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.role == "dialog" && e.key.as_deref().is_some_and(|k| k.starts_with("about-")))
            .map(|e| e.rect)
    }).flatten();
    Snap {
        zoom: rt.zoom(),
        env_scale: env.scale,
        viewport: [rt.viewport().0, rt.viewport().1],
        app_viewport: s.viewport,
        app_scale: s.scale,
        tabs_phys_h: tabs[3] * env.scale,
        page_phys_w,
        page_view_w,
        page_view_h,
        layout_zoom,
        user_zoom,
        fit,
        sidebar: s.sidebar,
        about_open,
        about_close,
        about_card,
        toolbar: rt.presented("toolbar").map(|p| p.0),
        zoom_rect: toolbar_control(rt, "zoom"),
        find_rect: toolbar_control(rt, "find"),
        more_rect: toolbar_control(rt, "more"),
    }
}

fn apply(rt: &mut Rt, action: Action, planted: bool) -> Result<Snap, String> {
    match action {
        Action::SetTextScale(i) => {
            let scale = *TEXT_SCALES.get(i).ok_or_else(|| format!("text scale index {i} out of range"))?;
            rt.set_system_text_scale(scale);
            settle(rt);
            if planted && scale > 1.0 {
                // Uncompensated page zoom: the page layout doubles with the interface.
                rt.update(|s, _| {
                    if let Some(t) = s.tab_mut() {
                        t.view.layout.zoom *= scale;
                    }
                });
                rt.invalidate();
                rt.frame(FRAME);
            }
        }
        Action::SetZoom(i) => {
            let z = *ZOOMS.get(i).ok_or_else(|| format!("zoom index {i} out of range"))?;
            rt.update(|s, _| s.set_zoom(z, None));
            settle(rt);
        }
        Action::ZoomStep(up) => {
            rt.update(|s, _| s.zoom_step(up));
            settle(rt);
        }
        Action::FitWidth => {
            rt.update(|s, _| s.fit(Fit::Width));
            settle(rt);
        }
        Action::FitPage => {
            rt.update(|s, _| s.fit(Fit::Page));
            settle(rt);
        }
        Action::ToggleSidebar => {
            rt.update(|s, _| s.sidebar = !s.sidebar);
            settle(rt);
        }
        Action::ToggleAbout => {
            rt.update(|s, tx| {
                if s.about.open {
                    reader_desktop::about::close(s);
                } else {
                    reader_desktop::about::open(s, tx);
                }
            });
            settle(rt);
        }
        Action::RightClickPage => {
            center_page_point(rt, 0, [300.0, 300.0]);
            let (x, y) = view_point_of(rt, 0, [300.0, 300.0])?;
            rt.pointer_move(x, y);
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            rt.frame(FRAME);
            if rt.state.own_menu.is_none() {
                return Err(format!("right-click at page point (300,300) -> view ({x:.1},{y:.1}) opened no menu"));
            }
            let (vw, vh) = rt.viewport();
            let r = menu_rect(rt).ok_or("the open menu presented no surface")?;
            if r[0] < -0.5 || r[1] < -0.5 || r[0] + r[2] > vw + 0.5 || r[1] + r[3] > vh + 0.5 {
                return Err(format!("menu rect {r:?} lies outside the zoomed viewport {vw}x{vh}"));
            }
            rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
            settle(rt);
            if rt.state.own_menu.is_some() {
                return Err("Escape did not close the page menu".into());
            }
        }
        Action::SelectText => {
            center_page_point(rt, 0, [72.0, 84.0]);
            let (sx, sy) = view_point_of(rt, 0, [72.0, 84.0])?;
            let (zoom, canvas_w) = {
                let s = &rt.state;
                (s.tab().ok_or("no tab")?.view.layout.zoom, s.viewport[0])
            };
            let span = (canvas_w * 0.4 / zoom).clamp(12.0, 140.0);
            let (ex, ey) = view_point_of(rt, 0, [72.0 + span, 84.0])?;
            {
                let tab = rt.state.tab().ok_or("no tab")?;
                let p0 = tab.view.layout.to_page(reader_core::Point::new(tab.view.scroll[0] + sx, tab.view.scroll[1] + sy));
                let p1 = tab.view.layout.to_page(reader_core::Point::new(tab.view.scroll[0] + ex, tab.view.scroll[1] + ey));
                if p0.0 != 0 || p1.0 != 0 {
                    return Err(format!("text drag endpoints map to pages {} and {}, not page 0", p0.0, p1.0));
                }
            }
            rt.pointer_move(sx, sy);
            rt.pointer_down(sx, sy);
            rt.frame(FRAME);
            rt.pointer_move(ex, ey);
            rt.frame(FRAME);
            rt.pointer_up(ex, ey);
            rt.frame(FRAME);
            {
                let tab = rt.state.tab().ok_or("no tab")?;
                let sel = tab.view.selection.ok_or("drag across page text selected nothing")?;
                if sel.is_empty() {
                    return Err("drag across page text left an empty selection".into());
                }
                let doc = tab.doc.as_ref().ok_or("no document")?;
                let text = doc.selection_text(&sel).map_err(|e| format!("selection text: {e}"))?;
                if !text.contains("Hello") {
                    return Err(format!("selected text {text:?} did not contain Hello"));
                }
            }
            rt.update(|s, _| {
                if let Some(t) = s.tab_mut() {
                    t.view.selection = None;
                }
            });
            rt.invalidate();
            rt.frame(FRAME);
        }
        Action::Pan(dy) => {
            rt.update(|s, _| {
                s.pan(0.0, f32::from(dy));
            });
            settle(rt);
        }
    }
    Ok(snap_of(rt))
}

type Job = Box<dyn FnOnce(&mut Rt) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

pub(super) struct TextScaleApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl TextScaleApp {
    fn start(dir: PathBuf) -> Result<Self, Failure> {
        let path = dir.join("text_scale.pdf");
        std::fs::write(&path, text_link_pdf()).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, path, rx, ready))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        built.recv().map_err(|_| Failure::assert(HOST, "the app's thread stopped while starting"))??;
        Ok(TextScaleApp { tx, join: Some(join) })
    }

    fn run<F>(&self, f: F) -> Result<Snap, String>
    where
        F: FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx.send(Cmd::Run(Box::new(f), out)).map_err(|_| "the app's thread is gone".to_string())?;
        reply.recv().map_err(|_| "the app's thread stopped".to_string())?
    }
}

impl Drop for TextScaleApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

fn owner(dir: PathBuf, path: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.state.open_path(path);
        settle(&mut rt);
        rt.state.sidebar = false;
        rt.state.set_zoom(1.0, None);
        rt.invalidate();
        settle(&mut rt);
        rt
    }));
    let Ok(mut rt) = built else {
        let _ = ready.send(Err(Failure::assert(HOST, "a panic starting the app")));
        return;
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt))).unwrap_or_else(|_| Err("a panic in the app".into()));
                let _ = out.send(res);
            }
            Cmd::Close(out) => {
                drop(rt);
                let _ = out.send(());
                return;
            }
        }
    }
}

pub(super) struct TextScaleHost;

impl Host for TextScaleHost {
    type App = TextScaleApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<TextScaleApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        TextScaleApp::start(dir)
    }

    fn act(&self, app: &mut TextScaleApp, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        app.run(move |rt| apply(rt, action, planted)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &TextScaleApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|rt| Ok(snap_of(rt))).ok()
    }
}

pub(super) struct TextScale;

impl Test for TextScale {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("System text scaling zooms the UI chrome and viewport while PDF pages keep their physical size, native render scale, fits, zoom steps, saved zoom, hit-testing, toolbar bounds and About bounds".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, TextScaleHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut c = Vec::new();
        for (i, &scale) in TEXT_SCALES.iter().enumerate() {
            c.push(Choice::exact(Action::SetTextScale(i)).weight(if scale > 1.0 { 4 } else { 1 }));
        }
        for i in 0..ZOOMS.len() {
            c.push(Choice::exact(Action::SetZoom(i)).weight(2));
        }
        if m.fit == FitState::None {
            c.push(Choice::exact(Action::ZoomStep(true)).weight(2));
            if m.user_zoom > 1.0 {
                c.push(Choice::exact(Action::ZoomStep(false)).weight(1));
            }
        }
        c.push(Choice::exact(Action::FitWidth).weight(2));
        c.push(Choice::exact(Action::FitPage).weight(2));
        c.push(Choice::exact(Action::ToggleSidebar).weight(2));
        c.push(Choice::exact(Action::ToggleAbout).weight(2));
        if !m.about_open {
            c.push(Choice::exact(Action::RightClickPage).weight(2));
            c.push(Choice::exact(Action::SelectText).weight(2));
        }
        for dy in [-180i16, -80, 80, 180] {
            c.push(Choice::exact(Action::Pan(dy)).weight(1));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::SetTextScale(i) => {
                if let Some(&scale) = TEXT_SCALES.get(*i) {
                    m.text_scale = scale;
                    if m.fit != FitState::None {
                        m.user_zoom = fit_user_zoom(m.fit, m.text_scale, m.sidebar);
                    }
                }
            }
            Action::SetZoom(i) => {
                if let Some(&z) = ZOOMS.get(*i) {
                    m.fit = FitState::None;
                    m.user_zoom = z;
                }
            }
            Action::ZoomStep(up) => {
                let current = if m.fit == FitState::None {
                    m.user_zoom
                } else {
                    fit_user_zoom(m.fit, m.text_scale, m.sidebar)
                };
                let next = if *up {
                    LADDER.iter().copied().find(|s| *s > current * 1.01)
                } else {
                    LADDER.iter().rev().copied().find(|s| *s < current * 0.99)
                };
                if let Some(n) = next {
                    let floor = fit_user_zoom(FitState::Page, m.text_scale, m.sidebar);
                    if !*up && n < floor {
                        m.fit = FitState::Page;
                        m.user_zoom = floor;
                    } else {
                        m.fit = FitState::None;
                        m.user_zoom = n;
                    }
                }
            }
            Action::FitWidth => {
                m.fit = FitState::Width;
                m.user_zoom = fit_user_zoom(m.fit, m.text_scale, m.sidebar);
            }
            Action::FitPage => {
                m.fit = FitState::Page;
                m.user_zoom = fit_user_zoom(m.fit, m.text_scale, m.sidebar);
            }
            Action::ToggleSidebar => {
                m.sidebar = !m.sidebar;
                if m.fit != FitState::None {
                    m.user_zoom = fit_user_zoom(m.fit, m.text_scale, m.sidebar);
                }
            }
            Action::ToggleAbout => m.about_open = !m.about_open,
            Action::RightClickPage | Action::SelectText | Action::Pan(_) => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let m = &*w.state;
        let fail = |what: &str, detail: String| Failure::assert(what, format!("{detail}; model={m:?}; app={snap:?}"));
        let k = m.text_scale;
        if (snap.zoom - k).abs() > 1e-3 {
            return Err(fail("text-scale-zoom", format!("rt.zoom()={} should be {k}", snap.zoom)));
        }
        if (snap.env_scale - k).abs() > 1e-3 {
            return Err(fail("text-scale-env", format!("rt.env().scale={} should be {k}", snap.env_scale)));
        }
        let (vw, vh) = (WINDOW.0 / k, WINDOW.1 / k);
        if (snap.viewport[0] - vw).abs() > 1.0 || (snap.viewport[1] - vh).abs() > 1.0 {
            return Err(fail("text-scale-viewport", format!("rt.viewport()={:?} should be ({vw:.1},{vh:.1})", snap.viewport)));
        }
        let want_tabs = reader_desktop::chrome::TITLEBAR_H * k.max(1.0);
        if (snap.tabs_phys_h - want_tabs).abs() > 2.0 {
            return Err(fail("text-scale-tabs", format!("tabs physical height {:.1} should be {want_tabs:.1}", snap.tabs_phys_h)));
        }
        if snap.fit != m.fit.as_str() {
            return Err(fail("fit-mode", format!("view fit {} should be {}", snap.fit, m.fit.as_str())));
        }
        match m.fit {
            FitState::None => {
                let want_w = PAGE_W * m.user_zoom;
                if (snap.page_phys_w - want_w).abs() > 3.0 {
                    return Err(fail("page-physical-width", format!("100% page physical width {:.1} should be {want_w:.1} at user_zoom {:.3}", snap.page_phys_w, m.user_zoom)));
                }
                let render = snap.layout_zoom * snap.app_scale;
                if (render - m.user_zoom).abs() > 0.05 {
                    return Err(fail("render-scale", format!("layout.zoom * s.scale = {render:.3} should be {:.3}", m.user_zoom)));
                }
                if !snap.user_zoom.is_finite() || (snap.user_zoom - m.user_zoom).abs() > 0.02 {
                    return Err(fail("user-zoom", format!("user_zoom {:.3} should be {:.3}", snap.user_zoom, m.user_zoom)));
                }
            }
            FitState::Width | FitState::Page => {
                let uz = snap.user_zoom;
                if !uz.is_finite() || !(0.09..=16.1).contains(&uz) {
                    return Err(fail("fit-zoom-range", format!("user_zoom {uz} outside [0.09, 16.1]")));
                }
                let clamped_min = uz <= 0.1 + 0.01;
                let clamped_max = uz >= 16.0 - 0.05;
                if !clamped_min && snap.page_view_w > snap.app_viewport[0] + 1.0 {
                    return Err(fail("fit-width-overflow", format!("page width {:.1} exceeds viewport width {:.1}", snap.page_view_w, snap.app_viewport[0])));
                }
                if m.fit == FitState::Width && !clamped_min && !clamped_max {
                    let want_w = snap.app_viewport[0] - 2.0 * GAP;
                    if (snap.page_view_w - want_w).abs() > 3.0 {
                        return Err(fail("fit-width-fill", format!("page width {:.1} did not fill viewport width {want_w:.1}", snap.page_view_w)));
                    }
                }
            }
        }
        if snap.sidebar != m.sidebar {
            return Err(fail("sidebar", format!("sidebar {} should be {}", snap.sidebar, m.sidebar)));
        }
        if snap.about_open != m.about_open {
            return Err(fail("about-open", format!("about open {} should be {}", snap.about_open, m.about_open)));
        }
        if m.about_open {
            let close = snap.about_close.ok_or_else(|| fail("about-close", "about-close was not presented".into()))?;
            if close[0] < -0.5 || close[1] < -0.5 || close[0] + close[2] > vw + 0.5 || close[1] + close[3] > vh + 0.5 {
                return Err(fail("about-close", format!("about-close {close:?} lies outside zoomed viewport {vw:.1}x{vh:.1}")));
            }
            if let Some(card) = snap.about_card
                && (card[0] < -0.5 || card[1] < -0.5 || card[0] + card[2] > vw + 0.5 || card[1] + card[3] > vh + 0.5)
            {
                return Err(fail("about-card", format!("about card {card:?} lies outside zoomed viewport {vw:.1}x{vh:.1}")));
            }
        }
        for (name, r) in [("zoom", snap.zoom_rect), ("find", snap.find_rect), ("tools-more", snap.more_rect)] {
            let r = r.ok_or_else(|| fail("toolbar-control", format!("toolbar control {name} was not presented")))?;
            if r[0] < -0.5 || r[0] + r[2] > vw + 1.0 {
                return Err(fail("toolbar-overflow", format!("toolbar control {name} rect {r:?} outside [0, {vw:.1}]")));
            }
        }
        Ok(())
    }
}
