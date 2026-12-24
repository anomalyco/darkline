//! Entering presentation after Read exits: the first presented frame already shows the page's
//! real pixels (the page view's preview, reused before the full-size slide lands), never a black
//! stage with only the HUD. The host checks the first frame after F5 before the render worker can
//! land; --plant-bug removes the rendered preview so the old black first frame comes back.

use super::{DECK, Desktop, Rt, finish_tiles, key, name, settle, snap, write_fixtures};
use crate::common;
use reader_desktop::rune::{Key, Mods};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-present-frame";
const BUG: &str = "desktop-ui-present-black-first-frame";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum PresentAction {
    EnterRead,
    ExitRead,
    Present,
}

pub(super) struct PresentFrame;

struct PresentFrameHost;

/// The page presented by the first frame after Presentation, covered by one image instance.
fn check_first_frame(rt: &Rt) -> Result<(), String> {
    if !reader_desktop::present::is_active(&rt.state) {
        return Err("F5 did not enter presentation".into());
    }
    let (stage, _) = rt.presented("present").ok_or("the presentation layer is not drawn on its first frame")?;
    if stage[2] <= 0.0 || stage[3] <= 0.0 {
        return Err(format!("the presentation layer has a degenerate stage {stage:?}"));
    }
    let (page, expected) = {
        let tab = rt.state.tab().ok_or("no tab")?;
        let doc = tab.doc.as_ref().ok_or("no document")?;
        let page = reader_desktop::present::snapshot(&rt.state).ok_or("no presentation snapshot")?.page;
        let r = reader_desktop::present::page_rect(doc, page, [stage[2], stage[3]]);
        (page, [r.x, r.y, r.w, r.h])
    };
    let (rect, opacity) = rt.presented("present-page").ok_or("the first presentation frame has no page: the stage is black")?;
    if opacity < 0.999 {
        return Err(format!("the first presentation frame's page has opacity {opacity}"));
    }
    if (0..4).any(|i| (rect[i] - expected[i]).abs() > 2.0) {
        return Err(format!("the first presentation frame's page {rect:?} does not cover page {page} at {expected:?}"));
    }
    let scale = rt.state.scale;
    let want = [rect[0] * scale, rect[1] * scale, rect[2] * scale, rect[3] * scale];
    let tolerance = 2.0 * scale.max(1.0);
    let painted = rt.instances.iter().any(|inst| {
        inst.params[1] == reader_desktop::rune::render::KIND_IMAGE && (0..4).all(|i| (inst.rect[i] - want[i]).abs() <= tolerance)
    });
    if !painted {
        return Err(format!("the first presentation frame has no page image instance covering {want:?}"));
    }
    Ok(())
}

impl Host for PresentFrameHost {
    type App = Desktop;
    type Action = PresentAction;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        write_fixtures(&dir)?;
        let app = Desktop::start(dir.clone())?;
        app.run(move |rt| {
            rt.state.open_path(dir.join(name(DECK)));
            settle(rt);
            finish_tiles(&mut rt.state)?;
            settle(rt);
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: PresentAction, ctx: &HostCtx) -> Result<(), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        app.run(move |rt| {
            match action {
                PresentAction::EnterRead => {
                    if !reader_desktop::reading::active(&rt.state) {
                        reader_desktop::reading::toggle(&mut rt.state);
                    }
                    settle(rt);
                }
                PresentAction::ExitRead => {
                    if reader_desktop::reading::active(&rt.state) {
                        reader_desktop::reading::toggle(&mut rt.state);
                    }
                    settle(rt);
                }
                PresentAction::Present => {
                    if planted {
                        // The old entry did not reuse the page view's preview: drop it as if the
                        // page view had never rendered the page.
                        let doc_id = rt.state.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id());
                        if let Some(id) = doc_id {
                            rt.state.renderer.forget(id);
                        }
                        rt.state.tiles.clear();
                        rt.state.staged.clear();
                    }
                    #[cfg(target_os = "macos")]
                    key(rt, Key::Text("p".into()), Mods { cmd: true, alt: true, ..Mods::default() });
                    #[cfg(not(target_os = "macos"))]
                    key(rt, Key::Function(5), Mods::default());
                    check_first_frame(rt)?;
                }
            }
            Ok(snap(rt))
        })
        .map(drop)
        .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for PresentFrame {
    type State = u8;
    type Action = PresentAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Entering presentation after Read exits: the first frame after F5 already covers the stage with the page's real pixels, not a black stage under the HUD".into()),
            max_steps: Some(3),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PresentFrameHost)
    }

    fn state(&self) -> u8 {
        0
    }

    fn choices(&self, w: &World<'_, u8>) -> Vec<Choice<PresentAction>> {
        use PresentAction::*;
        match *w.state {
            0 => vec![Choice::exact(EnterRead)],
            1 => vec![Choice::exact(ExitRead)],
            2 => vec![Choice::exact(Present)],
            _ => Vec::new(),
        }
    }

    fn act(&self, w: &mut World<'_, u8>, action: PresentAction) -> Result<(), Failure> {
        w.send(HOST, action);
        *w.state += 1;
        Ok(())
    }
}

