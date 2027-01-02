//! Truncated outline title tooltips driven through the real desktop app on Rune's headless
//! Runtime: narrow, default and wide sidebars, LTR and RTL, regular outline rows, filtered rows,
//! generated outline previews, reading-mode Contents, renaming mode, whitespace-only titles, and
//! untrusted control delimiters (`\u{1e}`, `\u{1f}`).
//!
//! After every hover step: a truncated row opens a tooltip matching its exact sanitized full
//! title, a short or untruncated row opens no tooltip, a row being renamed opens no tooltip, a
//! whitespace-only title opens no tooltip, no tooltip ever contains Rune's in-band control
//! delimiters, and `a11y_audit()` stays clean.
//!
//! `--plant-bug --bug-name outline-truncated-no-tooltip` simulates the pre-fix state where
//! hovering a truncated outline row produces no tooltip; the checks must catch and shrink it.

use super::{FRAME, Pdf, WINDOW, settle};
use crate::common;
use reader_core::outline::OutlineSource;
use reader_desktop::app::App;
use reader_desktop::chrome::{SIDEBAR_MAX_W, SIDEBAR_MIN_W, SIDEBAR_W};
use reader_desktop::config;
use reader_desktop::edit::{self, bookmarks};
use reader_desktop::rune::{Env, Runtime, TextEdit};
use reader_desktop::tab::OutlineRow;
use reader_desktop::{i18n, outline, reading};
use reader_ops::edit::outline::{Entry, Target};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-outline-tooltips";
const BUG: &str = "outline-truncated-no-tooltip";
const PDF_NAME: &str = "outline_tooltips.pdf";

const SHORT_TITLE: &str = "Intro";
const MEDIUM_TITLE: &str = "Chapter 2: Outline Title Truncated Narrow";
const LONG_TITLE: &str = "Chapter 1: A Deliberately Very Long Outline Entry Title That Exceeds Even Maximum Sidebar Widths Across Desktop Reading Mode And Outline Panels With Plenty Of Extra Words To Guarantee Ellipsis Truncation";
const DELIM_RAW: &str = "Appendix A: Untrusted\u{1f}Ctrl+K\u{1e}Injected Row With Plenty Of Extra Words To Guarantee Ellipsis Truncation Even At Maximum Sidebar Width Across Outline And Reading Contents Panels";
const DELIM_CLEAN: &str = "Appendix A: Untrusted Ctrl+K Injected Row With Plenty Of Extra Words To Guarantee Ellipsis Truncation Even At Maximum Sidebar Width Across Outline And Reading Contents Panels";
const BLANK_TITLE: &str = "                                                                                          ";

const WIDTHS: [f32; 3] = [SIDEBAR_MIN_W, SIDEBAR_W, SIDEBAR_MAX_W];

fn fixture_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R /PageMode /UseOutlines >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>");
    for (i, at) in [3, 4, 5].into_iter().enumerate() {
        p.str(
            at,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 9 0 R >> >> /Contents {} 0 R >>",
                6 + i
            ),
        );
        p.str(6 + i, super::stream(&super::page_text(&format!("Section {}", i + 1)), ""));
    }
    p.str(9, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.str(10, "<< /Type /Outlines /First 11 0 R /Last 12 0 R /Count 2 >>");
    p.str(11, format!("<< /Title ({SHORT_TITLE}) /Parent 10 0 R /Next 12 0 R /Dest [3 0 R /Fit] >>"));
    p.str(12, format!("<< /Title ({LONG_TITLE}) /Parent 10 0 R /Prev 11 0 R /Dest [4 0 R /Fit] >>"));
    p.finish()
}

