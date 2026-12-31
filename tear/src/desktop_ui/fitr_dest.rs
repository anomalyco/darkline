//! #1146: Reversed and rotated-page `/FitR` link destinations must normalize their rectangle
//! corners consistently across core link parsing (`top`, `place.left`, `place.area`), preview
//! framing (`dest_frame`), inspection (`Inspector::links`), and desktop click
//! navigation so clicking a link lands at the normalized top edge rather than scrolling to the
//! bottom of the target page (and into the following page).
//!
//! Driven through the real desktop app on Rune's headless Runtime at continuous view zoom levels
//! where pages are taller than the viewport (including 196% zoom matching #1146), across normal,
//! reversed-vertical, reversed-horizontal, rotated (90/180/270), and negative-CropBox targets.
//!
//! `--plant-bug` simulates the pre-fix unnormalized `(left, top)` corner top calculation on click;
//! the page/scroll/preview agreement invariants catch and shrink it immediately.

use super::{FRAME, settle};
use crate::common;
use reader_core::LinkTarget;
use reader_desktop::app::App;
use reader_desktop::nav;
use reader_desktop::rune::{Env, Runtime};
use reader_desktop::tab::Fit;
use reader_ops::inspect::Inspector;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-fitr-dest";
const BUG: &str = "desktop-ui-fitr-unnormalized-top";
const MAX_STEPS: u32 = 14;
const WINDOW: (f32, f32) = (800.0, 600.0);
const ZOOMS: [f32; 3] = [1.5, 1.96, 2.5];

struct LinkCase {
    target_page: usize,
    dest: &'static str,
    want_top: f32,
    want_left: f32,
    /// Raw pre-fix unnormalized `tr * (left, top)` y value, used only under `--plant-bug`.
    buggy_top: f32,
}

const CASES: [LinkCase; 10] = [
    // 0: Issue #1146 Link A — reversed vertical /FitR covering full 500x640 page 2
    LinkCase { target_page: 1, dest: "[4 0 R /FitR 0 640 500 0]", want_top: 0.0, want_left: 0.0, buggy_top: 640.0 },
    // 1: Issue #1146 Link B — control /FitR covering full 500x640 page 2
    LinkCase { target_page: 1, dest: "[4 0 R /FitR 0 0 500 640]", want_top: 0.0, want_left: 0.0, buggy_top: 0.0 },
    // 2: Reversed horizontal /FitR on page 2
    LinkCase { target_page: 1, dest: "[4 0 R /FitR 500 0 0 640]", want_top: 0.0, want_left: 0.0, buggy_top: 0.0 },
    // 3: Reversed both axes sub-rect on page 2
    LinkCase { target_page: 1, dest: "[4 0 R /FitR 300 420 100 300]", want_top: 220.0, want_left: 100.0, buggy_top: 340.0 },
    // 4: Rotate 90 normal /FitR on page 4 (index 3)
    LinkCase { target_page: 3, dest: "[6 0 R /FitR 100 200 300 500]", want_top: 100.0, want_left: 200.0, buggy_top: 100.0 },
    // 5: Rotate 90 reversed /FitR on page 4 (index 3)
    LinkCase { target_page: 3, dest: "[6 0 R /FitR 300 500 100 200]", want_top: 100.0, want_left: 200.0, buggy_top: 300.0 },
    // 6: Rotate 180 normal /FitR on page 5 (index 4)
    LinkCase { target_page: 4, dest: "[7 0 R /FitR 100 200 300 500]", want_top: 200.0, want_left: 200.0, buggy_top: 500.0 },
    // 7: Rotate 270 normal /FitR on page 6 (index 5)
    LinkCase { target_page: 5, dest: "[8 0 R /FitR 100 200 300 500]", want_top: 200.0, want_left: 140.0, buggy_top: 400.0 },
    // 8: Rotate 270 reversed /FitR on page 6 (index 5)
    LinkCase { target_page: 5, dest: "[8 0 R /FitR 300 500 100 200]", want_top: 200.0, want_left: 140.0, buggy_top: 200.0 },
    // 9: Shifted negative CropBox reversed /FitR on page 7 (index 6)
    LinkCase { target_page: 6, dest: "[9 0 R /FitR -100 440 400 -200]", want_top: 0.0, want_left: 0.0, buggy_top: 640.0 },
];

type Rt = Runtime<App>;

