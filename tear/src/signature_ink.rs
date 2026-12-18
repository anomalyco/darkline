//! Signature draw ink colour through the real desktop app (`reader_desktop::App` on Rune's
//! headless `Runtime`): selecting Black (`sign-ink-0`) or Blue (`sign-ink-1`) updates the live
//! signature pad state, matches the pad's stroke ink colour, and places a PDF `/Stamp` signature
//! whose rendered pixels match the selected ink (blue stays blue, black stays neutral dark).
//!
//! `--plant-bug` corrupts the placed signature's colour by writing linear RGB channels instead of
//! sRGB (the exact darkening defect from issue #365); the invariant must catch it.

use crate::common;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_desktop::app::App;
use reader_desktop::edit::sign;
use reader_desktop::rune::{Env, Runtime};
use reader_ops::edit::{Op, SaveOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const HOST: &str = "signature-ink";
const BUG: &str = "signature-ink-linear-rgb";
const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;
const MAX_STEPS: u32 = 12;

fn blank_pdf() -> Vec<u8> {
    let body = "1 1 1 rg 0 0 612 792 re f\n";
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{body}endstream", body.len()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::with_capacity(objs.len());
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    PickInk { ink: usize },
    DrawStroke { variant: u8 },
    Clear,
    SaveAndPlace,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snap {
    pub dialog_open: bool,
    pub ink: Option<usize>,
    pub strokes: usize,
    /// Rendered RGB of the most-saturated/darkest non-white ink pixel on the page after placement.
    pub placed_pixel: Option<[u8; 3]>,
    /// The ink index that was placed, if a placement just happened.
    pub placed_ink: Option<usize>,
}

#[derive(Default, Serialize)]
pub struct Model {
    pub dialog_open: bool,
    pub ink: usize,
    pub strokes: usize,
    pub placements: usize,
}

type Rt = Runtime<App>;
type Job = Box<dyn FnOnce(&mut Rt) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

pub struct SigApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
    pdf_path: PathBuf,
    bug: bool,
}

impl SigApp {
    fn start(dir: PathBuf, bug: bool) -> Result<Self, Failure> {
        let pdf_path = dir.join("blank.pdf");
        std::fs::write(&pdf_path, blank_pdf()).map_err(|e| Failure::assert("fixture", e.to_string()))?;
        let (tx, rx) = channel();
        let (ready, built) = channel();
        let owner_dir = dir.clone();
        let owner_pdf = pdf_path.clone();
        let join = std::thread::Builder::new()
            .name("signature-ink".into())
            .spawn(move || owner(owner_dir, owner_pdf, rx, ready))
            .map_err(|e| Failure::assert("signature-ink/thread", e.to_string()))?;
        built.recv().map_err(|_| Failure::assert("signature-ink/start", "app thread stopped"))??;
        Ok(Self { tx, join: Some(join), pdf_path, bug })
    }

    fn run<F>(&self, f: F) -> Result<Snap, String>
    where
        F: FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static,
    {
        let (out, reply) = channel();
        self.tx.send(Cmd::Run(Box::new(f), out)).map_err(|_| "app thread gone".to_string())?;
        reply.recv().map_err(|_| "app thread stopped".to_string())?
    }
}

impl Drop for SigApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

fn settle(rt: &mut Rt) {
    rt.invalidate();
    for _ in 0..3 {
        rt.frame(FRAME);
    }
}

fn owner(dir: PathBuf, pdf: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.state.open_path(pdf);
        settle(&mut rt);
        sign::start(&mut rt.state);
        settle(&mut rt);
        rt
    }));
    let mut rt = match built {
        Ok(rt) => rt,
        Err(_) => {
            let _ = ready.send(Err(Failure::assert("signature-ink/start", "panic starting app")));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt))).unwrap_or_else(|_| Err("panic in step".into()));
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

