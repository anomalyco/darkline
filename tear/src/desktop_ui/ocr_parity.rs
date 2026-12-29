//! Native desktop OCR parity (#692, #683, #760): randomized sequences of toggling `auto-ocr`,
//! switching tabs and pages, starting and cancelling `recognize_all`, running `recognize_page`,
//! and running `save_searchable_to` (the headless entry point behind `Save searchable PDF…`).
//! On Linux, `Desktop::start` installs empty placeholder models so trials never hit the network;
//! `SaveSearchable` therefore seeds synthetic OCR words on the pages and verifies the embedding
//! and reopen-search path (live end-to-end recognition runs against Apple Vision on macOS).
//!
//! Invariants checked after every step:
//! - While `auto-ocr` is off, `ocr.auto_enqueued()` never grows and `ocr.auto_busy()` is false.
//! - Turning `auto-ocr` off persists `auto-ocr = false` in `settings.toml` (and turning it on
//!   removes the override, keeping the default-on file minimal).
//! - `OCR_RECOGNIZE_ALL` and `OCR_SAVE_SEARCHABLE` are exposed in `File` and the command palette
//!   and enabled while a document tab is active.
//! - `Settings ▸ Text recognition` is shown on `ocr-native` and mounts `auto-ocr-switch`.
//! - `cancel_batch` immediately clears any active batch or saving prompt.
//! - `save_searchable_to` on a document with recognised words writes a valid PDF whose embedded
//!   text layer is found by `Document::search` on a fresh reopen with no OCR cache, and shows a
//!   completion toast with an active `Countdown`.
//! - `--plant-bug` (`desktop-ui-ocr-parity-auto-leak`) leaves automatic recognition firing when
//!   `auto-ocr` is toggled off, which the invariant catches deterministically.

use super::{Desktop, FRAME, Pdf, settle, snap, stream};
use crate::common;
use reader_core::{CancelToken, Document, OcrLine, OcrPage, OcrWord, Point, Quad, SearchOptions};
use reader_desktop::ocr::{self, DoneKind, WebOcrErrorKind, WebOcrPrompt};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-ocr-parity";
const BUG: &str = "desktop-ui-ocr-parity-auto-leak";
const BUG_NO_TOAST: &str = "desktop-ui-ocr-parity-no-recognized-toast";
const PAGES: usize = 3;

/// A 3-page PDF of full-page raster scans (no text layer).
fn scan_fixture(tag: u8) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>");
    for i in 0..PAGES {
        p.str(3 + i, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /XObject << /Im1 7 0 R >> >> /Contents 6 0 R >>");
    }
    p.str(6, stream("q 300 0 0 400 0 0 cm /Im1 Do Q", ""));
    let byte = (b'0' + (tag % 10)) as char;
    p.str(7, format!("<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 64 >>\nstream\n{}\nendstream", byte.to_string().repeat(64)));
    p.finish()
}

fn synthetic_ocr(word: &str) -> OcrPage {
    OcrPage {
        engine: "tear".into(),
        ms: 1.0,
        regions: Vec::new(),
        lines: vec![OcrLine {
            words: vec![OcrWord {
                text: word.into(),
                quad: Quad { points: [Point::new(20.0, 40.0), Point::new(160.0, 40.0), Point::new(160.0, 62.0), Point::new(20.0, 62.0)] },
                confidence: 0.99,
            }],
            block: 0,
            rtl: false,
            hyphenated: false,
        }],
    }
}

pub(super) struct OcrParity;

pub(super) struct Trial {
    desktop: Desktop,
    dir: PathBuf,
    auto_on: bool,
    saves: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    SetAuto { on: bool },
    SwitchTab { tab: usize },
    GoToPage { page: usize },
    RecognizePage,
    RecognizeAll,
    RecognizeAllDoneToast,
    CancelBatch,
    SaveSearchable,
    OpenSettings,
}