fn make_fitr_pdf() -> Vec<u8> {
    // 8 pages so every target page has a trailing page after it (scroll to bottom bleeds into next page):
    //   obj 3 (p0): 500x640, Rotate 0 (links)
    //   obj 4 (p1): 500x640, Rotate 0 (target for 0..3)
    //   obj 5 (p2): 500x640, Rotate 0 (trailing sentinel after p1, matching #1146 page 3)
    //   obj 6 (p3): 500x640, Rotate 90
    //   obj 7 (p4): 500x640, Rotate 180
    //   obj 8 (p5): 500x640, Rotate 270
    //   obj 9 (p6): CropBox [-100 -200 400 440], Rotate 0
    //   obj 10 (p7): 500x640, Rotate 0 (trailing sentinel after p6)
    let annots: Vec<String> = (0..CASES.len()).map(|i| format!("{} 0 R", 11 + i)).collect();
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] /Count 8 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Annots [{}] >>", annots.join(" ")),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 90 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 180 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 270 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [-100 -200 400 440] /CropBox [-100 -200 400 440] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
    ];
    for (i, c) in CASES.iter().enumerate() {
        let y0 = 600 - 40 * i;
        let y1 = y0 + 24;
        objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [20 {y0} 220 {y1}] /A << /S /GoTo /D {} >> >>", c.dest));
    }
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for (i, body) in objs.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj {body} endobj\n", i + 1).as_bytes());
    }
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
    SetZoom(usize),
    FollowLink(usize),
    Back,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    zoom_idx: usize,
    last_link: Option<usize>,
    just_followed: bool,
    on_page: usize,
}

impl Default for Model {
    fn default() -> Self {
        Self { zoom_idx: 1, last_link: None, just_followed: false, on_page: 0 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    current_page: usize,
    scroll_y: f32,
    zoom: f32,
    page_y0: f32,
    max_scroll_y: f32,
    core_top: Option<f32>,
    core_left: Option<f32>,
    area_top: Option<f32>,
    preview_y: Option<f32>,
    inspector_x: Option<f32>,
    inspector_y: Option<f32>,
}

fn snap_of(rt: &Rt, last_link: Option<usize>) -> Result<Snap, String> {
    let s = &rt.state;
    let tab = s.tab().ok_or("no active tab")?;
    let doc = tab.doc.as_ref().ok_or("no document")?;
    let v = &tab.view;
    let cur = v.current_page(s.viewport);
    let zoom = v.layout.zoom;
    let max_scroll_y = (v.layout.height - s.viewport[1]).max(0.0);

    let (page_y0, core_top, core_left, area_top, preview_y, inspector_x, inspector_y) = if let Some(idx) = last_link {
        let links = doc.links(0);
        let l = links.get(idx).ok_or_else(|| format!("missing link {idx}"))?;
        let (page, top) = match l.target {
            LinkTarget::Page { page, top } => (page, top),
            ref other => return Err(format!("link {idx} was not Page: {other:?}")),
        };
        let frame = doc.dest_frame(page, top, l.place).map_err(|e| e.to_string())?;
        let ins = Inspector::from_document(doc).ok_or("missing inspector")?;
        let il = ins.links(0).map_err(|e| e.to_string())?;
        let d = il.get(idx).and_then(|l| l.action.dest.as_ref()).ok_or("missing inspector dest")?;
        (v.layout.page_rect(page).y0, top, l.place.left, l.place.area.map(|a| a[1]), Some(frame.y), d.x, d.y)
    } else {
        (v.layout.page_rect(0).y0, None, None, None, None, None, None)
    };

    Ok(Snap {
        current_page: cur,
        scroll_y: v.scroll[1],
        zoom,
        page_y0,
        max_scroll_y,
        core_top,
        core_left,
        area_top,
        preview_y,
        inspector_x,
        inspector_y,
    })
}

fn apply(rt: &mut Rt, action: Action, last_link: &mut Option<usize>, planted: bool) -> Result<Snap, String> {
    match action {
        Action::SetZoom(i) => {
            let z = *ZOOMS.get(i).ok_or("zoom out of range")?;
            let vp = rt.state.viewport;
            let scale = rt.state.scale;
            if let Some(tab) = rt.state.tab_mut() {
                tab.view.fit = Fit::None;
                tab.view.zoom_to(z, [vp[0] * 0.5, 0.0], vp, scale);
                tab.view.apply_scroll(vp, scale);
            }
            settle(rt);
        }
        Action::FollowLink(i) => {
            if i >= CASES.len() {
                return Err(format!("link {i} out of range"));
            }
            // Start on page 0 so navigation always starts from the link page.
            rt.update(|s, _| s.go_to_page(0, Some(0.0)));
            settle(rt);
            if planted {
                let c = &CASES[i];
                rt.update(|s, _| s.go_to_page(c.target_page, Some(c.buggy_top)));
            } else {
                let link = rt
                    .state
                    .tab()
                    .and_then(|t| t.doc.as_ref())
                    .and_then(|d| d.links(0).into_iter().nth(i))
                    .ok_or_else(|| format!("missing link {i}"))?;
                rt.update(|s, tx| {
                    assert!(nav::follow_link(s, tx, 0, &link));
                });
            }
            settle(rt);
            *last_link = Some(i);
        }
        Action::Back => {
            rt.update(|s, _| nav::back(s));
            settle(rt);
            *last_link = None;
        }
    }
    snap_of(rt, *last_link)
}

type Job = Box<dyn FnOnce(&mut Rt, &mut Option<usize>) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

pub(super) struct FitRApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl FitRApp {
    fn start(dir: PathBuf) -> Result<Self, Failure> {
        let bytes = make_fitr_pdf();
        let path = dir.join("fitr.pdf");
        std::fs::write(&path, &bytes).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let join = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, path, rx, ready))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        built.recv().map_err(|_| Failure::assert(HOST, "the app's thread stopped while starting"))??;
        Ok(FitRApp { tx, join: Some(join) })
    }