fn sample_placed_pixel(rt: &Rt, ink: usize) -> Result<[u8; 3], String> {
    let ed = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).ok_or("no editor after placement")?;
    let bytes = ed.doc.to_bytes(&SaveOptions::default()).map_err(|e| e.to_string())?;
    let doc = Document::from_bytes(bytes, None).map_err(|e| e.to_string())?;
    let bm = doc.render(&RenderRequest::page(0, 1.5), &CancelToken::new()).map_err(|e| e.to_string())?;
    let mut found = false;
    let mut darkest = [255u8; 3];
    let mut best_luma = u32::MAX;
    let mut bluest = [0u8; 3];
    let mut best_delta = i32::MIN;
    for px in bm.data.as_chunks::<4>().0 {
        if px[0] > 235 && px[1] > 235 && px[2] > 235 {
            continue;
        }
        found = true;
        let luma = u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]);
        if luma < best_luma {
            best_luma = luma;
            darkest = [px[0], px[1], px[2]];
        }
        let delta = i32::from(px[2]) - i32::from(px[0]);
        if delta > best_delta {
            best_delta = delta;
            bluest = [px[0], px[1], px[2]];
        }
    }
    if !found {
        return Err("no signature pixels rendered on page".into());
    }
    Ok(if ink == 1 { bluest } else { darkest })
}

fn snap_of(rt: &Rt, placed_pixel: Option<[u8; 3]>, placed_ink: Option<usize>) -> Snap {
    match &rt.state.edit.sg.create {
        Some(c) => Snap { dialog_open: true, ink: Some(c.ink), strokes: c.strokes.len(), placed_pixel, placed_ink },
        None => Snap { dialog_open: false, ink: None, strokes: 0, placed_pixel, placed_ink },
    }
}

fn apply(rt: &mut Rt, action: &Action, pdf_path: &Path, bug: bool) -> Result<Snap, String> {
    match action {
        Action::PickInk { ink } => {
            rt.try_click(&format!("sign-ink-{ink}")).map_err(|e| e.to_string())?;
            settle(rt);
            Ok(snap_of(rt, None, None))
        }
        Action::DrawStroke { variant } => {
            let (cx, cy) = rt.find("sign-pad").ok_or("sign-pad not visible")?;
            let dy = ((*variant % 3) as f32 - 1.0) * 18.0;
            let x0 = cx - 120.0;
            let y0 = cy + dy;
            rt.pointer_move(x0, y0);
            rt.pointer_down(x0, y0);
            rt.frame(FRAME);
            for step in 1..=8 {
                let x = x0 + step as f32 * 30.0;
                let y = y0 + if step % 2 == 0 { 10.0 } else { -10.0 };
                rt.pointer_move(x, y);
                rt.frame(FRAME);
            }
            rt.pointer_up(x0 + 240.0, y0);
            settle(rt);
            Ok(snap_of(rt, None, None))
        }
        Action::Clear => {
            rt.try_click("sign-clear").map_err(|e| e.to_string())?;
            settle(rt);
            Ok(snap_of(rt, None, None))
        }
        Action::SaveAndPlace => {
            let ink = rt.state.edit.sg.create.as_ref().map(|c| c.ink).ok_or("dialog not open")?;
            let strokes = rt.state.edit.sg.create.as_ref().map(|c| c.strokes.clone()).unwrap_or_default();
            rt.try_click("sign-save").map_err(|e| e.to_string())?;
            settle(rt);
            let (px, py) = rt.find("page-0").ok_or("page-0 not visible")?;
            if bug {
                // Planted defect: place with raw linear RGB (pre-fix bug) instead of sRGB.
                let c = sign::ink_color(ink);
                let bad_sig = reader_ops::edit::sign::drawn(&strokes, 2.5, [c.r, c.g, c.b]).map_err(|e| e.to_string())?;
                let (id, date) = reader_ops::edit::annots::stamp();
                let _ = reader_desktop::edit::apply(&mut rt.state, Op::AddSignature { page: 0, rect: [150.0, 200.0, 350.0, 250.0], sig: bad_sig, id, date });
                rt.state.edit.sg.placing = None;
            } else {
                rt.pointer_move(px, py);
                rt.pointer_down(px, py);
                rt.frame(FRAME);
                rt.pointer_up(px, py);
            }
            settle(rt);
            let pixel = sample_placed_pixel(rt, ink)?;
            // Reset to a clean blank page and reopen the New Signature dialog for the next cycle.
            rt.state.close_tab(0);
            settle(rt);
            if rt.state.edit.closing.is_some() {
                rt.try_click("dont-save").map_err(|e| e.to_string())?;
                settle(rt);
            }
            rt.state.open_path(pdf_path.to_path_buf());
            settle(rt);
            sign::start(&mut rt.state);
            settle(rt);
            // If a signature was saved, `sign::start` arms placement instead of opening create;
            // open the dialog cleanly via menu -> sign-new.
            if rt.state.edit.sg.create.is_none() {
                rt.state.edit.sg.placing = None;
                rt.state.edit.sg.menu_open = true;
                settle(rt);
                rt.try_click("sign-new").map_err(|e| e.to_string())?;
                settle(rt);
            }
            Ok(snap_of(rt, Some(pixel), Some(ink)))
        }
    }
}