const HOST_CYCLE: &str = "desktop-ui-present-cycle";
const BUG_CYCLE_STALE_FS: &str = "desktop-ui-present-cycle-stale-fullscreen";
const BUG_CYCLE_CLARITY: &str = "desktop-ui-present-cycle-clarity-cap";

/// Realistic display presets (logical points, host scale) including fractional KDE Plasma Wayland
/// scales and 4K 2x HiDPI.
const DISPLAYS: &[((f32, f32), f32)] = &[
    ((1920.0, 1080.0), 1.0),
    ((1536.0, 864.0), 1.25),
    ((1706.6666, 960.0), 1.5),
    ((1097.1428, 617.1428), 1.75),
    ((1920.0, 1080.0), 2.0),
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum CycleAction {
    EnterPresent,
    ExitPresent { confirm_now: bool },
    ConfirmUnfullscreen,
    ToggleOsFullscreen,
    SetDisplay(usize),
    NextSlide,
}

/// Two-slide widescreen deck without `/Dur` auto-advance:
/// - Page 0: 16:9 (960x540 pt) -> 3840x2160 = 8.29M px on 4K (exceeds old 6M cap).
/// - Page 1: Beamer 16:9 (453.543x255.118 pt) -> scale 8.47x on 4K (exceeds old 8.0x clamp).
fn wide_slides_pdf() -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    let mut push_obj = |body: &[u8]| {
        offsets.push(pdf.len());
        pdf.extend_from_slice(body);
    };
    push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
    push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n");
    push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 960 540] /Resources << /Font << /F1 6 0 R >> >> /Contents 5 0 R >> endobj\n");
    push_obj(b"4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 453.543 255.118] /Resources << /Font << /F1 6 0 R >> >> /Contents 5 0 R >> endobj\n");
    let content = b"BT /F1 24 Tf 36 180 Td (Presentation Clarity 4K) Tj ET\n";
    push_obj(format!("5 0 obj << /Length {} >>\nstream\n{}\nendstream\nendobj\n", content.len(), String::from_utf8_lossy(content)).as_bytes());
    push_obj(b"6 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj\n");
    let xref = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
    pdf
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct CycleState {
    presenting: bool,
    os_full_screen: bool,
    pre_present_full_screen: bool,
    pending_unfullscreen: bool,
    display_idx: usize,
    cycles_completed: u8,
}

pub(super) struct PresentCycle;

struct PresentCycleHost;

fn send_present_key(rt: &mut Rt) {
    #[cfg(target_os = "macos")]
    key(rt, Key::Text("p".into()), Mods { cmd: true, alt: true, ..Mods::default() });
    #[cfg(not(target_os = "macos"))]
    key(rt, Key::Function(5), Mods::default());
}