fn fixture_rows() -> Vec<OutlineRow> {
    vec![
        OutlineRow { depth: 0, title: SHORT_TITLE.into(), page: Some(0), top: None, open: true, action: None },
        OutlineRow { depth: 0, title: LONG_TITLE.into(), page: Some(1), top: None, open: true, action: None },
        OutlineRow { depth: 0, title: DELIM_RAW.into(), page: Some(2), top: None, open: true, action: None },
        OutlineRow { depth: 0, title: MEDIUM_TITLE.into(), page: Some(1), top: None, open: true, action: None },
        OutlineRow { depth: 0, title: BLANK_TITLE.into(), page: Some(2), top: None, open: true, action: None },
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Mode {
    Regular,
    Filtered,
    Preview,
    ReadingContents,
    RenamingLong,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    SetWidth(u8),
    SetRtl(bool),
    SetMode(Mode),
    HoverRow(u8),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    mode: Option<Mode>,
    width: f32,
    rtl: bool,
    hovered_key: Option<String>,
    hovered_title: Option<String>,
    tooltip: Option<String>,
    a11y_issues: usize,
}

type Rt = Runtime<App>;
type Job = Box<dyn FnOnce(&mut Rt) -> Result<Snap, String> + Send>;

enum Cmd {
    Run(Job, Sender<Result<Snap, String>>),
    Close(Sender<()>),
}

pub(super) struct TooltipsApp {
    tx: Sender<Cmd>,
    join: Option<std::thread::JoinHandle<()>>,
    bug: bool,
}

impl TooltipsApp {
    fn start(dir: PathBuf, bug: bool) -> Result<Self, Failure> {
        std::fs::write(dir.join(PDF_NAME), fixture_pdf()).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let join = std::thread::Builder::new()
            .name("tear-outline-tooltips".into())
            .spawn(move || owner(dir, rx, ready_tx))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        ready_rx
            .recv()
            .map_err(|_| Failure::assert(HOST, "worker closed before start"))??;
        Ok(Self { tx, join: Some(join), bug })
    }

    fn run<F>(&self, f: F) -> Result<Snap, String>
    where
        F: FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static,
    {
        let (out, rx) = channel();
        self.tx.send(Cmd::Run(Box::new(f), out)).map_err(|_| "worker closed".to_string())?;
        rx.recv().map_err(|_| "worker dropped reply".to_string())?
    }
}

impl Drop for TooltipsApp {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            let (out, ack) = channel();
            let _ = self.tx.send(Cmd::Close(out));
            let _ = ack.recv();
            let _ = join.join();
        }
    }
}

struct LangGuard(Option<String>);

impl Drop for LangGuard {
    fn drop(&mut self) {
        config::set("language", self.0.as_deref());
        i18n::reread();
    }
}

fn owner(dir: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this host process, and this thread is it.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let _lang = LangGuard(config::string("language"));
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.state.open_path(dir.join(PDF_NAME));
        rt.state.activate(0);
        rt.state.sidebar = true;
        rt.state.sidebar_w = SIDEBAR_MIN_W;
        edit::show_panel(&mut rt.state, edit::Panel::Outline);
        if let Some(tab) = rt.state.tab_mut() {
            tab.outline = fixture_rows();
            tab.outline_loaded = true;
            tab.ov.rebuild(&tab.outline, false);
        }
        settle(&mut rt);
        rt
    }));
    let Ok(mut rt) = built else {
        let _ = ready.send(Err(Failure::assert("outline-tooltips/start", "panic starting app")));
        return;
    };
    if ready.send(Ok(())).is_err() {
        return;
    }
    let mut mode = Mode::Regular;
    let mut rtl = false;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(job, out) => {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&mut rt)))
                    .unwrap_or_else(|_| Err("panic in app".into()));
                if let Ok(ref s) = res {
                    if let Some(m) = s.mode {
                        mode = m;
                    }
                    rtl = s.rtl;
                }
                let _ = out.send(res);
            }
            Cmd::Close(out) => {
                let _ = (mode, rtl);
                drop(rt);
                let _ = out.send(());
                return;
            }
        }
    }
}

fn current_mode(s: &App) -> Mode {
    if s.tab().is_some_and(|t| t.reading.on) {
        Mode::ReadingContents
    } else if bookmarks::preview(s).is_some() {
        Mode::Preview
    } else if s.edit.ol.renaming.is_some() {
        Mode::RenamingLong
    } else if outline::filtering(s) {
        Mode::Filtered
    } else {
        Mode::Regular
    }
}

