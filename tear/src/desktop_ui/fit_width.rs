//! #1142: View -> Fit Width must fill available viewport width on wide and high-resolution displays
//! instead of stopping at an artificial 400% ceiling, while respecting Fit::Page, two-up spreads,
//! page rotation, system text scaling, [MIN_ZOOM, MAX_ZOOM] bounds, and bounded tile planning.
//!
//! Driven through the real desktop app on Rune's headless Runtime at 2x Retina DPR across laptop
//! (1440x900), 27" Studio Display (2560x1440), and ultrawide (3440x1440) windows with book, US
//! Letter, cropped, and narrow-strip PDFs.
//!
//! `--plant-bug` re-introduces the old `zw.min(zh.max(4.0 / k))` cap on Fit::Width; the
//! width-fill invariant catches and shrinks it immediately.

use super::{FRAME, settle};
use crate::common;
use reader_desktop::app::App;
use reader_desktop::arrange;
use reader_desktop::layout::{GAP, MAX_ZOOM, MIN_ZOOM, row_size};
use reader_desktop::rune::{Env, Runtime};
use reader_desktop::tab::Fit;
use reader_desktop::tiles;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-fit-width";
const BUG: &str = "desktop-ui-fit-width-4x-cap";
const MAX_STEPS: u32 = 16;
const HOST_SCALE: f32 = 2.0;

const WINDOWS: [(f32, f32); 3] = [(1440.0, 900.0), (2560.0, 1440.0), (3440.0, 1440.0)];
const TEXT_SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
const DOC_SIZES: [(f32, f32); 4] = [
    (378.0, 576.0),  // 5.25x8 book (~666% at 2544 pt wide)
    (612.0, 792.0),  // US Letter
    (99.0, 130.0),   // small cropped figure
    (10.0, 1000.0),  // hairline narrow strip
];

type Rt = Runtime<App>;

fn make_pdf(w: f32, h: f32) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    let mut push_obj = |body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(body);
    };
    push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n");
    push_obj(format!("3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] >> endobj\n").as_bytes());
    push_obj(format!("4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] >> endobj\n").as_bytes());
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
    pdf
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    SwitchDoc(usize),
    ResizeWindow(usize),
    SetTextScale(usize),
    FitWidth,
    FitPage,
    SetPerRow(u8),
    ToggleSidebar,
    Rotate90,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DocState {
    fit: String,
    per_row: u8,
    page0_swapped: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    doc_idx: usize,
    win_idx: usize,
    text_scale: f32,
    sidebar: bool,
    docs: Vec<DocState>,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            doc_idx: 0,
            win_idx: 1,
            text_scale: 1.0,
            sidebar: false,
            docs: vec![DocState { fit: "width".into(), per_row: 1, page0_swapped: false }; DOC_SIZES.len()],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    active_tab: usize,
    viewport: [f32; 2],
    scale: f32,
    text_scale: f32,
    sidebar: bool,
    fit: String,
    per_row: u8,
    row_w: f32,
    row_h: f32,
    layout_zoom: f32,
    user_zoom: f32,
    planned_tiles: usize,
    planned_jobs: usize,
}

fn snap_of(rt: &Rt) -> Result<Snap, String> {
    let s = &rt.state;
    let tab = s.tab().ok_or("no active tab")?;
    let doc = tab.doc.as_ref().ok_or("no document")?;
    let v = &tab.view;
    let cur = v.current_page(s.viewport);
    let m = row_size(&v.layout.sizes, v.layout.arrange, cur);
    let plan = tiles::plan_themed(doc, &v.layout, v.scroll, s.viewport, s.scale, v.page_theme, &|_| false);
    Ok(Snap {
        active_tab: s.active,
        viewport: s.viewport,
        scale: s.scale,
        text_scale: s.text_scale,
        sidebar: s.sidebar,
        fit: v.fit.as_str().into(),
        per_row: v.layout.arrange.per_row,
        row_w: m.w,
        row_h: m.h,
        layout_zoom: v.layout.zoom,
        user_zoom: v.user_zoom(),
        planned_tiles: plan.tiles.len(),
        planned_jobs: plan.jobs.len(),
    })
}