fn wait_settled_frame(rt: &mut Rt) -> Result<(u32, u32), String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        rt.frame(super::FRAME);
        if let Some(size) = reader_desktop::present::snapshot(&rt.state).and_then(|s| s.current).map(|px| px.size()) {
            rt.frame(super::FRAME);
            return Ok(size);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Err("presentation full-res frame never landed".into())
}

/// #737 invariant: the settled presentation bitmap covers full physical display pixels (never
/// downscaled by a 6M cap or scale 8 clamp) and is drawn 1:1 unit-aligned with zero bilinear blur.
fn check_clarity(rt: &mut Rt, display_idx: usize) -> Result<(), String> {
    let size = wait_settled_frame(rt)?;
    check_clarity_frame(rt, display_idx, size)
}

fn check_clarity_frame(rt: &Rt, display_idx: usize, (bw, bh): (u32, u32)) -> Result<(), String> {
    let (win, scale) = DISPLAYS[display_idx];
    let sw_px = (win.0 * scale).round();
    let sh_px = (win.1 * scale).round();
    let (page_w, page_h) = {
        let tab = rt.state.tab().ok_or("no tab")?;
        let doc = tab.doc.as_ref().ok_or("no doc")?;
        let page = reader_desktop::present::snapshot(&rt.state).ok_or("no snapshot")?.page;
        let sz = doc.page_size(page).map_err(|e| format!("page size: {e:?}"))?;
        (sz.w, sz.h)
    };
    let k = (sw_px / page_w).min(sh_px / page_h);
    let want_w = ((page_w * k) + 1e-3).floor().max(1.0) as u32;
    let want_h = ((page_h * k) + 1e-3).floor().max(1.0) as u32;
    if bw + 1 < want_w || bh + 1 < want_h {
        return Err(format!(
            "presentation rendered below native pixels at {win:?}@{scale}x: got {bw}x{bh}, expected at least {want_w}x{want_h}"
        ));
    }
    let img = rt
        .instances
        .iter()
        .find(|inst| {
            inst.params[1] == reader_desktop::rune::render::KIND_IMAGE
                && (inst.uv[2] - bw as f32).abs() <= 0.5
                && (inst.uv[3] - bh as f32).abs() <= 0.5
        })
        .ok_or_else(|| format!("no KIND_IMAGE instance for {bw}x{bh} presentation bitmap"))?;
    let dw = (img.uv[2] - img.rect[2]).abs();
    let dh = (img.uv[3] - img.rect[3]).abs();
    if dw > 1.0 / 4096.0 || dh > 1.0 / 4096.0 {
        return Err(format!(
            "presentation image is not 1:1 unit-aligned at {win:?}@{scale}x (rect={:?}, uv={:?}, dw={dw}, dh={dh})",
            img.rect, img.uv
        ));
    }
    Ok(())
}

struct CycleApp {
    desktop: Desktop,
    display_idx: usize,
    presenting: bool,
    pre_present_fs: bool,
    os_fs: bool,
    pending_unfullscreen: bool,
    saw_first_exit: bool,
}