fn switch_mode(rt: &mut Rt, target: Mode) {
    // Reset transient modes cleanly first.
    if rt.state.edit.ol.renaming.is_some() {
        bookmarks::rename_cancel(&mut rt.state);
    }
    if outline::filtering(&rt.state) {
        rt.update(outline::filter_close);
    }
    rt.state.edit.ol.preview = None;
    if rt.state.tab().is_some_and(|t| t.reading.on) {
        rt.update(|s, _| reading::toggle(s));
    }
    rt.state.sidebar = true;
    edit::show_panel(&mut rt.state, edit::Panel::Outline);
    if let Some(tab) = rt.state.tab_mut() {
        tab.outline = fixture_rows();
        tab.outline_loaded = true;
        tab.ov.rebuild(&tab.outline, false);
    }

    match target {
        Mode::Regular => {}
        Mode::Filtered => {
            rt.update(|s, tx| {
                outline::filter_open(s, tx);
                // Matches LONG_TITLE ("Chapter") and DELIM_RAW ("Appendix") — wait, filter by "a"
                // matches both LONG_TITLE and DELIM_RAW, plus let's filter by "e" to match
                // LONG_TITLE and DELIM_RAW ("Deliberately", "Ensure") while keeping rows mounted.
                s.edit.ol.filter = TextEdit::new("e");
                outline::filter_changed(s);
            });
        }
        Mode::Preview => {
            let tab_id = rt.state.tab().map_or(0, |t| t.id);
            let rows = fixture_rows();
            let off = vec![false; rows.len()];
            let items: Vec<Entry> = rows
                .iter()
                .map(|r| Entry {
                    title: r.title.clone(),
                    target: Target::None,
                    open: true,
                    children: Vec::new(),
                    style: Vec::new(),
                    id: None,
                })
                .collect();
            rt.state.edit.ol.preview = Some(bookmarks::Preview {
                tab: tab_id,
                found: vec![bookmarks::Found {
                    source: OutlineSource::Text,
                    items,
                    rows,
                    off,
                }],
                pick: 0,
            });
        }
        Mode::ReadingContents => {
            rt.update(|s, _| reading::toggle(s));
            rt.state.sidebar = true;
        }
        Mode::RenamingLong => {
            rt.update(|s, _| bookmarks::rename(s, 1));
        }
    }
    rt.pointer_move(-10.0, -10.0);
    settle(rt);
}

fn hover_row(rt: &mut Rt, key: &str, bug: bool) -> Result<Option<String>, String> {
    let rect = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .map(|e| e.rect)
        .ok_or_else(|| format!("row {key:?} is not laid out"))?;
    let (cx, cy) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_move(-10.0, -10.0);
    rt.frame(FRAME);
    rt.pointer_move(cx, cy);
    rt.frame(FRAME);
    rt.frame(FRAME);
    rt.frame(rt.help_delay.max(0.6) + 0.1);
    let mut tip = rt.help_tooltip().map(|(t, _)| t.to_owned());
    if bug {
        // Planted fault: truncated outline rows produce no tooltip on hover.
        tip = None;
    }
    Ok(tip)
}