pub struct SignatureInkHost;

impl Host for SignatureInkHost {
    type App = SigApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<SigApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        SigApp::start(dir, ctx.bug.as_deref() == Some(BUG))
    }

    fn act(&self, app: &mut SigApp, action: Action, _ctx: &HostCtx) -> Result<Snap, Failure> {
        let pdf = app.pdf_path.clone();
        let bug = app.bug;
        app.run(move |rt| apply(rt, &action, &pdf, bug)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &SigApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|rt| Ok(snap_of(rt, None, None))).ok()
    }
}

pub struct SignatureInk;

impl Test for SignatureInk {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Signature draw ink colour selection propagates to live pad state and placed PDF rendered pixels".into()),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SignatureInkHost)
    }

    fn state(&self) -> Model {
        Model { dialog_open: true, ink: 0, strokes: 0, placements: 0 }
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let mut out = vec![
            Choice::exact(Action::PickInk { ink: 0 }).weight(2),
            Choice::exact(Action::PickInk { ink: 1 }).weight(3),
            Choice::exact(Action::DrawStroke { variant: 0 }).weight(4),
            Choice::exact(Action::DrawStroke { variant: 1 }).weight(3),
        ];
        if w.state.strokes > 0 {
            out.push(Choice::exact(Action::Clear).weight(1));
            out.push(Choice::exact(Action::SaveAndPlace).weight(4));
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        match &action {
            Action::PickInk { ink } => w.state.ink = *ink,
            Action::DrawStroke { .. } => w.state.strokes += 1,
            Action::Clear => w.state.strokes = 0,
            Action::SaveAndPlace => {
                w.state.placements += 1;
                w.state.ink = 0;
                w.state.strokes = 0;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match sent.decode::<Action>()? {
            Action::PickInk { ink } => {
                if snap.ink != Some(ink) {
                    return Err(Failure::assert("ink-selected", format!("expected ink {ink}, got {:?}", snap.ink)));
                }
                let rgb = sign::ink_rgb(ink);
                if ink == 1 && !(rgb[2] > 0.80 && rgb[1] > 0.35 && rgb[0] < 0.05) {
                    return Err(Failure::assert("blue-ink-srgb", format!("blue ink sRGB out of range: {rgb:?}")));
                }
            }
            Action::DrawStroke { .. } => {
                if snap.strokes == 0 {
                    return Err(Failure::assert("stroke-count", "expected stroke after drag"));
                }
            }
            Action::Clear => {
                if snap.strokes != 0 {
                    return Err(Failure::assert("clear", format!("expected 0 strokes after clear, got {}", snap.strokes)));
                }
            }
            Action::SaveAndPlace => {
                let ink = snap.placed_ink.ok_or_else(|| Failure::assert("placed-ink", "missing placed ink"))?;
                let px = snap.placed_pixel.ok_or_else(|| Failure::assert("placed-pixel", "no placed pixel sampled"))?;
                if ink == 1 {
                    // Blue signature placed on PDF must render unmistakably blue (matching #0069db), not dark/black.
                    let ok = px[2] >= 180 && px[1] >= 80 && px[0] <= 40 && i32::from(px[2]) - i32::from(px[0]) >= 150;
                    if !ok {
                        return Err(Failure::assert("placed-blue-pixel", format!("blue signature rendered as {px:?} (expected ~[0, 105, 219])")));
                    }
                } else {
                    let ok = px[0] <= 60 && (i32::from(px[2]) - i32::from(px[0])).abs() <= 20;
                    if !ok {
                        return Err(Failure::assert("placed-black-pixel", format!("black signature rendered as {px:?} (expected neutral dark)")));
                    }
                }
            }
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        if snap.dialog_open != w.state.dialog_open {
            return Err(Failure::assert("dialog-open", format!("expected {}, got {}", w.state.dialog_open, snap.dialog_open)));
        }
        if snap.ink != Some(w.state.ink) {
            return Err(Failure::assert("live-ink", format!("expected ink {}, got {:?}", w.state.ink, snap.ink)));
        }
        if snap.strokes != w.state.strokes {
            return Err(Failure::assert("live-strokes", format!("expected {} strokes, got {}", w.state.strokes, snap.strokes)));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(SignatureInk)]
}