    fn run<F>(&self, f: F) -> Result<Snap, String>
    where
        F: FnOnce(&mut Rt, &mut Option<usize>) -> Result<Snap, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx.send(Cmd::Run(Box::new(f), out)).map_err(|_| "the app's thread is gone".to_string())?;
        reply.recv().map_err(|_| "the app's thread stopped".to_string())?
    }
}

impl Drop for FitRApp {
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
        let vp = rt.state.viewport;
        let scale = rt.state.scale;
        if let Some(tab) = rt.state.tab_mut() {
            tab.view.fit = Fit::None;
            tab.view.zoom_to(ZOOMS[1], [vp[0] * 0.5, 0.0], vp, scale);
            tab.view.apply_scroll(vp, scale);
        }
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
    let mut last_link = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt, &mut last_link))).unwrap_or_else(|_| Err("a panic in the app".into()));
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

pub(super) struct FitRHost;

impl Host for FitRHost {
    type App = FitRApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<FitRApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        FitRApp::start(dir)
    }

    fn act(&self, app: &mut FitRApp, action: Action, ctx: &HostCtx) -> Result<Snap, Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        app.run(move |rt, last| apply(rt, action, last, planted)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &FitRApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|rt, last| snap_of(rt, *last)).ok()
    }
}

pub(super) struct FitRDest;

impl Test for FitRDest {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Reversed, rotated, and cropped /FitR link destinations agree across core, preview, inspector, and desktop click navigation".into()),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, FitRHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, _w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let mut c = Vec::new();
        for i in 0..CASES.len() {
            c.push(Choice::exact(Action::FollowLink(i)).weight(4));
        }
        for i in 0..ZOOMS.len() {
            c.push(Choice::exact(Action::SetZoom(i)).weight(2));
        }
        c.push(Choice::exact(Action::Back).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::SetZoom(i) => {
                if *i < ZOOMS.len() {
                    m.zoom_idx = *i;
                    m.just_followed = false;
                }
            }
            Action::FollowLink(i) => {
                if let Some(c) = CASES.get(*i) {
                    m.last_link = Some(*i);
                    m.just_followed = true;
                    m.on_page = c.target_page;
                }
            }
            Action::Back => {
                m.last_link = None;
                m.just_followed = false;
                m.on_page = 0;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let m = &*w.state;
        let fail = |what: &str, detail: String| Failure::assert(what, format!("{detail}; model={m:?}; snap={snap:?}"));

        if let Some(idx) = m.last_link {
            let c = &CASES[idx];
            if snap.current_page != c.target_page {
                return Err(fail("landing-page", format!("link {idx} landed on page {} != expected {}", snap.current_page, c.target_page)));
            }
            if snap.core_top.is_none_or(|t| (t - c.want_top).abs() > 0.05) {
                return Err(fail("core-top", format!("link {idx} core_top {:?} != {}", snap.core_top, c.want_top)));
            }
            if snap.core_left.is_none_or(|l| (l - c.want_left).abs() > 0.05) {
                return Err(fail("core-left", format!("link {idx} core_left {:?} != {}", snap.core_left, c.want_left)));
            }
            if snap.area_top.is_none_or(|t| (t - c.want_top).abs() > 0.05) {
                return Err(fail("area-top", format!("link {idx} area_top {:?} != {}", snap.area_top, c.want_top)));
            }
            if snap.preview_y.is_none_or(|t| (t - c.want_top).abs() > 0.05) {
                return Err(fail("preview-y", format!("link {idx} preview_y {:?} != {}", snap.preview_y, c.want_top)));
            }
            if snap.inspector_x.is_none_or(|x| (x - c.want_left).abs() > 0.05) || snap.inspector_y.is_none_or(|y| (y - c.want_top).abs() > 0.05) {
                return Err(fail("inspector-dest", format!("link {idx} inspector ({:?}, {:?}) != ({}, {})", snap.inspector_x, snap.inspector_y, c.want_left, c.want_top)));
            }
            if m.just_followed {
                let want_scroll = (snap.page_y0 + c.want_top * snap.zoom - 24.0).clamp(0.0, snap.max_scroll_y);
                if (snap.scroll_y - want_scroll).abs() > 2.0 {
                    return Err(fail("scroll-top", format!("link {idx} scroll_y {:.1} != expected {:.1}", snap.scroll_y, want_scroll)));
                }
            }
        }
        Ok(())
    }
}