fn apply_planted_4x_cap(rt: &mut Rt) {
    let vp = rt.state.viewport;
    let scale = rt.state.scale;
    if let Some(tab) = rt.state.tab_mut()
        && tab.view.fit == Fit::Width
        && !tab.view.layout.arrange.grid()
    {
        let k = reader_desktop::tab::sanitize_ui_scale(tab.view.ui_scale);
        let cur = tab.view.current_page(vp);
        let m = row_size(&tab.view.layout.sizes, tab.view.layout.arrange, cur);
        let cols = if tab.view.layout.arrange.per_row == 2 { 2.0 } else { 1.0 };
        let zw = (vp[0] - (cols + 1.0) * GAP) / (cols * m.w.max(1.0));
        let zh = (vp[1] - 2.0 * GAP) / m.h.max(1.0);
        let capped = zw.min(zh.max(4.0 / k)).clamp(MIN_ZOOM / k, MAX_ZOOM / k);
        if (capped - tab.view.layout.zoom).abs() > 1e-4 {
            tab.view.zoom_to(capped, [vp[0] * 0.5, 0.0], vp, scale);
            tab.view.centre_across(vp);
            tab.view.apply_scroll(vp, scale);
        }
    }
    rt.invalidate();
    rt.frame(FRAME);
}