impl Host for PresentCycleHost {
    type App = CycleApp;
    type Action = CycleAction;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<CycleApp, Failure> {
        let dir = common::trial_dir(ctx, HOST_CYCLE)?;
        let slides = dir.join("wide_slides.pdf");
        std::fs::write(&slides, wide_slides_pdf()).map_err(|e| Failure::assert(HOST_CYCLE, format!("write slides: {e}")))?;
        let desktop = Desktop::start(dir.clone())?;
        desktop
            .run(move |rt| {
                let (win, scale) = DISPLAYS[0];
                rt.set_viewport(win, scale);
                rt.state.open_path(slides);
                settle(rt);
                finish_tiles(&mut rt.state)?;
                settle(rt);
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
        Ok(CycleApp { desktop, display_idx: 0, presenting: false, pre_present_fs: false, os_fs: false, pending_unfullscreen: false, saw_first_exit: false })
    }

    fn act(&self, app: &mut CycleApp, action: CycleAction, ctx: &HostCtx) -> Result<(), Failure> {
        let bug_stale_fs = ctx.bug.as_deref() == Some(BUG_CYCLE_STALE_FS);
        let bug_clarity = ctx.bug.as_deref() == Some(BUG_CYCLE_CLARITY);
        let display_idx = app.display_idx;
        let pre_fs = app.pre_present_fs;
        let os_fs = app.os_fs;
        let saw_first_exit = app.saw_first_exit;
        match action {
            CycleAction::EnterPresent => {
                let app_was_pending = app.pending_unfullscreen;
                let effective_os_fs = if app_was_pending { false } else { os_fs };
                let entered_fs = app
                    .desktop
                    .run(move |rt| {
                        // Planted #738 bug: stale present.full_screen=true left over after cycle 1 exit.
                        if bug_stale_fs && saw_first_exit {
                            reader_desktop::present::observe_full_screen(&rt.state, false);
                            reader_desktop::present::observe_full_screen(&rt.state, true);
                        }
                        let _ = rt.take_full_screen_request();
                        send_present_key(rt);
                        if !reader_desktop::present::is_active(&rt.state) {
                            return Err("F5 did not enter presentation".into());
                        }
                        let req = rt.take_full_screen_request();
                        if !effective_os_fs && req != Some(reader_desktop::rune::el::FullScreenRequest::Set(true)) && !bug_stale_fs {
                            return Err(format!("expected Set(true) on enter from non-fullscreen, got {req:?}"));
                        }
                        if !app_was_pending {
                            rt.set_full_screen(true);
                            settle(rt);
                        }
                        // Planted #737 bug: simulate capped lower-res bitmap stretched across 4K.
                        if bug_clarity && display_idx == 4 {
                            rt.set_viewport((1920.0, 1080.0), 1.5);
                            settle(rt);
                            let capped_size = wait_settled_frame(rt)?;
                            rt.set_viewport((1920.0, 1080.0), 2.0);
                            rt.frame(super::FRAME);
                            check_clarity_frame(rt, display_idx, capped_size)?;
                        } else {
                            check_clarity(rt, display_idx)?;
                        }
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
                let _ = entered_fs;
                app.presenting = true;
                app.pre_present_fs = effective_os_fs;
                if !app_was_pending {
                    app.os_fs = true;
                }
            }
            CycleAction::ExitPresent { confirm_now } => {
                app.desktop
                    .run(move |rt| {
                        let _ = rt.take_full_screen_request();
                        key(rt, Key::Escape, Mods::default());
                        if reader_desktop::present::is_active(&rt.state) {
                            return Err("Esc did not exit presentation".into());
                        }
                        let req = rt.take_full_screen_request();
                        if !pre_fs {
                            if req != Some(reader_desktop::rune::el::FullScreenRequest::Set(false)) {
                                return Err(format!(
                                    "exiting presentation from non-fullscreen window must request Set(false) to restore title bar and borders, got {req:?}"
                                ));
                            }
                            if confirm_now {
                                rt.set_full_screen(false);
                            }
                        } else if req == Some(reader_desktop::rune::el::FullScreenRequest::Set(false)) {
                            return Err("exiting presentation must not leave pre-existing OS full screen".into());
                        }
                        settle(rt);
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
                app.presenting = false;
                app.saw_first_exit = true;
                if !pre_fs {
                    if confirm_now {
                        app.os_fs = false;
                        app.pending_unfullscreen = false;
                    } else {
                        app.pending_unfullscreen = true;
                    }
                }
            }
            CycleAction::ConfirmUnfullscreen => {
                let still_presenting = app
                    .desktop
                    .run(move |rt| {
                        let was_active = reader_desktop::present::is_active(&rt.state);
                        rt.set_full_screen(false);
                        settle(rt);
                        if was_active {
                            if !reader_desktop::present::is_active(&rt.state) {
                                return Err("delayed unfullscreen configure from prior cycle aborted active presentation".into());
                            }
                            // Now the new cycle's Set(true) configure arrives.
                            rt.set_full_screen(true);
                            settle(rt);
                        }
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
                let _ = still_presenting;
                app.pending_unfullscreen = false;
                app.os_fs = app.presenting;
            }
            CycleAction::NextSlide => {
                app.desktop
                    .run(move |rt| {
                        key(rt, Key::Right, Mods::default());
                        settle(rt);
                        check_clarity(rt, display_idx)?;
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
            }
            CycleAction::ToggleOsFullscreen => {
                let next_fs = !app.os_fs;
                app.desktop
                    .run(move |rt| {
                        rt.set_full_screen(next_fs);
                        settle(rt);
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
                app.os_fs = next_fs;
            }
            CycleAction::SetDisplay(idx) => {
                app.display_idx = idx;
                let (win, scale) = DISPLAYS[idx];
                app.desktop
                    .run(move |rt| {
                        rt.set_viewport(win, scale);
                        settle(rt);
                        if reader_desktop::present::is_active(&rt.state) {
                            check_clarity(rt, idx)?;
                        }
                        Ok(snap(rt))
                    })
                    .map_err(|e| Failure::assert(HOST_CYCLE, e))?;
            }
        }
        Ok(())
    }
}

impl Test for PresentCycle {
    type State = CycleState;
    type Action = CycleAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST_CYCLE.into(),
            description: Some(
                "Repeated presentation enter/exit cycles always restore non-fullscreen window chrome (#738) and render 1:1 native physical pixels across HiDPI/4K/fractional scales (#737)".into(),
            ),
            max_steps: Some(12),
            bug: Some(BUG_CYCLE_STALE_FS.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST_CYCLE, PresentCycleHost)
    }

    fn state(&self) -> CycleState {
        CycleState::default()
    }

    fn choices(&self, w: &World<'_, CycleState>) -> Vec<Choice<CycleAction>> {
        use CycleAction::*;
        let s = &w.state;
        if s.presenting {
            let mut c = vec![
                Choice::exact(ExitPresent { confirm_now: true }).weight(4),
                Choice::exact(ExitPresent { confirm_now: false }).weight(3),
                Choice::exact(NextSlide).weight(2),
            ];
            if s.pending_unfullscreen {
                c.push(Choice::exact(ConfirmUnfullscreen).weight(5));
            }
            for idx in 0..DISPLAYS.len() {
                if idx != s.display_idx {
                    c.push(Choice::exact(SetDisplay(idx)).weight(2));
                }
            }
            return c;
        }
        let mut c = vec![Choice::exact(EnterPresent).weight(6)];
        if s.pending_unfullscreen {
            c.push(Choice::exact(ConfirmUnfullscreen).weight(4));
        } else {
            c.push(Choice::exact(ToggleOsFullscreen).weight(2));
        }
        for idx in 0..DISPLAYS.len() {
            if idx != s.display_idx {
                c.push(Choice::exact(SetDisplay(idx)).weight(2));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, CycleState>, action: CycleAction) -> Result<(), Failure> {
        w.send(HOST_CYCLE, action);
        match action {
            CycleAction::EnterPresent => {
                let was_pending = w.state.pending_unfullscreen;
                w.state.presenting = true;
                w.state.pre_present_full_screen = if was_pending { false } else { w.state.os_full_screen };
                if !was_pending {
                    w.state.os_full_screen = true;
                }
            }
            CycleAction::ExitPresent { confirm_now } => {
                w.state.presenting = false;
                w.state.cycles_completed = w.state.cycles_completed.saturating_add(1);
                if !w.state.pre_present_full_screen {
                    if confirm_now {
                        w.state.os_full_screen = false;
                        w.state.pending_unfullscreen = false;
                    } else {
                        w.state.pending_unfullscreen = true;
                    }
                }
            }
            CycleAction::ConfirmUnfullscreen => {
                w.state.pending_unfullscreen = false;
                w.state.os_full_screen = w.state.presenting;
            }
            CycleAction::ToggleOsFullscreen => {
                w.state.os_full_screen = !w.state.os_full_screen;
            }
            CycleAction::SetDisplay(idx) => {
                w.state.display_idx = idx;
            }
            CycleAction::NextSlide => {}
        }
        Ok(())
    }
}