impl Host for OcrParity {
    type App = Trial;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Trial, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let a = dir.join("scan-a.pdf");
        let b = dir.join("scan-b.pdf");
        std::fs::write(&a, scan_fixture(1)).map_err(|e| Failure::assert("fixture-a", e.to_string()))?;
        std::fs::write(&b, scan_fixture(2)).map_err(|e| Failure::assert("fixture-b", e.to_string()))?;
        let desktop = Desktop::start(dir.clone())?;
        desktop
            .run(move |rt| {
                // Start with auto-ocr OFF before opening the scan tabs so we also test a clean
                // zero-auto-job open, and avoid blocking headless frames on OCR.
                rt.state.settle = true;
                ocr::set_auto_enabled(&mut rt.state, false);
                let before = rt.state.ocr.auto_enqueued();
                rt.state.open_path(a);
                rt.state.open_path(b);
                settle(rt);
                if rt.state.ocr.auto_enqueued() != before || rt.state.ocr.auto_busy() {
                    return Err(format!("auto OCR fired while off on open: before={before} after={}", rt.state.ocr.auto_enqueued()));
                }
                // Shared OCR commands must be registered with the "ocr" palette alias, and
                // save-searchable-pdf must stay disabled until an OCR layer is actually available.
                for id in ["recognise-text-on-this-page", "recognise-all-pages", "save-searchable-pdf"] {
                    let Some(cmd) = reader_desktop::commands::by_id(id) else {
                        return Err(format!("missing command {id}"));
                    };
                    if !cmd.in_palette() {
                        return Err(format!("command {id} missing from palette"));
                    }
                    if !cmd.keywords().is_some_and(|kw| kw.split(',').any(|k| k.trim().eq_ignore_ascii_case("ocr"))) {
                        return Err(format!("command {id} missing ocr keyword: {:?}", cmd.keywords()));
                    }
                    if id == "save-searchable-pdf" && cmd.is_enabled(&rt.state) {
                        return Err("save-searchable-pdf should stay hidden/disabled before any OCR layer exists".into());
                    }
                }
                Ok(snap(rt))
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Trial { desktop, dir, auto_on: false, saves: 0 })
    }