fn apply(rt: &mut Rt, action: Action, planted: bool) -> Result<Snap, String> {
    match action {
        Action::SwitchDoc(i) => {
            if i < rt.state.tabs.len() {
                rt.update(|s, _| s.activate(i));
                settle(rt);
            }
        }
        Action::ResizeWindow(i) => {
            let win = *WINDOWS.get(i).ok_or_else(|| format!("window index {i} out of range"))?;
            rt.set_viewport(win, HOST_SCALE);
            settle(rt);
        }
        Action::SetTextScale(i) => {
            let k = *TEXT_SCALES.get(i).ok_or_else(|| format!("text scale index {i} out of range"))?;
            rt.set_system_text_scale(k);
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
        Action::SetPerRow(n) => {
            rt.update(|s, _| arrange::set(s, n));
            settle(rt);
        }
        Action::ToggleSidebar => {
            rt.update(|s, _| s.sidebar = !s.sidebar);
            settle(rt);
        }
        Action::Rotate90 => {
            rt.update(|s, _| reader_desktop::edit::rotate(s, 90));
            settle(rt);
        }
    }
    if planted {
        apply_planted_4x_cap(rt);
    }
    snap_of(rt)
}

type Job = Box<dyn FnOnce(&mut Rt) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

pub(super) struct FitWidthApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl FitWidthApp {
    fn start(dir: PathBuf) -> Result<Self, Failure> {
        let mut paths = Vec::with_capacity(DOC_SIZES.len());
        for (i, &(w, h)) in DOC_SIZES.iter().enumerate() {
            let p = dir.join(format!("doc_{i}.pdf"));
            std::fs::write(&p, make_pdf(w, h)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
            paths.push(p);
        }
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, paths, rx, ready))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        built.recv().map_err(|_| Failure::assert(HOST, "the app's thread stopped while starting"))??;
        Ok(FitWidthApp { tx, join: Some(join) })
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

impl Drop for FitWidthApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

fn owner(dir: PathBuf, paths: Vec<PathBuf>, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = reader_desktop::build_headless_app(WINDOWS[1]);
        let mut rt = app.headless_runtime(WINDOWS[1], Env::new(false, HOST_SCALE));
        rt.frame(FRAME);
        for p in paths {
            rt.state.open_path(p);
            settle(&mut rt);
        }
        rt.state.sidebar = false;
        for i in (0..DOC_SIZES.len()).rev() {
            rt.state.activate(i);
            settle(&mut rt);
            rt.state.fit(Fit::Width);
            settle(&mut rt);
        }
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

pub(super) struct FitWidthHost;

impl Host for FitWidthHost {
    type App = FitWidthApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<FitWidthApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        FitWidthApp::start(dir)
    }

    fn act(&self, app: &mut FitWidthApp, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        app.run(move |rt| apply(rt, action, planted)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &FitWidthApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|rt| snap_of(rt)).ok()
    }
}

pub(super) struct FitWidth;

impl Test for FitWidth {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Fit Width fills wide and high-resolution viewports without an artificial 400% cap across spreads, rotation, text scaling, and bounded Retina tile planning".into()),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, FitWidthHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, _w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let mut c = Vec::new();
        for i in 0..DOC_SIZES.len() {
            c.push(Choice::exact(Action::SwitchDoc(i)).weight(3));
        }
        for i in 0..WINDOWS.len() {
            c.push(Choice::exact(Action::ResizeWindow(i)).weight(3));
        }
        for i in 0..TEXT_SCALES.len() {
            c.push(Choice::exact(Action::SetTextScale(i)).weight(2));
        }
        c.push(Choice::exact(Action::FitWidth).weight(5));
        c.push(Choice::exact(Action::FitPage).weight(2));
        c.push(Choice::exact(Action::SetPerRow(1)).weight(2));
        c.push(Choice::exact(Action::SetPerRow(2)).weight(2));
        c.push(Choice::exact(Action::ToggleSidebar).weight(2));
        c.push(Choice::exact(Action::Rotate90).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::SwitchDoc(i) => {
                if *i < m.docs.len() {
                    m.doc_idx = *i;
                }
            }
            Action::ResizeWindow(i) => {
                if *i < WINDOWS.len() {
                    m.win_idx = *i;
                }
            }
            Action::SetTextScale(i) => {
                if let Some(&k) = TEXT_SCALES.get(*i) {
                    m.text_scale = k;
                }
            }
            Action::FitWidth => m.docs[m.doc_idx].fit = "width".into(),
            Action::FitPage => m.docs[m.doc_idx].fit = "page".into(),
            Action::SetPerRow(n) => {
                let d = &mut m.docs[m.doc_idx];
                if d.per_row != *n {
                    d.per_row = *n;
                    d.fit = if *n == 1 { "width".into() } else { "page".into() };
                }
            }
            Action::ToggleSidebar => m.sidebar = !m.sidebar,
            Action::Rotate90 => {
                let d = &mut m.docs[m.doc_idx];
                d.page0_swapped = !d.page0_swapped;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let m = &*w.state;
        let d = &m.docs[m.doc_idx];
        let fail = |what: &str, detail: String| Failure::assert(what, format!("{detail}; model={m:?}; snap={snap:?}"));

        if snap.active_tab != m.doc_idx {
            return Err(fail("active-tab", format!("active_tab {} != expected {}", snap.active_tab, m.doc_idx)));
        }
        if (snap.text_scale - m.text_scale).abs() > 1e-3 {
            return Err(fail("text-scale", format!("text_scale {} != expected {}", snap.text_scale, m.text_scale)));
        }
        let want_scale = HOST_SCALE * m.text_scale;
        if (snap.scale - want_scale).abs() > 1e-2 {
            return Err(fail("display-scale", format!("scale {} != expected {want_scale}", snap.scale)));
        }
        if snap.sidebar != m.sidebar {
            return Err(fail("sidebar", format!("sidebar {} != expected {}", snap.sidebar, m.sidebar)));
        }
        if snap.per_row != d.per_row {
            return Err(fail("per-row", format!("per_row {} != expected {}", snap.per_row, d.per_row)));
        }
        if snap.fit != d.fit {
            return Err(fail("fit-mode", format!("fit {} != expected {}", snap.fit, d.fit)));
        }

        // Verify expected viewport width matches the resized window, text scale, and sidebar.
        let win = WINDOWS[m.win_idx];
        let side = if m.sidebar { reader_desktop::chrome::SIDEBAR_W + 8.0 } else { 16.0 };
        let want_vw = win.0 / m.text_scale - side;
        if (snap.viewport[0] - want_vw).abs() > 4.0 {
            return Err(fail("viewport-width", format!("viewport[0] {:.1} != expected {want_vw:.1}", snap.viewport[0])));
        }

        // Verify expected row dimensions reflect the active document, spread, and 90-degree rotations.
        let (base_w, base_h) = DOC_SIZES[m.doc_idx];
        let (p0_w, p0_h) = if d.page0_swapped { (base_h, base_w) } else { (base_w, base_h) };
        let (want_row_w, want_row_h) = if d.per_row == 2 {
            (p0_w.max(base_w), p0_h.max(base_h))
        } else {
            (p0_w, p0_h)
        };
        if (snap.row_w - want_row_w).abs() > 0.5 || (snap.row_h - want_row_h).abs() > 0.5 {
            return Err(fail(
                "row-size",
                format!("row size ({:.1}, {:.1}) != expected ({want_row_w:.1}, {want_row_h:.1})", snap.row_w, snap.row_h),
            ));
        }

        if !snap.user_zoom.is_finite() || snap.user_zoom < MIN_ZOOM - 0.02 || snap.user_zoom > MAX_ZOOM + 0.05 {
            return Err(fail("zoom-bounds", format!("user_zoom {} outside [{MIN_ZOOM}, {MAX_ZOOM}]", snap.user_zoom)));
        }
        if snap.planned_tiles > 192 || snap.planned_jobs > 384 {
            return Err(fail("tile-plan-bounded", format!("tile plan exploded: tiles={} jobs={}", snap.planned_tiles, snap.planned_jobs)));
        }

        let k = reader_desktop::tab::sanitize_ui_scale(m.text_scale);
        let cols = if d.per_row == 2 { 2.0_f32 } else { 1.0_f32 };
        let avail_w = snap.viewport[0] - (cols + 1.0) * GAP;
        let avail_h = snap.viewport[1] - 2.0 * GAP;
        let zw = avail_w / (cols * want_row_w.max(1.0));
        let zh = avail_h / want_row_h.max(1.0);
        let tol = 0.05_f32.max(snap.layout_zoom * 0.01);

        match d.fit.as_str() {
            "width" => {
                let want = zw.clamp(MIN_ZOOM / k, MAX_ZOOM / k);
                if (snap.layout_zoom - want).abs() > tol {
                    return Err(fail(
                        "fit-width-zoom",
                        format!("layout_zoom {:.4} != expected {:.4} (user_zoom {:.2}%, avail_w={avail_w:.1}, row_w={want_row_w:.1})", snap.layout_zoom, want, snap.user_zoom * 100.0),
                    ));
                }
                if zw > MIN_ZOOM / k + 0.01 && zw < MAX_ZOOM / k - 0.01 {
                    let rendered_row_w = cols * want_row_w * snap.layout_zoom;
                    if (rendered_row_w - avail_w).abs() > 4.0 {
                        return Err(fail(
                            "fit-width-fill",
                            format!("rendered row width {rendered_row_w:.1} did not fill available width {avail_w:.1}"),
                        ));
                    }
                }
            }
            "page" => {
                let want = zw.min(zh).clamp(MIN_ZOOM / k, MAX_ZOOM / k);
                if (snap.layout_zoom - want).abs() > tol {
                    return Err(fail(
                        "fit-page-zoom",
                        format!("layout_zoom {:.4} != expected {:.4}", snap.layout_zoom, want),
                    ));
                }
            }
            other => return Err(fail("unexpected-fit", format!("unexpected fit mode {other:?}"))),
        }
        Ok(())
    }
}