fn listed_titles(s: &App) -> Vec<(String, String)> {
    let Some(tab) = s.tab() else { return Vec::new() };
    match current_mode(s) {
        Mode::ReadingContents => tab
            .outline
            .iter()
            .enumerate()
            .map(|(i, r)| (format!("c{i}"), r.title.clone()))
            .collect(),
        Mode::Preview => bookmarks::preview(s)
            .map(|p| {
                p.shown()
                    .rows
                    .iter()
                    .enumerate()
                    .map(|(i, r)| (format!("o{i}"), r.title.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        Mode::Regular | Mode::Filtered | Mode::RenamingLong => tab
            .ov
            .shown
            .iter()
            .enumerate()
            .filter_map(|(i, &r)| tab.outline.get(r as usize).map(|o| (format!("o{i}"), o.title.clone())))
            .collect(),
    }
}

fn expected_tooltip(mode: Mode, width: f32, title: &str) -> Option<&'static str> {
    if mode == Mode::RenamingLong && title == LONG_TITLE {
        return None;
    }
    if title == SHORT_TITLE || title == BLANK_TITLE {
        return None;
    }
    if title == MEDIUM_TITLE {
        // Truncates at SIDEBAR_MIN_W (200pt) and SIDEBAR_W (260pt), fits at SIDEBAR_MAX_W (640pt).
        return if width >= SIDEBAR_MAX_W - 1.0 { None } else { Some(MEDIUM_TITLE) };
    }
    if title == LONG_TITLE {
        return Some(LONG_TITLE);
    }
    if title == DELIM_RAW {
        return Some(DELIM_CLEAN);
    }
    None
}

fn apply(rt: &mut Rt, action: Action, bug: bool) -> Result<Snap, String> {
    let mut hovered_key = None;
    let mut hovered_title = None;
    let mut tooltip = None;

    match action {
        Action::SetWidth(idx) => {
            rt.state.sidebar_w = WIDTHS[(idx as usize) % WIDTHS.len()];
            rt.pointer_move(-10.0, -10.0);
            settle(rt);
        }
        Action::SetRtl(rtl) => {
            config::set("language", if rtl { Some("ar") } else { Some("en") });
            i18n::reread();
            rt.pointer_move(-10.0, -10.0);
            settle(rt);
        }
        Action::SetMode(m) => {
            switch_mode(rt, m);
        }
        Action::HoverRow(idx) => {
            let mode = current_mode(&rt.state);
            let rows = listed_titles(&rt.state);
            if !rows.is_empty() {
                let (key, title) = &rows[(idx as usize) % rows.len()];
                let tip = hover_row(rt, key, bug)?;
                let want = expected_tooltip(mode, rt.state.sidebar_w, title);
                if let Some(ref actual) = tip {
                    if actual.contains('\u{1e}') || actual.contains('\u{1f}') {
                        return Err(format!("tooltip leaked Rune control delimiter on {key}: {actual:?}"));
                    }
                }
                if tip.as_deref() != want {
                    return Err(format!(
                        "mode={mode:?} width={} rtl={} row={key} ({title:?}): tooltip={tip:?}, expected={want:?}",
                        rt.state.sidebar_w,
                        config::string("language").as_deref() == Some("ar"),
                    ));
                }
                hovered_key = Some(key.clone());
                hovered_title = Some(title.clone());
                tooltip = tip;
            }
        }
    }

    let issues: Vec<_> = rt
        .a11y_audit()
        .into_iter()
        .filter(|i| !(current_mode(&rt.state) == Mode::RenamingLong && i.rule == reader_desktop::rune::A11yAuditRule::SmallTarget && i.key.as_deref() == Some("rename")))
        .collect();
    if !issues.is_empty() {
        let detail: Vec<String> = issues
            .iter()
            .map(|i| format!("{} on {:?} ({}): {}", i.rule, i.key, i.role, i.detail))
            .collect();
        return Err(format!("a11y_audit issues: {}", detail.join("; ")));
    }

    Ok(Snap {
        mode: Some(current_mode(&rt.state)),
        width: rt.state.sidebar_w,
        rtl: config::string("language").as_deref() == Some("ar"),
        hovered_key,
        hovered_title,
        tooltip,
        a11y_issues: issues.len(),
    })
}

pub(super) struct OutlineTooltipsHost;

impl Host for OutlineTooltipsHost {
    type App = TooltipsApp;
    type Action = Action;
    type Reply = Snap;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<TooltipsApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        TooltipsApp::start(dir, ctx.bug.as_deref() == Some(BUG))
    }

    fn act(&self, app: &mut TooltipsApp, action: Action, _ctx: &HostCtx) -> Result<Snap, Failure> {
        let bug = app.bug;
        app.run(move |rt| apply(rt, action, bug))
            .map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &TooltipsApp, _ctx: &HostCtx) -> Option<Snap> {
        app.run(|rt| {
            Ok(Snap {
                mode: Some(current_mode(&rt.state)),
                width: rt.state.sidebar_w,
                rtl: config::string("language").as_deref() == Some("ar"),
                hovered_key: None,
                hovered_title: None,
                tooltip: rt.help_tooltip().map(|(t, _)| t.to_owned()),
                a11y_issues: rt.a11y_audit().len(),
            })
        })
        .ok()
    }
}

pub(super) struct OutlineTooltips;

impl Test for OutlineTooltips {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Truncated outline and reading-mode Contents rows show their sanitized full title on hover while short, whitespace-only and renaming rows show no tooltip".into(),
            ),
            max_steps: Some(18),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, OutlineTooltipsHost)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        vec![
            Choice::exact(Action::SetWidth(0)).weight(2),
            Choice::exact(Action::SetWidth(1)).weight(2),
            Choice::exact(Action::SetWidth(2)).weight(2),
            Choice::exact(Action::SetRtl(false)).weight(1),
            Choice::exact(Action::SetRtl(true)).weight(2),
            Choice::exact(Action::SetMode(Mode::Regular)).weight(2),
            Choice::exact(Action::SetMode(Mode::Filtered)).weight(2),
            Choice::exact(Action::SetMode(Mode::Preview)).weight(2),
            Choice::exact(Action::SetMode(Mode::ReadingContents)).weight(2),
            Choice::exact(Action::SetMode(Mode::RenamingLong)).weight(2),
            Choice::exact(Action::HoverRow(0)).weight(4),
            Choice::exact(Action::HoverRow(1)).weight(5),
            Choice::exact(Action::HoverRow(2)).weight(5),
            Choice::exact(Action::HoverRow(3)).weight(4),
            Choice::exact(Action::HoverRow(4)).weight(3),
        ]
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}