    fn act(&self, trial: &mut Trial, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        let planted_no_toast = ctx.bug.as_deref() == Some(BUG_NO_TOAST);
        let dir = trial.dir.clone();
        let save_idx = trial.saves;
        if matches!(action, Action::SaveSearchable) {
            trial.saves += 1;
        }
        let prev_auto = trial.auto_on;
        let next_auto = match action {
            Action::SetAuto { on } => on,
            _ => prev_auto,
        };
        trial.auto_on = next_auto;

        trial
            .desktop
            .run(move |rt| {
                let before_enqueued = rt.state.ocr.auto_enqueued();
                match action {
                    Action::SetAuto { on } => {
                        if planted && !on {
                            // Planted fault: ignore turning auto-ocr off (leave it enabled and
                            // poke visible pages so automatic OCR still runs).
                            ocr::set_auto_enabled(&mut rt.state, true);
                            if let Some(doc) = rt.state.tab().and_then(|t| t.doc.clone()) {
                                rt.state.ocr.forget(doc.id());
                                ocr::visible(&mut rt.state, &doc, 0..1);
                            }
                        } else {
                            ocr::set_auto_enabled(&mut rt.state, on);
                        }
                        if !planted {
                            if ocr::auto_enabled() != on {
                                return Err(format!("auto_enabled() != {on}"));
                            }
                            let exported = reader_desktop::config::export();
                            if on && exported.contains("auto-ocr") {
                                return Err(format!("default-on auto-ocr should be omitted from settings.toml: {exported}"));
                            }
                            if !on && !exported.contains("auto-ocr = false") {
                                return Err(format!("auto-ocr = false missing from settings.toml: {exported}"));
                            }
                        }
                    }
                    Action::SwitchTab { tab } => {
                        if tab < rt.state.tabs.len() {
                            rt.state.active = tab;
                        }
                        rt.invalidate();
                        rt.frame(FRAME);
                        let _ = reader_desktop::tiles::sync(&mut rt.state);
                    }
                    Action::GoToPage { page } => {
                        rt.state.go_to_page(page.min(PAGES - 1), None);
                        rt.invalidate();
                        rt.frame(FRAME);
                        if let Some(doc) = rt.state.tab().and_then(|t| t.doc.clone()) {
                            ocr::visible(&mut rt.state, &doc, page.min(PAGES - 1)..(page.min(PAGES - 1) + 1));
                        }
                    }
                    Action::RecognizePage => {
                        ocr::recognize_page(&mut rt.state);
                        rt.invalidate();
                        rt.frame(FRAME);
                    }
                    Action::RecognizeAll => {
                        ocr::recognize_all(&mut rt.state);
                        rt.invalidate();
                        rt.frame(FRAME);
                    }
                    Action::RecognizeAllDoneToast => {
                        let Some(doc) = rt.state.tab().and_then(|t| t.doc.clone()) else {
                            return Err("no active document".into());
                        };
                        let doc_id = doc.id();
                        for p in 0..doc.page_count() {
                            doc.set_ocr(p, synthetic_ocr(&format!("RECDONEP{p}"))).map_err(|e| e.to_string())?;
                        }
                        rt.pointer_move(0.0, 0.0);
                        ocr::dismiss_done(&mut rt.state);
                        ocr::recognize_all(&mut rt.state);
                        if planted_no_toast {
                            ocr::dismiss_done(&mut rt.state);
                        }
                        rt.invalidate();
                        rt.frame(FRAME);
                        let Some((kind, _, timer)) = ocr::done_toast(&rt.state) else {
                            return Err("RecognizeAll on recognised scan did not show completion toast".into());
                        };
                        if kind != (DoneKind::Recognized { doc_id }) || timer.until.is_none() {
                            return Err(format!("unexpected done_toast kind={kind:?} until={:?}", timer.until));
                        }
                        for key in ["ocr-recognized-pill", "ocr-recognized-save", "ocr-recognized-close", "ocr-recognized-time"] {
                            if rt.find(key).is_none() {
                                return Err(format!("recognized toast did not mount {key}"));
                            }
                        }
                        crate::ui_geometry::require_clean(rt, "ocr-recognized-toast")?;
                        // With an OCR layer present on the active document, Save searchable PDF…
                        // promotes into the top saving group of the burger menu right after Save as….
                        let cmd_key = |id: &str| {
                            reader_desktop::commands::all()
                                .iter()
                                .enumerate()
                                .find(|(_, c)| c.is_command() && c.id() == id)
                                .map(|(i, _)| format!("own-menu-{i}"))
                                .unwrap_or_default()
                        };
                        let save_as_key = cmd_key("save-as");
                        let searchable_key = cmd_key("save-searchable-pdf");
                        rt.try_click("app-menu").map_err(|e| e.to_string())?;
                        settle(rt);
                        let sa_pos = rt.find(&save_as_key);
                        let sp_pos = rt.find(&searchable_key);
                        if !(sa_pos.is_some() && sp_pos.is_some() && sa_pos.unwrap().1 < sp_pos.unwrap().1) {
                            return Err(format!("Save searchable PDF ({searchable_key}={sp_pos:?}) not promoted below Save as ({save_as_key}={sa_pos:?}) in burger menu with OCR layer"));
                        }
                        rt.key(reader_desktop::rune::KeyEvent { key: reader_desktop::rune::Key::Escape, mods: reader_desktop::rune::Mods::default() });
                        settle(rt);
                        rt.pointer_move(0.0, 0.0);
                        rt.frame(FRAME);
                        // Hovering the toast pauses its countdown (DESIGN.md).
                        let (px, py) = rt.find("ocr-recognized-pill").ok_or("missing ocr-recognized-pill")?;
                        rt.pointer_move(px, py);
                        rt.frame(FRAME);
                        if ocr::done_toast(&rt.state).and_then(|(_, _, t)| t.until).is_some() {
                            return Err("hovering ocr-recognized-pill did not pause countdown".into());
                        }
                        rt.pointer_move(0.0, 0.0);
                        rt.frame(FRAME);
                        if ocr::done_toast(&rt.state).and_then(|(_, _, t)| t.until).is_none() {
                            return Err("leaving ocr-recognized-pill did not resume countdown".into());
                        }
                        // Switching to the other tab hides the document-scoped toast so its action
                        // cannot fire on the wrong tab, and switching back restores it cleanly.
                        let cur = rt.state.active;
                        let other = (cur + 1) % rt.state.tabs.len();
                        rt.state.active = other;
                        rt.invalidate();
                        rt.frame(FRAME);
                        if rt.find("ocr-recognized-pill").is_some() {
                            return Err("recognized toast leaked onto another tab".into());
                        }
                        rt.state.active = cur;
                        rt.invalidate();
                        rt.frame(FRAME);
                        if rt.find("ocr-recognized-save").is_none() {
                            return Err("recognized toast did not reappear on its tab".into());
                        }
                        // Clicking close dismisses the toast immediately.
                        rt.try_click("ocr-recognized-close").map_err(|e| e.to_string())?;
                        rt.pointer_move(0.0, 0.0);
                        rt.invalidate();
                        rt.frame(FRAME);
                        if ocr::done_toast(&rt.state).is_some() || rt.find("ocr-recognized-pill").is_some() {
                            return Err("ocr-recognized-close did not dismiss toast".into());
                        }
                    }
                    Action::CancelBatch => {
                        ocr::cancel_batch(&mut rt.state);
                        if matches!(ocr::web_prompt(&rt.state), Some(WebOcrPrompt::Batch { .. } | WebOcrPrompt::Saving { .. })) {
                            return Err(format!("cancel_batch left prompt active: {:?}", ocr::web_prompt(&rt.state)));
                        }
                    }
                    Action::SaveSearchable => {
                        let Some(doc) = rt.state.tab().and_then(|t| t.doc.clone()) else {
                            return Err("no active document".into());
                        };
                        let token = format!("TEARWORD{save_idx}");
                        for p in 0..doc.page_count() {
                            doc.set_ocr(p, synthetic_ocr(&format!("{token}P{p}"))).map_err(|e| e.to_string())?;
                        }
                        let dst = dir.join(format!("out-{save_idx}.pdf"));
                        ocr::save_searchable_to(&mut rt.state, dst.clone());
                        if !matches!(ocr::web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 0, total }) if total == PAGES) {
                            return Err(format!("save_searchable_to did not enter Saving prompt: {:?}", ocr::web_prompt(&rt.state)));
                        }
                        rt.invalidate();
                        rt.frame(FRAME);
                        if matches!(ocr::web_prompt(&rt.state), Some(WebOcrPrompt::Saving { .. })) {
                            for key in ["ocr-web-saving", "ocr-web-line", "ocr-web-saving-cancel"] {
                                if rt.find(key).is_none() {
                                    return Err(format!("Saving prompt did not mount {key}"));
                                }
                            }
                        }
                        let start = Instant::now();
                        loop {
                            let _ = ocr::finished(&mut rt.state);
                            if ocr::done_toast(&rt.state).is_some() {
                                break;
                            }
                            if let Some(WebOcrPrompt::Error { kind: WebOcrErrorKind::SaveFailed, detail, .. }) = ocr::web_prompt(&rt.state) {
                                return Err(format!("save_searchable_to failed: {detail}"));
                            }
                            if start.elapsed() > Duration::from_secs(10) {
                                return Err(format!("save_searchable_to timed out (prompt={:?})", ocr::web_prompt(&rt.state)));
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        if matches!(ocr::web_prompt(&rt.state), Some(WebOcrPrompt::Saving { .. })) {
                            return Err(format!("save_searchable_to left Saving prompt active: {:?}", ocr::web_prompt(&rt.state)));
                        }
                        let reopened = Document::open(&dst).map_err(|e| format!("reopen {}: {e}", dst.display()))?;
                        let cancel = CancelToken::new();
                        let needle = format!("{token}P0");
                        let mut found = false;
                        reopened
                            .search(&needle, SearchOptions::default(), 0..reopened.page_count(), &cancel, |_, hits| {
                                if !hits.is_empty() {
                                    found = true;
                                }
                                !found
                            })
                            .map_err(|e| e.to_string())?;
                        if !found {
                            return Err(format!("reopened searchable PDF missing {needle}"));
                        }
                    }
                    Action::OpenSettings => {
                        rt.state.settings.open = true;
                        rt.state.settings.restore("text-recognition");
                        rt.invalidate();
                        rt.frame(FRAME);
                        if rt.find("auto-ocr-switch").is_none() {
                            return Err("Settings ▸ Text recognition did not mount auto-ocr-switch".into());
                        }
                        rt.state.settings.open = false;
                        rt.invalidate();
                        rt.frame(FRAME);
                    }
                }

                // Core invariant: while auto-ocr is supposed to be off, zero new auto jobs are
                // queued and zero auto jobs remain queued or running.
                if !next_auto {
                    let after_enqueued = rt.state.ocr.auto_enqueued();
                    if after_enqueued != before_enqueued {
                        return Err(format!("auto OCR queued {} job(s) while off after {action:?}", after_enqueued - before_enqueued));
                    }
                    if rt.state.ocr.auto_busy() {
                        return Err(format!("auto OCR still busy while off after {action:?}"));
                    }
                }
                Ok(snap(rt))
            })
            .map(drop)
            .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for OcrParity {
    type State = ();
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo { id: HOST.into(), max_steps: Some(8), bug: Some(BUG.into()), ..Default::default() }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, OcrParity)
    }

    fn state(&self) {}

    fn choices(&self, _: &World<'_, ()>) -> Vec<Choice<Action>> {
        vec![
            Choice::exact(Action::SetAuto { on: false }),
            Choice::exact(Action::SetAuto { on: true }),
            Choice::exact(Action::SwitchTab { tab: 0 }),
            Choice::exact(Action::SwitchTab { tab: 1 }),
            Choice::exact(Action::GoToPage { page: 0 }),
            Choice::exact(Action::GoToPage { page: 1 }),
            Choice::exact(Action::GoToPage { page: 2 }),
            Choice::exact(Action::RecognizePage),
            Choice::exact(Action::RecognizeAll),
            Choice::exact(Action::RecognizeAllDoneToast).weight(3),
            Choice::exact(Action::CancelBatch),
            Choice::exact(Action::SaveSearchable),
            Choice::exact(Action::OpenSettings),
        ]
    }

    fn act(&self, w: &mut World<'_, ()>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }
}
