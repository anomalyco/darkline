//! The embeddable reader in Rune's real headless runtime, including contact capture.
//! The planted regression drops momentum on release; the named markup bug loses a highlight.
//! As the browser host runs it (`recognizes`): Keep recent files off and on again, and text in
//! scans (only a scan names its pages to the recogniser; recognised words find, select, copy and
//! survive an edit; the recognition pill stays whole above the dock on a 360, 390 or 411 pt phone,
//! and a size in it never wraps between its number and unit).
//! Named bugs: `mobile-recents-kept-when-off` loses the switch, `mobile-ocr-dropped-on-edit`
//! drops recognised words when an edit replaces the document, `mobile-geometry-overflow` mounts
//! unwrapped overflowing text inside a dialog while a sheet is open, `mobile-follow-app-raw-os`
//! resolves Follow app from the raw OS preference instead of the effective app appearance,
//! `mobile-override-bleed` clears a pinned tab's override on a global change or bleeds it into a
//! new tab, `mobile-change-colours-mutates-default` makes Change page colours change the global
//! default to Custom, `mobile-improve-contrast-noop` restores low-contrast ink after Improve
//! contrast, and `mobile-invalid-hex-applied` writes a bogus colour when invalid hex is entered.
use reader_core::{PageAppearance, PagePreset, PageTheme, Point, contrast_ratio, format_hex_rgb};
use reader_desktop::rune::{
    Env, Key, KeyEvent, Mods, PaintCommand, Runtime,
    TouchPhase::{Ended, Moved, Started},
};
use reader_mobile_view::{Appearance, MobileView, RecentChange, Request, Sheet, Tool, WebOcrErrorKind, WebOcrPrompt};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "mobile-view";
const BUG: &str = "mobile-no-inertia";
const MARK_BUG: &str = "mobile-highlight-missing";
const RECENTS_BUG: &str = "mobile-recents-kept-when-off";
const OCR_BUG: &str = "mobile-ocr-dropped-on-edit";
const GEOM_BUG: &str = "mobile-geometry-overflow";
const FOLLOW_APP_BUG: &str = "mobile-follow-app-raw-os";
const OVERRIDE_BUG: &str = "mobile-override-bleed";
const CHANGE_COLOURS_BUG: &str = "mobile-change-colours-mutates-default";
const CONTRAST_BUG: &str = "mobile-improve-contrast-noop";
const INVALID_HEX_BUG: &str = "mobile-invalid-hex-applied";
const PHONE: (f32, f32) = (390., 844.);
/// A Pixel 8a in Chrome, where the download's pill once ended "784 KB / 3.1" with "MB" alone below.
const PIXEL_8A: (f32, f32) = (411., 914.);
const FRAME: f64 = 1. / 60.;

type Window = Runtime<MobileView>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum ToolAct {
    Highlight,
    Underline,
    Strikeout,
    Ink,
    Note,
    AddText,
    EditText,
    Signature,
    Stamp,
    Redact,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum BarAct {
    Highlight,
    Note,
    Underline,
    Strikeout,
    EditText,
    Copy,
    Colour,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum AppAct {
    /// App appearance, OS dark, Follow app, every page appearance and Keep image colours.
    AppAndPages(u8),
    /// Custom colour editor: swatches, live hex, three-digit commit, invalid input, contrast.
    CustomColours(u8),
    /// More -> Page appearance: every preset, pinning, global changes, Change page colours.
    OverrideSheet(u8),
    /// Per-tab override isolation on a tablet and opening a new document unpinned.
    TabsAndOpen(u8),
    /// Appearance sheets and editors across portrait, landscape, 1.5x text and tablet viewports.
    Geometry(u8),
    /// A seeded themed session that pans, zooms, saves, reopens and opens another document.
    SeededSequence(u8),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Open(u8),
    Drag(u8),
    Coast(bool),
    Slow(bool),
    Loupe(bool),
    EditPixels,
    Pinch,
    Tap,
    DoubleTap,
    Layout(u8),
    Pane(u8),
    Form,
    Save(bool),
    Find,
    ActiveTool(ToolAct),
    SelectionBar(BarAct),
    UndoRedo,
    SpanHighlight,
    Recents,
    Privacy,
    /// Keep recent files off and on again, from Home's Settings or the document's.
    KeepRecents(bool),
    /// 0: a text PDF never asks for recognition; 1: a scan's words; 2, 3, 4: the pill at 360, 390 and
    /// 411 pt.
    Scan(u8),
    /// Universal layout-geometry probe across narrow viewports, 1.5x text scale, sheets, and
    /// hostile strings (80+ char URL, 40-range list, RTL Arabic, CJK).
    HostileLayout(u8),
    Appearance(AppAct),
}

struct Suite;
impl Test for Suite {
    type State = usize;
    type Action = Action;
    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Touch pan, active markup drags, selection actions, all markup tools, undo/redo, save/reopen, privacy, Keep recent files, text in scans, app and page appearance with custom colours and contrast, and tablet/phone layouts in a Rune mobile reader"
                    .into(),
            ),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }
    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }
    fn state(&self) -> usize {
        0
    }
    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        if *w.state == 0 {
            return vec![Choice::exact(Open(0))];
        }
        if *w.state == 1 {
            return vec![Choice::exact(Coast(true)), Choice::exact(Coast(false))];
        }
        let mut v = vec![
            Open(0),
            Open(1),
            Open(2),
            Drag(50),
            Slow(false),
            Slow(true),
            Loupe(false),
            Loupe(true),
            EditPixels,
            Drag(100),
            Pinch,
            Tap,
            DoubleTap,
            Layout(0),
            Layout(1),
            Layout(2),
            Layout(3),
            Form,
            Save(false),
            Save(true),
            Find,
            UndoRedo,
            SpanHighlight,
            Recents,
            Privacy,
            KeepRecents(false),
            KeepRecents(true),
        ];
        v.extend((0..5).map(Scan));
        v.extend((0..16).map(HostileLayout));
        v.extend((0..14).map(Pane));
        for t in [
            ToolAct::Highlight,
            ToolAct::Underline,
            ToolAct::Strikeout,
            ToolAct::Ink,
            ToolAct::Note,
            ToolAct::AddText,
            ToolAct::EditText,
            ToolAct::Signature,
            ToolAct::Stamp,
            ToolAct::Redact,
        ] {
            v.push(ActiveTool(t));
        }
        for b in [BarAct::Highlight, BarAct::Note, BarAct::Underline, BarAct::Strikeout, BarAct::EditText, BarAct::Copy, BarAct::Colour] {
            v.push(SelectionBar(b));
        }
        let mut choices: Vec<Choice<Action>> = v.into_iter().map(Choice::exact).collect();
        for seed in 0..4u8 {
            for a in [
                AppAct::AppAndPages(seed),
                AppAct::CustomColours(seed),
                AppAct::OverrideSheet(seed),
                AppAct::TabsAndOpen(seed),
                AppAct::Geometry(seed),
                AppAct::SeededSequence(seed),
            ] {
                choices.push(Choice::exact(Appearance(a)).weight(2));
            }
        }
        choices
    }
    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

// Runtime is !Send. Only the trial thread touches Rune or its state.
struct Runner {
    tx: Sender<(Action, Option<String>)>,
    rx: Receiver<Result<(), String>>,
}
impl Host for Suite {
    type App = Runner;
    type Action = Action;
    type Reply = ();
    type Snap = ();
    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let geom_bug = ctx.bug.as_deref() == Some(GEOM_BUG);
        let (tx, requests) = channel::<(Action, Option<String>)>();
        let (replies, rx) = channel();
        std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || {
                reader_desktop::init_headless_process();
                // As the browser host: it recognises text in scans.
                let mut view = MobileView::new();
                view.recognizes = true;
                let view_fn: fn(&MobileView, &mut reader_desktop::rune::Cx<MobileView>) -> reader_desktop::rune::El =
                    if geom_bug {
                        |s, _| {
                            let root = s.view(reader_mobile_view::kit(s.dark));
                            if s.sheet().is_some() {
                                root.child(
                                    reader_desktop::rune::col()
                                        .key("planted-dialog")
                                        .role("dialog")
                                        .absolute(20., 100.)
                                        .size(160., 60.)
                                        .child(reader_desktop::rune::text(crate::ui_geometry::HOSTILE_URL)),
                                )
                            } else {
                                root
                            }
                        }
                    } else {
                        |s, _| s.view(reader_mobile_view::kit(s.dark))
                    };
                let mut rt = Runtime::new(view, view_fn, PHONE, Env::new(false, 1.));
                let mut time = 1.;
                while let Ok((action, bug)) = requests.recv() {
                    let result = step(&mut rt, action, time, bug.as_deref());
                    time += 2.;
                    if replies.send(result).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| Failure::assert("mobile-thread", e.to_string()))?;
        Ok(Runner { tx, rx })
    }
    fn act(&self, r: &mut Runner, a: Action, ctx: &HostCtx) -> Result<(), Failure> {
        r.tx.send((a, ctx.bug.clone())).map_err(|e| Failure::assert("mobile-runtime", e.to_string()))?;
        r.rx.recv().map_err(|e| Failure::assert("mobile-runtime", e.to_string()))?.map_err(|e| Failure::assert("mobile-property", format!("{a:?}: {e}")))
    }
    fn observe(&self, _: &Runner, _: &HostCtx) -> Option<()> {
        Some(())
    }
}

fn paint(rt: &mut Window) {
    rt.invalidate();
    // Inspect the settled viewport, not the previous orientation during Rune’s resize motion.
    for _ in 0..3 {
        rt.frame(FRAME);
        rt.settle_all();
    }
}
fn open(rt: &mut Window, kind: u8) -> Result<(), String> {
    let (name, bytes) = match kind {
        1 => ("form.pdf", form_pdf()),
        2 => ("scan.pdf", scan_pdf()),
        3 => ("scanned pages.pdf", full_scan_pdf(3)),
        _ => ("report", text_pdf(4)),
    };
    rt.state.open(name, bytes.into())?;
    paint(rt);
    if rt.state.name() != name || rt.find("mobile-canvas").is_none() {
        return Err("missing document canvas".into());
    }
    Ok(())
}

fn cleanup(rt: &mut Window) {
    for _ in 0..6 {
        if rt.state.sheet().is_some() {
            rt.state.show(None);
            continue;
        }
        if rt.state.reading {
            rt.state.back();
            continue;
        }
        if rt.state.tool().is_some() || rt.state.selection().is_some() {
            rt.state.back();
            continue;
        }
        break;
    }
}
fn prepare(rt: &mut Window, kind: u8) -> Result<(), String> {
    cleanup(rt);
    rt.set_viewport(PHONE, 1.);
    paint(rt);
    if rt.state.dirty() {
        rt.state.saved(rt.state.revision());
    }
    open(rt, kind)?;
    rt.state.zoom_at(0.001, Point::new(0., 0.));
    rt.state.goto(0);
    paint(rt);
    Ok(())
}
fn home(rt: &mut Window) -> Result<(), String> {
    cleanup(rt);
    if rt.state.dirty() {
        rt.state.saved(rt.state.revision());
    }
    if rt.state.document().is_some() {
        rt.state.back();
        paint(rt);
    }
    rt.set_viewport(PHONE, 1.);
    paint(rt);
    if rt.state.document().is_some() || rt.find("mobile-home").is_none() {
        return Err("could not return home".into());
    }
    Ok(())
}

fn click(rt: &mut Window, label: &str) -> Result<(), String> {
    rt.try_click_by_role("button", label).map_err(|e| format!("{label}: {e}"))?;
    paint(rt);
    Ok(())
}
fn click_in(rt: &mut Window, within: &str, label: &str) -> Result<(), String> {
    rt.try_click_by_role_in(within, "button", label).map_err(|e| format!("{within}/{label}: {e}"))?;
    paint(rt);
    Ok(())
}
fn click_key(rt: &mut Window, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    paint(rt);
    Ok(())
}
/// Run the incremental search's slices to completion, as the host's poll loop does.
fn drain_search(rt: &mut Window, time: f64) -> Result<(), String> {
    for i in 0..4096 {
        if !rt.state.search_pending() {
            return Ok(());
        }
        rt.state.tick(time + i as f64 * FRAME);
    }
    if rt.state.search_pending() { Err("search did not settle".into()) } else { Ok(()) }
}
fn type_value(rt: &mut Window, words: &str) -> Result<(), String> {
    rt.try_click("mobile-input").map_err(|e| e.to_string())?;
    rt.frame(FRAME);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods { cmd: true, ..Default::default() } });
    rt.frame(FRAME);
    rt.paste(words);
    paint(rt);
    click_in(rt, "mobile-sheet", "Done")?;
    Ok(())
}

fn view_at(rt: &Window, x: f32, y: f32) -> Point {
    let z = rt.state.zoom();
    let s = rt.state.scroll();
    // A portrait tablet with multiple documents has one extra row above the page.
    // Target the same word in the PDF regardless of which navigation chrome is present.
    let header = if rt.find("tab-strip").is_some() { 112. } else { 64. };
    Point::new(8. + x * z - s[0], header + y * z - s[1])
}
fn render_page(rt: &Window) -> Result<Vec<u8>, String> {
    let doc = rt.state.document().ok_or_else(|| "no document".to_string())?;
    let bm = doc.render(&reader_core::RenderRequest::page(0, 1.0), &reader_core::CancelToken::new()).map_err(|e| e.to_string())?;
    Ok(bm.data)
}
fn render_page_n(rt: &Window, page: usize) -> Result<Vec<u8>, String> {
    let doc = rt.state.document().ok_or_else(|| "no document".to_string())?;
    let bm = doc.render(&reader_core::RenderRequest::page(page, 1.0), &reader_core::CancelToken::new()).map_err(|e| e.to_string())?;
    Ok(bm.data)
}
fn render_doc(doc: &reader_core::Document) -> Result<Vec<u8>, String> {
    let bm = doc.render(&reader_core::RenderRequest::page(0, 1.0), &reader_core::CancelToken::new()).map_err(|e| e.to_string())?;
    Ok(bm.data)
}
fn rendered_change(before: &[u8], after: &[u8]) -> bool {
    before.len() == after.len()
        && before.len() % 4 == 0
        && before.chunks_exact(4).zip(after.chunks_exact(4)).filter(|(a, b)| a != b).take(4).count() >= 4
}
// The two visible pages of the phone fixture each fit one full-resolution
// tile. Inspect the actual Rune draw commands, not a separate PDF render.
fn painted_pages(rt: &mut Window, time: f64) -> Result<[Vec<u8>; 2], String> {
    for _ in 0..500 {
        let busy = rt.state.tick(time);
        rt.invalidate();
        if busy {
            rt.frame(FRAME);
            continue;
        }
        let snap = rt.frame_snapshot(FRAME).snapshot;
        let elements = rt.elements();
        let mut pages = [Vec::new(), Vec::new()];
        for c in &snap.commands {
            let PaintCommand::Image { element_index: Some(i), rect, size_px, rgba8, .. } = c else { continue };
            let Some(el) = elements.get(*i) else { continue };
            if !el.key.as_deref().is_some_and(|k| k.starts_with('t')) {
                continue;
            }
            for (p, data) in pages.iter_mut().enumerate() {
                if !el.path.split('/').any(|s| s == format!("page-{p}")) {
                    continue;
                }
                if (rect[2] - size_px[0] as f32).abs() > 1. || (rect[3] - size_px[1] as f32).abs() > 1. {
                    return Err(format!("page {p}: wrong settled tile density {rect:?} {size_px:?}"));
                }
                data.extend_from_slice(rgba8.as_ref());
            }
        }
        if pages.iter().any(|data| !data.chunks_exact(4).any(|px| px[0] < 160)) {
            return Err("missing ink on a visible page".into());
        }
        return Ok(pages);
    }
    Err("page rendering never settled".into())
}

fn check_painted_edit(rt: &mut Window, time: f64, before: &[Vec<u8>; 2]) -> Result<(), String> {
    let after = painted_pages(rt, time)?;
    if !rendered_change(&before[0], &after[0]) || before[1] != after[1] {
        return Err("edit did not update exactly the first page".into());
    }
    Ok(())
}

fn check_annot(rt: &Window, before_count: usize, before_px: &[u8], subtype: &str, contents: Option<&str>) -> Result<(), String> {
    let lower = subtype.to_ascii_lowercase();
    let doc = rt.state.document().ok_or_else(|| "no document".to_string())?;
    let list = doc.annots(0);
    if list.len() <= before_count {
        return Err(format!("{lower} missing"));
    }
    let a = list.iter().last().ok_or_else(|| format!("{lower} missing"))?;
    if a.subtype != subtype {
        return Err(format!("expected {lower}, got {}", a.subtype));
    }
    if a.reply_to.is_some() {
        return Err(format!("{lower} is a reply"));
    }
    if matches!(subtype, "Highlight" | "Underline" | "StrikeOut") && a.lines.is_empty() {
        return Err(format!("{lower} has no text lines"));
    }
    if let Some(c) = contents
        && a.contents.as_deref() != Some(c)
    {
        return Err(format!("{lower} contents {:?}", a.contents));
    }
    if !rendered_change(before_px, &render_page(rt)?) {
        return Err(format!("{lower} not rendered on page"));
    }
    Ok(())
}
fn check_text(rt: &Window, before_px: &[u8], contains: &str, absent: &str) -> Result<(), String> {
    let doc = rt.state.document().ok_or_else(|| "no document".to_string())?;
    let text = doc.text_page(0).map_err(|e| e.to_string())?.text();
    if !text.contains(contains) {
        return Err(format!("edited text missing {contains:?}"));
    }
    if !absent.is_empty() && text.contains(absent) {
        return Err(format!("old text {absent:?} still present"));
    }
    if !rendered_change(before_px, &render_page(rt)?) {
        return Err("edited page did not render".into());
    }
    Ok(())
}

fn span_words(doc: &reader_core::Document) -> Result<(reader_core::Rect, reader_core::Rect), String> {
    let tp = doc.text_page(0).map_err(|e| e.to_string())?;
    let sample = tp.words.iter().find(|w| tp.text_range(w.chars.clone()) == "Sample").map(|w| w.bbox);
    let text = tp.words.iter().find(|w| tp.text_range(w.chars.clone()) == "text").map(|w| w.bbox);
    match (sample, text) {
        (Some(sample), Some(text)) => Ok((sample, text)),
        _ => Err("fixture words missing".into()),
    }
}
fn check_span_doc(doc: &reader_core::Document, before_px: &[u8]) -> Result<(), String> {
    let (sample, text) = span_words(doc)?;
    let list = doc.annots(0);
    let a = list.iter().rev().find(|a| a.subtype == "Highlight").ok_or("span highlight missing")?;
    if a.lines.is_empty() {
        return Err("span highlight has no lines".into());
    }
    let x0 = a.lines.iter().map(|r| r[0]).fold(f32::MAX, f32::min);
    let x1 = a.lines.iter().map(|r| r[2]).fold(f32::MIN, f32::max);
    if x0 > sample.x0 + 3. || x1 < text.x1 - 3. {
        return Err(format!("highlight spans {x0}..{x1}, not {sample:?} to {text:?}"));
    }
    if !rendered_change(before_px, &render_doc(doc)?) {
        return Err("span highlight not rendered".into());
    }
    Ok(())
}
fn check_span(rt: &Window, before_px: &[u8]) -> Result<(), String> {
    let doc = rt.state.document().ok_or_else(|| "no document".to_string())?;
    check_span_doc(doc, before_px)
}

fn long_press(rt: &mut Window, at: Point, time: f64) -> Result<(), String> {
    rt.touch(2, Started, at.x, at.y, time);
    rt.frame(FRAME);
    rt.state.tick(time + 0.42);
    rt.touch(2, Ended, at.x, at.y, time + 0.45);
    paint(rt);
    if rt.state.selected_text() != "Sample" || rt.find("selection-actions").is_none() {
        return Err(format!("long press selected {:?}", rt.state.selected_text()));
    }
    Ok(())
}
fn check_selection_bar(rt: &Window, width: f32) -> Result<(), String> {
    let labels = ["Highlight", "Note", "Underline", "Strike-through", "Edit text", "Copy"];
    let mut last = f32::MIN;
    for label in labels {
        let hits = rt.find_all_by_role_in("selection-actions", "button", label);
        if hits.len() != 1 {
            return Err(format!("selection action {label}: {} matches", hits.len()));
        }
        let x = hits[0].rect[0];
        if x <= last {
            return Err(format!("selection actions out of order at {label}"));
        }
        last = x;
    }
    let colour = rt.find_all_by_role_in("selection-actions", "button", "Colour");
    if width >= 344. {
        if colour.len() != 1 {
            return Err(format!("selection Colour: {} matches", colour.len()));
        }
        if colour[0].rect[0] <= last {
            return Err("selection Colour out of order".into());
        }
    } else if !colour.is_empty() {
        return Err("selection Colour shown without room".into());
    }
    Ok(())
}
fn drag_words(rt: &mut Window, from: Point, to: Point, time: f64, id: u64) -> Result<(), String> {
    rt.touch(id, Started, from.x, from.y, time);
    rt.frame(FRAME);
    for i in 1..=5 {
        let k = i as f32 / 5.;
        rt.touch(id, Moved, from.x + (to.x - from.x) * k, from.y + (to.y - from.y) * k, time + i as f64 * 0.02);
        rt.frame(FRAME);
    }
    rt.touch(id, Ended, to.x, to.y, time + 0.15);
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}
fn stroke(rt: &mut Window, from: Point, to: Point, time: f64, id: u64) -> Result<(), String> {
    rt.touch(id, Started, from.x, from.y, time);
    rt.frame(FRAME);
    for i in 1..=6 {
        let k = i as f32 / 6.;
        let wiggle = if i % 2 == 0 { 3. } else { -3. };
        rt.touch(id, Moved, from.x + (to.x - from.x) * k, from.y + (to.y - from.y) * k + wiggle, time + i as f64 * 0.02);
        rt.frame(FRAME);
    }
    rt.touch(id, Ended, to.x, to.y, time + 0.16);
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}
fn tap_at(rt: &mut Window, at: Point, time: f64, id: u64) -> Result<(), String> {
    rt.touch(id, Started, at.x, at.y, time);
    rt.frame(FRAME);
    rt.touch(id, Ended, at.x, at.y, time + 0.06);
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}

fn activate_via_tools(rt: &mut Window, label: &str, tool: Tool) -> Result<(), String> {
    click(rt, "Add")?;
    if rt.state.sheet() != Some(Sheet::Tools) {
        return Err(format!("Add opened {:?} instead of Tools", rt.state.sheet()));
    }
    click_in(rt, "mobile-sheet", label)?;
    if rt.state.tool() != Some(tool) {
        return Err(format!("{label} did not arm {tool:?}: {:?}", rt.state.tool()));
    }
    Ok(())
}

fn save_via_more(rt: &mut Window, drive: bool) -> Result<Vec<u8>, String> {
    click_key(rt, "mobile-more")?;
    if rt.state.sheet() != Some(Sheet::More) {
        return Err(format!("More did not open: {:?}", rt.state.sheet()));
    }
    click_in(rt, "mobile-sheet", "Save")?;
    if rt.state.sheet() != Some(Sheet::Save) {
        return Err(format!("Save did not open: {:?}", rt.state.sheet()));
    }
    click_in(rt, "mobile-sheet", if drive { "Save to Google Drive" } else { "Download" })?;
    match rt.state.take_request() {
        Some(Request::Download(name, data)) if !drive && name.ends_with(".pdf") => Ok(data),
        Some(Request::DriveSave(name, data)) if drive && name.ends_with(".pdf") => Ok(data),
        _ => Err("wrong host request".into()),
    }
}
fn redo_via_ui(rt: &mut Window) -> Result<(), String> {
    if rt.find_all_by_role("button", "Redo").len() == 1 {
        click(rt, "Redo")?;
    } else {
        click_key(rt, "mobile-more")?;
        click_in(rt, "mobile-sheet", "Redo")?;
        if rt.state.sheet().is_some() {
            rt.state.show(None);
            paint(rt);
        }
    }
    Ok(())
}

fn coast(rt: &mut Window, time: f64, brake: bool, planted: bool) -> Result<(), String> {
    prepare(rt, 0)?;
    let at = |i: usize| 430. - i as f32 * 20.;
    rt.touch(1, Started, 180., at(0), time);
    rt.frame(FRAME);
    for i in 1..=6 {
        rt.touch(1, Moved, 180., at(i), time + i as f64 * FRAME);
        rt.frame(FRAME);
    }
    // A coalesced final move repeats the lift point. Losing the whole flick here
    // is particularly easy on the web.
    rt.touch(1, Moved, 180., at(6), time + 0.11);
    rt.frame(FRAME);
    let up = time + 0.12;
    // A small backwards lift sample must not reverse the glide.
    rt.touch(1, Ended, 180., at(6) + if brake { 1.5 } else { 0. }, up);
    rt.frame(FRAME);
    let released = rt.state.scroll()[1];
    if planted {
        // Drop the release velocity as if the duplicate last move had replaced it.
        rt.state.touch(reader_mobile_view::Phase::Start, 8, Point::default(), up);
        rt.state.touch(reader_mobile_view::Phase::Cancel, 8, Point::default(), up);
    }
    let mut y = released;
    let mut prev = f32::INFINITY;
    for frame in 1..=180 {
        let now = up + frame as f64 * FRAME;
        // Integrate one run at 120 Hz, observing at the same 60 Hz boundaries.
        if !brake {
            rt.state.tick(now - FRAME / 2.);
        }
        let wake = rt.state.tick(now);
        let next = rt.state.scroll()[1];
        let step = next - y;
        if step < 0. || step > prev + 0.001 || (frame < 8 && (!wake || step <= 0.)) {
            return Err(format!("lost or accelerating fling at frame {frame}: {prev} -> {step}"));
        }
        if brake && frame == 6 {
            let chrome = rt.state.chrome();
            rt.touch(2, Started, 180., 410., now);
            rt.frame(FRAME);
            rt.state.tick(now + FRAME);
            rt.touch(2, Ended, 180., 410., now + 0.04);
            rt.frame(FRAME);
            rt.state.tick(now + 0.5);
            if rt.state.scroll()[1] != next || chrome != rt.state.chrome() || rt.state.selection().is_some() || rt.state.take_request().is_some() {
                return Err("stopping tap moved or activated the document".into());
            }
            return Ok(());
        }
        prev = step;
        y = next;
    }
    if prev != 0. || !(300.0..600.0).contains(&(y - released)) {
        return Err(format!("fling did not settle in bounds: {released} -> {y}"));
    }
    Ok(())
}

fn slow_drag(rt: &mut Window, time: f64, paused: bool) -> Result<(), String> {
    prepare(rt, 0)?;
    rt.touch(1, Started, 180., 400., time);
    rt.frame(FRAME);
    let delta = if paused { 15. } else { 1.5 };
    for i in 1..=10 {
        rt.touch(1, Moved, 180., 400. - i as f32 * delta, time + i as f64 * FRAME);
        rt.frame(FRAME);
    }
    let end = time + if paused { 0.32 } else { 0.18 };
    let y = 400. - 10. * delta;
    rt.touch(1, Moved, 180., y - 0.5, end - 0.002);
    rt.touch(1, Ended, 180., y - 0.5, end);
    rt.frame(FRAME);
    let rest = rt.state.scroll()[1];
    rt.state.tick(end + 0.1);
    if rest < 12. || rt.state.scroll()[1] != rest {
        return Err("slow or paused drag drifted after release".into());
    }
    Ok(())
}

fn loupe(rt: &mut Window, time: f64, start: bool) -> Result<(), String> {
    prepare(rt, 0)?;
    let at = view_at(rt, 64., 194.);
    long_press(rt, at, time)?;
    let word = rt.state.document().unwrap().text_page(0).map_err(|e| e.to_string())?.words[0].bbox;
    let knob = if start { view_at(rt, word.x0, word.y0 - 5.) } else { view_at(rt, word.x1, word.y1 + 5.) };
    rt.touch(3, Started, knob.x, knob.y, time + 0.5);
    rt.frame(FRAME);
    let mut last = None;
    for (i, (x, y)) in [(2., 2.), (388., 2.), (388., 842.), (2., 842.)].into_iter().enumerate() {
        rt.touch(3, Moved, x, y, time + 0.52 + i as f64 * FRAME);
        paint(rt);
        let elements = rt.elements();
        let lens = elements.iter().find(|n| n.key.as_deref() == Some("selection-loupe") && !n.exiting).ok_or("missing loupe")?;
        let [left, top, w, h] = lens.rect;
        if left < 0. || top < 0. || left + w > PHONE.0 || top + h > PHONE.1
            || w < 112. || h < 56. || last == Some(lens.rect) || rt.find("loupe-edge").is_none()
            || (x < 10.) != (left < 10.) || (y < 10.) != (top < 100.) {
            return Err(format!("loupe not following finger ({x}, {y}): {:?}", lens.rect));
        }
        last = Some(lens.rect);
    }
    rt.touch(3, if start { Ended } else { reader_desktop::rune::TouchPhase::Cancelled }, 2., 842., time + 0.7);
    paint(rt);
    if rt.find("selection-loupe").is_some() {
        return Err("loupe survived release or cancellation".into());
    }
    Ok(())
}

fn edit_pixels(rt: &mut Window, time: f64) -> Result<(), String> {
    prepare(rt, 0)?;
    let mut now = time;
    let mut tick = |rt: &mut Window| {
        now += FRAME;
        let busy = rt.state.tick(now);
        rt.invalidate();
        rt.frame(FRAME);
        busy
    };
    for _ in 0..500 {
        if !tick(rt) { break; }
    }
    let other = rt.state.page_pixels(1);
    if other.len() < 2 || rt.state.page_pixels(0).len() < 2 {
        return Err("fixture did not warm both pages' previews and tiles".into());
    }
    for op in 0..3 {
        let old = rt.state.page_pixels(0);
        match op {
            0 => {
                let at = view_at(rt, 64., 194.);
                rt.state.select_word(at);
                rt.state.select_tool(Tool::Highlight);
            }
            1 => rt.state.undo(),
            _ => rt.state.redo(),
        }
        let mut swapped = None;
        for _ in 0..500 {
            let current = rt.state.page_pixels(0);
            if other != rt.state.page_pixels(1) || current.len() != old.len() {
                return Err(format!("lost visible pixels during edit {op}"));
            }
            if current != old {
                if current.iter().any(|id| old.contains(id)) || swapped.as_ref().is_some_and(|seen| *seen != current) {
                    return Err("page changed in multiple frames".into());
                }
                swapped = Some(current);
            }
            if !tick(rt) { break; }
        }
        if swapped.is_none() {
            return Err(format!("no complete replacement during edit {op}"));
        }
    }
    Ok(())
}

fn step(rt: &mut Window, action: Action, time: f64, bug: Option<&str>) -> Result<(), String> {
    use Action::*;
    match action {
        Open(kind) => {
            prepare(rt, kind)?;
        }
        Coast(brake) => coast(rt, time, brake, bug == Some(BUG))?,
        Slow(paused) => slow_drag(rt, time, paused)?,
        Loupe(start) => loupe(rt, time, start)?,
        EditPixels => edit_pixels(rt, time)?,
        Drag(distance) => {
            prepare(rt, 0)?;
            let at = view_at(rt, 64., 194.);
            let before = rt.state.scroll()[1];
            rt.touch(1, Started, at.x, at.y, time);
            rt.frame(FRAME);
            for i in 1..=4 {
                rt.touch(1, Moved, at.x, at.y - distance as f32 * i as f32 / 4., time + i as f64 * 0.02);
                rt.frame(FRAME);
                if rt.state.selection().is_some() {
                    return Err("one finger drag selected text".into());
                }
            }
            rt.touch(1, Ended, at.x, at.y - distance as f32, time + 0.1);
            rt.frame(FRAME);
            if rt.state.scroll()[1] < before + distance as f32 - 2. || rt.state.selection().is_some() {
                return Err(format!("expected pan from {before}, got {:?}", rt.state.scroll()));
            }
            let released = rt.state.scroll()[1];
            rt.state.tick(time + 0.12);
            if rt.state.scroll()[1] <= released {
                return Err("pan had no momentum".into());
            }
        }
        ActiveTool(which) => {
            prepare(rt, 0)?;
            let pixels = painted_pages(rt, time)?;
            let before_px = render_page(rt)?;
            let before_count = rt.state.document().ok_or("no document")?.annots(0).len();
            match which {
                ToolAct::Highlight | ToolAct::Underline | ToolAct::Strikeout => {
                    let (label, tool, subtype) = match which {
                        ToolAct::Highlight => ("Highlight", Tool::Highlight, "Highlight"),
                        ToolAct::Underline => ("Underline", Tool::Underline, "Underline"),
                        _ => ("Strike-through", Tool::Strikeout, "StrikeOut"),
                    };
                    activate_via_tools(rt, label, tool)?;
                    let from = view_at(rt, 58., 198.);
                    let to = view_at(rt, 158., 198.);
                    drag_words(rt, from, to, time, 7)?;
                    if bug == Some(MARK_BUG) && matches!(which, ToolAct::Highlight) {
                        rt.state.undo();
                        paint(rt);
                    }
                    check_annot(rt, before_count, &before_px, subtype, None)?;
                    if rt.state.tool() != Some(tool) {
                        return Err(format!("{label} left the tool before Done: {:?}", rt.state.tool()));
                    }
                    if rt.find("active-tool").is_none() {
                        return Err(format!("{label} active tool bar missing"));
                    }
                    click_in(rt, "active-tool", "Done")?;
                    if rt.state.tool().is_some() {
                        return Err(format!("Done did not leave {label}: {:?}", rt.state.tool()));
                    }
                }
                ToolAct::Ink => {
                    activate_via_tools(rt, "Draw", Tool::Ink)?;
                    let from = view_at(rt, 90., 280.);
                    let to = view_at(rt, 170., 320.);
                    stroke(rt, from, to, time, 7)?;
                    check_annot(rt, before_count, &before_px, "Ink", None)?;
                    if rt.state.tool() != Some(Tool::Ink) {
                        return Err("Draw left the tool before Done".into());
                    }
                    click_in(rt, "active-tool", "Done")?;
                    if rt.state.tool().is_some() {
                        return Err("Done did not leave Draw".into());
                    }
                }
                ToolAct::Note => {
                    activate_via_tools(rt, "Add note", Tool::Note)?;
                    let at = view_at(rt, 245., 310.);
                    tap_at(rt, at, time, 8)?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("Add note did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "A note")?;
                    check_annot(rt, before_count, &before_px, "Text", Some("A note"))?;
                }
                ToolAct::AddText => {
                    activate_via_tools(rt, "Add text", Tool::AddText)?;
                    let at = view_at(rt, 140., 340.);
                    tap_at(rt, at, time, 8)?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("Add text did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "A box")?;
                    check_annot(rt, before_count, &before_px, "FreeText", Some("A box"))?;
                }
                ToolAct::EditText => {
                    activate_via_tools(rt, "Edit text", Tool::EditText)?;
                    let from = view_at(rt, 58., 198.);
                    let to = view_at(rt, 122., 198.);
                    drag_words(rt, from, to, time, 7)?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("Edit text drag did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "Simple")?;
                    check_text(rt, &before_px, "Simple", "Sample")?;
                }
                ToolAct::Stamp => {
                    activate_via_tools(rt, "Add stamp", Tool::Stamp)?;
                    let at = view_at(rt, 210., 410.);
                    tap_at(rt, at, time, 8)?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("Add stamp did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "Approved")?;
                    check_annot(rt, before_count, &before_px, "Stamp", None)?;
                }
                ToolAct::Signature => {
                    click(rt, "Sign")?;
                    if rt.state.sheet().is_none() || rt.find("mobile-sheet").is_none() {
                        return Err("Sign did not open a sheet".into());
                    }
                    rt.state.back();
                    paint(rt);
                    if rt.state.tool().is_some() {
                        rt.state.back();
                        paint(rt);
                    }
                    rt.state.select_tool(Tool::Signature);
                    paint(rt);
                    if rt.state.tool() != Some(Tool::Signature) {
                        return Err(format!("select_tool(Signature) did not arm drawing: {:?}", rt.state.tool()));
                    }
                    let from = view_at(rt, 130., 300.);
                    let to = view_at(rt, 220., 340.);
                    stroke(rt, from, to, time, 7)?;
                    check_annot(rt, before_count, &before_px, "Stamp", None)?;
                    if rt.state.tool() != Some(Tool::Signature) {
                        return Err("Signature left the tool before Done".into());
                    }
                    click_in(rt, "active-tool", "Done")?;
                    if rt.state.tool().is_some() {
                        return Err("Done did not leave Signature".into());
                    }
                }
                ToolAct::Redact => {
                    activate_via_tools(rt, "Redact", Tool::Redact)?;
                    let from = view_at(rt, 58., 198.);
                    let to = view_at(rt, 122., 198.);
                    drag_words(rt, from, to, time, 7)?;
                    if rt.state.dirty() {
                        return Err("redaction ran before confirmation".into());
                    }
                    if rt.state.sheet() != Some(Sheet::ConfirmRedaction) {
                        return Err(format!("Redact drag did not confirm: {:?}", rt.state.sheet()));
                    }
                    click_in(rt, "mobile-sheet", "Apply redactions")?;
                    check_text(rt, &before_px, "text", "Sample")?;
                }
            }
            if matches!(which, ToolAct::Note) {
                // Notes use a view-space marker rather than baked-in tile pixels.
                if painted_pages(rt, time)? != pixels {
                    return Err("note altered page content".into());
                }
            } else if rt.state.dirty() {
                check_painted_edit(rt, time, &pixels)?;
            }
        }
        SelectionBar(which) => {
            prepare(rt, 0)?;
            let pixels = painted_pages(rt, time)?;
            let before_px = render_page(rt)?;
            let before_count = rt.state.document().ok_or("no document")?.annots(0).len();
            let at = view_at(rt, 64., 194.);
            long_press(rt, at, time)?;
            check_selection_bar(rt, PHONE.0)?;
            match which {
                BarAct::Highlight | BarAct::Underline | BarAct::Strikeout => {
                    let (label, subtype) = match which {
                        BarAct::Highlight => ("Highlight", "Highlight"),
                        BarAct::Underline => ("Underline", "Underline"),
                        _ => ("Strike-through", "StrikeOut"),
                    };
                    click_in(rt, "selection-actions", label)?;
                    if bug == Some(MARK_BUG) && matches!(which, BarAct::Highlight) {
                        rt.state.undo();
                        paint(rt);
                    }
                    check_annot(rt, before_count, &before_px, subtype, None)?;
                    if rt.state.tool().is_some() {
                        return Err(format!("selection {label} left a tool armed: {:?}", rt.state.tool()));
                    }
                    if rt.find("active-tool").is_some() {
                        return Err(format!("selection {label} left the active tool bar"));
                    }
                }
                BarAct::Note => {
                    click_in(rt, "selection-actions", "Note")?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("selection Note did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "A note")?;
                    check_annot(rt, before_count, &before_px, "Text", Some("A note"))?;
                    if rt.state.tool().is_some() {
                        return Err("selection Note left a tool armed".into());
                    }
                }
                BarAct::EditText => {
                    click_in(rt, "selection-actions", "Edit text")?;
                    if rt.state.sheet() != Some(Sheet::Input) {
                        return Err(format!("selection Edit text did not open editor: {:?}", rt.state.sheet()));
                    }
                    type_value(rt, "Simple")?;
                    check_text(rt, &before_px, "Simple", "Sample")?;
                }
                BarAct::Copy => {
                    click_in(rt, "selection-actions", "Copy")?;
                    if !matches!(rt.state.take_request(), Some(Request::Copy(s)) if s == "Sample") {
                        return Err("copy lost the selected word".into());
                    }
                    if rt.state.selection().is_some() {
                        return Err("copy left the selection".into());
                    }
                }
                BarAct::Colour => {
                    click_in(rt, "selection-actions", "Colour")?;
                    if rt.state.sheet() != Some(Sheet::Colour) {
                        return Err(format!("selection Colour did not open sheet: {:?}", rt.state.sheet()));
                    }
                    click_in(rt, "mobile-sheet", "Blue")?;
                    if rt.find("selection-actions").is_none() {
                        return Err("selection bar did not return after Colour".into());
                    }
                    click_in(rt, "selection-actions", "Highlight")?;
                    check_annot(rt, before_count, &before_px, "Highlight", None)?;
                    let doc = rt.state.document().ok_or("no document")?;
                    let annots = doc.annots(0);
                    let a = annots.last().ok_or("highlight missing")?;
                    if let Some(c) = a.color
                        && !(c[2] > c[0])
                    {
                        return Err(format!("highlight did not take the blue swatch: {c:?}"));
                    }
                }
            }
            if matches!(which, BarAct::Note) {
                // Notes use a view-space marker rather than baked-in tile pixels.
                if painted_pages(rt, time)? != pixels {
                    return Err("note altered page content".into());
                }
            } else if rt.state.dirty() {
                check_painted_edit(rt, time, &pixels)?;
            }
        }
        UndoRedo => {
            prepare(rt, 0)?;
            let pixels = painted_pages(rt, time)?;
            let base = render_page(rt)?;
            let at = view_at(rt, 64., 194.);
            long_press(rt, at, time)?;
            click_in(rt, "selection-actions", "Highlight")?;
            if !rt.state.dirty() {
                return Err("highlight did not dirty the document".into());
            }
            if rt.state.tool().is_some() {
                return Err("selection Highlight left a tool armed".into());
            }
            check_painted_edit(rt, time, &pixels)?;
            click(rt, "Undo")?;
            if painted_pages(rt, time)? != pixels {
                return Err("undo did not restore both page textures".into());
            }
            if rt.state.document().ok_or("no document")?.annots(0).iter().any(|a| a.subtype == "Highlight") {
                return Err("undo kept the highlight".into());
            }
            if rt.state.dirty() {
                return Err("undo did not restore clean state".into());
            }
            if rendered_change(&base, &render_page(rt)?) {
                return Err("undo left the highlight rendered".into());
            }
            redo_via_ui(rt)?;
            if !rt.state.dirty() {
                return Err("redo did not restore the edit".into());
            }
            if !rt.state.document().ok_or("no document")?.annots(0).iter().any(|a| a.subtype == "Highlight") {
                return Err("redo lost the highlight".into());
            }
            if !rendered_change(&base, &render_page(rt)?) {
                return Err("redo highlight not rendered".into());
            }
            if rt.state.dirty() {
                check_painted_edit(rt, time, &pixels)?;
            }
        }
        Save(drive) => {
            prepare(rt, 0)?;
            let before_px = render_page(rt)?;
            let at = view_at(rt, 64., 194.);
            long_press(rt, at, time)?;
            click_in(rt, "selection-actions", "Highlight")?;
            let bytes = save_via_more(rt, drive)?;
            let reopened = reader_core::Document::from_bytes(bytes.clone(), None).map_err(|e| e.to_string())?;
            let list = reopened.annots(0);
            if !list.iter().any(|a| a.subtype == "Highlight") {
                return Err("saved highlight missing".into());
            }
            if !rendered_change(&before_px, &render_doc(&reopened)?) {
                return Err("saved highlight not rendered".into());
            }
            if reopened.page_count() != 4 {
                return Err("save changed the page count".into());
            }
            rt.state.saved(rt.state.revision());
            rt.state.open("saved.pdf", bytes.into()).map_err(|e| e.to_string())?;
            paint(rt);
            if rt.state.dirty() {
                return Err("reopened saved file is dirty".into());
            }
            if !rt.state.document().ok_or("no document")?.annots(0).iter().any(|a| a.subtype == "Highlight") {
                return Err("reopened highlight missing".into());
            }
            if !rendered_change(&before_px, &render_page(rt)?) {
                return Err("reopened highlight not rendered".into());
            }
        }
        Form => {
            prepare(rt, 1)?;
            rt.touch(4, Started, 115., 178., time);
            rt.touch(4, Ended, 115., 178., time + 0.06);
            paint(rt);
            // The fixture's widget is [60 360 320 384] in a 500 pt PDF page.
            let at = view_at(rt, 60., 116.);
            let z = rt.state.zoom();
            let editor = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("mobile-input") && !e.exiting).ok_or("no inline editor")?;
            let expected = [at.x, at.y, 260. * z, 24. * z];
            if !editor.focused || editor.rect.into_iter().zip(expected).any(|(a, b)| (a - b).abs() > 1.) {
                return Err(format!("expected focused field at {expected:?}, got {:?} focused={}", editor.rect, editor.focused));
            }
            // Rotating with the keyboard up leaves too little height for an inline editor.
            rt.set_viewport((667., 375.), 1.);
            rt.state.insets = [0., 0., 250., 0.];
            paint(rt);
            let bar = rect(rt, "mobile-sheet").ok_or("missing compact form editor")?;
            if !inside(bar, (667., 125.)) || rt.find("mobile-input").is_none()
                || ["Close", "Done"].iter().any(|label| rt.find_all_by_role_in("mobile-sheet", "button", label).len() != 1)
            {
                return Err(format!("compact form editor or actions clipped above the keyboard: {bar:?}"));
            }
            rt.state.insets = [0.; 4];
            rt.set_viewport(PHONE, 1.);
            paint(rt);
            type_value(rt, "Bob")?;
            if !rt.state.dirty() {
                return Err("field edit did not change the document".into());
            }
            let bytes = rt.state.save_bytes()?;
            let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).map_err(|e| e.to_string())?;
            if !reader_ops::edit::forms::fields(&doc).iter().any(|f| matches!(&f.value, reader_ops::edit::forms::Value::Text(value) if value == "Bob")) {
                return Err("field did not round trip".into());
            }
            rt.state.undo();
        }
        Tap | DoubleTap => {
            prepare(rt, 0)?;
            let z = rt.state.zoom();
            let before = rt.state.chrome();
            for i in 0..if matches!(action, Tap) { 1 } else { 2 } {
                let t = time + i as f64 * 0.15;
                rt.touch(3, Started, 250., 330., t);
                rt.touch(3, Ended, 250., 330., t + 0.05);
                rt.frame(FRAME);
            }
            paint(rt);
            if matches!(action, Tap) && before == rt.state.chrome() {
                return Err("tap did not toggle chrome".into());
            }
            if matches!(action, DoubleTap) && rt.state.zoom() <= z {
                return Err("double tap did not zoom".into());
            }
        }
        Pinch => {
            prepare(rt, 0)?;
            let z = rt.state.zoom();
            for (id, x) in [(1, 145.), (2, 245.)] {
                rt.touch(id, Started, x, 330., time);
            }
            rt.frame(FRAME);
            for (id, x) in [(1, 95.), (2, 295.)] {
                rt.touch(id, Moved, x, 330., time + 0.1);
            }
            rt.frame(FRAME);
            for (id, x) in [(1, 95.), (2, 295.)] {
                rt.touch(id, Ended, x, 330., time + 0.2);
            }
            rt.frame(FRAME);
            paint(rt);
            // At fit width, the first sheet starts at (8,12); at 2x it has the full 12pt gutter on both axes.
            let scroll = rt.state.scroll();
            let focal = Point::new((scroll[0] + 195. - 12.) / rt.state.zoom(), (scroll[1] + 330. - 64.) / rt.state.zoom());
            if (focal.x - (195. - 8.) / z).abs() > 2. || (focal.y - (330. - 64.) / z).abs() > 2. {
                return Err(format!("pinch moved the focal point: {scroll:?}"));
            }
            if (rt.state.zoom() / z - 2.).abs() > 0.03 {
                return Err(format!("pinch: {z} -> {}", rt.state.zoom()));
            }
        }
        Layout(i) => {
            let (w, h) = [PHONE, (768., 1024.), (320., 568.), (844., 390.)][i as usize % 4];
            cleanup(rt);
            rt.set_viewport((w, h), 1.);
            paint(rt);
            if rt.state.dirty() {
                rt.state.saved(rt.state.revision());
            }
            open(rt, 0)?;
            rt.state.zoom_at(0.001, Point::new(0., 0.));
            rt.state.goto(0);
            paint(rt);
            for key in ["mobile-canvas", "mobile-find", "mobile-more", "mobile-back"] {
                let (x, y) = rt.find(key).ok_or_else(|| format!("missing {key}"))?;
                if !(0.0..w).contains(&x) || !(0.0..h).contains(&y) {
                    return Err(format!("{key} outside {w} x {h}"));
                }
            }
            let wide = w >= 680.;
            if wide {
                if rt.find("mobile-dock").is_some() {
                    return Err("phone dock shown in tablet layout".into());
                }
                for label in ["Pages", "Highlight", "Draw", "Sign", "Add"] {
                    let hits = rt.find_all_by_role("button", label);
                    if hits.is_empty() {
                        return Err(format!("tablet layout missing {label}"));
                    }
                    if !hits.iter().any(|e| {
                        let r = e.rect;
                        r[0] >= 0. && r[1] >= 0. && r[0] + r[2] <= w + 0.5 && r[1] + r[3] <= h + 0.5
                    }) {
                        return Err(format!("tablet {label} outside {w} x {h}"));
                    }
                }
            } else {
                rt.state.whats_new.notice = true;
                paint(rt);
                let toast = rect(rt, "whats-new-toast").ok_or("missing update notice")?;
                let scrubber = rect(rt, "page-scrubber").ok_or("missing page scrubber")?;
                if toast[1] + toast[3] > scrubber[1] {
                    return Err(format!("update notice {toast:?} covers the page scrubber {scrubber:?}"));
                }
                rt.state.whats_new.notice = false;
                paint(rt);
                if rt.find("mobile-dock").is_none() {
                    return Err("phone layout missing dock".into());
                }
                for label in ["Pages", "Highlight", "Draw", "Sign", "Add"] {
                    if rt.find_all_by_role_in("mobile-dock", "button", label).len() != 1 {
                        return Err(format!("phone dock missing {label}"));
                    }
                }
            }
            if i != 3 {
                let at = view_at(rt, 64., 194.);
                long_press(rt, at, time)?;
                check_selection_bar(rt, w)?;
                if let Some((x, y)) = rt.find("selection-actions")
                    && (!(0.0..w).contains(&x) || !(0.0..h).contains(&y))
                {
                    return Err(format!("selection actions outside {w} x {h}"));
                }
                rt.state.back();
                paint(rt);
                if rt.find("selection-actions").is_some() {
                    return Err("selection actions stayed after back".into());
                }
                if wide {
                    click(rt, "Highlight")?;
                } else {
                    click_in(rt, "mobile-dock", "Highlight")?;
                }
                if rt.state.tool() != Some(Tool::Highlight) {
                    return Err(format!("layout Highlight did not arm tool: {:?}", rt.state.tool()));
                }
                if rt.find("active-tool").is_none() {
                    return Err("layout missing active tool bar".into());
                }
                let done = rt.find_all_by_role_in("active-tool", "button", "Done");
                if done.len() != 1 {
                    return Err(format!("layout active tool Done: {} matches", done.len()));
                }
                let r = done[0].rect;
                if r[0] < 0. || r[1] < 0. || r[0] + r[2] > w + 0.5 || r[1] + r[3] > h + 0.5 {
                    return Err(format!("layout Done outside {w} x {h}"));
                }
                if rt.find_all_by_role_in("active-tool", "button", "Colour").len() != 1 {
                    return Err("layout active tool Colour missing".into());
                }
                click_in(rt, "active-tool", "Done")?;
                if rt.state.tool().is_some() {
                    return Err("layout Done did not leave tool".into());
                }
            }
        }
        Pane(i) => {
            use Sheet::*;
            prepare(rt, 0)?;
            let which = [Pages, Outline, Bookmarks, Find, Read, Tools, More, Save, Settings, Arrange, Layers, Export, Ocr, Privacy][i as usize % 14];
            rt.state.show(Some(which));
            paint(rt);
            if rt.find(if which == Find { "mobile-input" } else { "mobile-sheet" }).is_none() {
                return Err(format!("missing {which:?}"));
            }
            if which == Read {
                rt.state.tick(time);
                let before = rt.state.serif;
                click_in(rt, "mobile-sheet", if before { "Sans" } else { "Serif" })?;
                click_in(rt, "mobile-sheet", "Sepia")?;
                if rt.state.serif == before || rt.state.paper != 1 {
                    return Err("reading controls did not apply".into());
                }
                paint(rt);
            }
        }
        Find => {
            prepare(rt, 0)?;
            rt.state.show(Some(Sheet::Find));
            rt.state.find("Sample");
            rt.state.step_hit(true);
            paint(rt);
            if rt.state.page() == 0 {
                return Err("search failed to reach next page".into());
            }
        }
        SpanHighlight => {
            prepare(rt, 0)?;
            let before_px = render_page(rt)?;
            let (sample, text) = {
                let doc = rt.state.document().ok_or("no document")?;
                span_words(doc)?
            };
            let hold_at = view_at(rt, (sample.x0 + sample.x1) * 0.5, (sample.y0 + sample.y1) * 0.5);
            long_press(rt, hold_at, time)?;
            let end_handle = {
                let doc = rt.state.document().ok_or("no document")?;
                let tp = doc.text_page(0).map_err(|e| e.to_string())?;
                let w = tp.words.iter().find(|w| tp.text_range(w.chars.clone()) == "Sample").ok_or("Sample missing")?;
                let r = tp.range_rects(w.chars.clone()).into_iter().last().ok_or("Sample rect missing")?;
                view_at(rt, r.x1, r.y1)
            };
            let target = view_at(rt, text.x1, (text.y0 + text.y1) * 0.5);
            rt.touch(5, Started, end_handle.x, end_handle.y, time + 0.5);
            rt.frame(FRAME);
            for i in 1..=4 {
                let k = i as f32 / 4.;
                rt.touch(5, Moved, end_handle.x + (target.x - end_handle.x) * k, end_handle.y + (target.y - end_handle.y) * k, time + 0.5 + i as f64 * 0.02);
                rt.frame(FRAME);
            }
            rt.touch(5, Ended, target.x, target.y, time + 0.6);
            rt.frame(FRAME);
            paint(rt);
            let selected = rt.state.selected_text();
            if !selected.contains("Sample") || !selected.contains("text") {
                return Err(format!("handle drag selected {selected:?}"));
            }
            if rt.find("selection-actions").is_none() {
                return Err("selection actions missing after handle drag".into());
            }
            click_in(rt, "selection-actions", "Highlight")?;
            check_span(rt, &before_px)?;
            click(rt, "Undo")?;
            if rt.state.document().ok_or("no document")?.annots(0).iter().any(|a| a.subtype == "Highlight") {
                return Err("undo kept the span highlight".into());
            }
            if rt.state.dirty() {
                return Err("undo did not restore clean state".into());
            }
            if rendered_change(&before_px, &render_page(rt)?) {
                return Err("undo left the span highlight rendered".into());
            }
            redo_via_ui(rt)?;
            if !rt.state.dirty() {
                return Err("redo lost the span edit".into());
            }
            check_span(rt, &before_px)?;
            let bytes = save_via_more(rt, false)?;
            let reopened = reader_core::Document::from_bytes(bytes.clone(), None).map_err(|e| e.to_string())?;
            check_span_doc(&reopened, &before_px)?;
            rt.state.saved(rt.state.revision());
            rt.state.open("saved.pdf", bytes.into()).map_err(|e| e.to_string())?;
            paint(rt);
            if rt.state.dirty() {
                return Err("reopened span file is dirty".into());
            }
            check_span(rt, &before_px)?;
        }
        Recents => {
            cleanup(rt);
            rt.set_viewport(PHONE, 1.);
            paint(rt);
            if rt.state.dirty() {
                rt.state.saved(rt.state.revision());
            }
            if rt.state.document().is_some() {
                rt.state.back();
                paint(rt);
            }
            rt.state.clear_recents();
            paint(rt);
            open(rt, 0)?;
            rt.state.zoom_at(0.001, Point::new(0., 0.));
            rt.state.goto(2);
            rt.state.pan(0., 36.);
            paint(rt);
            let page = rt.state.page();
            if page != 2 {
                return Err(format!("expected page 2 after moving, got {page}"));
            }
            let scroll = rt.state.scroll();
            let zoom = rt.state.zoom();
            let rendered = render_page_n(rt, page)?;
            rt.state.back();
            paint(rt);
            if rt.find("mobile-home").is_none() {
                return Err("closing did not return home".into());
            }
            let list = rt.state.recent_files();
            if list.len() != 1 || list[0].name != "report" || list[0].page != page {
                return Err(format!("unexpected recents after close: {}", list.iter().map(|r| format!("{}@{}", r.name, r.page)).collect::<Vec<_>>().join(", ")));
            }
            if rt.find_all_by_role("button", "report").len() != 1 {
                return Err(format!("home recent entry: {} matches", rt.find_all_by_role("button", "report").len()));
            }
            if rt.find_all_by_role("button", "Remove report from recent files").len() != 1 {
                return Err("home recent remove button missing".into());
            }
            click(rt, "report")?;
            if rt.state.document().is_none() {
                return Err("recent entry did not reopen the file".into());
            }
            if rt.state.page() != page {
                return Err(format!("recent reopen landed on page {}, not {page}", rt.state.page()));
            }
            let back = rt.state.scroll();
            if (back[0] - scroll[0]).abs() > 0.6 || (back[1] - scroll[1]).abs() > 0.6 {
                return Err(format!("recent reopen moved scroll from {scroll:?} to {back:?}"));
            }
            if (rt.state.zoom() - zoom).abs() > 0.001 {
                return Err(format!("recent reopen changed zoom from {zoom} to {}", rt.state.zoom()));
            }
            if render_page_n(rt, page)? != rendered {
                return Err("recent reopen changed the rendered PDF".into());
            }
            rt.state.back();
            paint(rt);
            click(rt, "Remove report from recent files")?;
            if !rt.state.recent_files().is_empty() || !rt.find_all_by_role("button", "report").is_empty() {
                return Err("remove recent did not remove the entry".into());
            }
            open(rt, 0)?;
            rt.state.back();
            paint(rt);
            open(rt, 1)?;
            rt.state.back();
            paint(rt);
            if rt.state.recent_files().len() < 2 {
                return Err(format!("expected two recent files, got {}", rt.state.recent_files().len()));
            }
            click(rt, "Settings")?;
            if rt.state.sheet() != Some(Sheet::Settings) {
                return Err(format!("Settings did not open: {:?}", rt.state.sheet()));
            }
            click_in(rt, "mobile-sheet", "Clear recent files")?;
            if !rt.state.recent_files().is_empty() {
                return Err("Clear recent files did not empty recents".into());
            }
            rt.state.back();
            paint(rt);
            if rt.find_all_by_role("button", "report").len() != 0 || rt.find_all_by_role("button", "form.pdf").len() != 0 {
                return Err("recent entries stayed on home after Clear recent files".into());
            }
            prepare(rt, 0)?;
        }
        KeepRecents(from_document) => keep_recents(rt, from_document, bug == Some(RECENTS_BUG))?,
        Appearance(kind) => appearance(rt, kind, bug)?,
        Scan(0) => text_asks_nothing(rt, time)?,
        Scan(1) => scanned_words(rt, time, bug == Some(OCR_BUG))?,
        Scan(which) => recognition_pill(rt, match which { 2 => (360., 780.), 4 => PIXEL_8A, _ => PHONE })?,
        Privacy => {
            home(rt)?;
            if !rt.find_all_by_role("button", "Privacy").is_empty() {
                return Err("Privacy is shown outside settings on home".into());
            }
            if rt.find_all_by_role("button", "Settings").len() != 1 {
                return Err("home Settings missing".into());
            }
            click(rt, "Settings")?;
            if rt.state.sheet() != Some(Sheet::Settings) {
                return Err(format!("Settings did not open: {:?}", rt.state.sheet()));
            }
            if rt.find_all_by_role("button", "Privacy").len() != 1 {
                return Err(format!("expected one Privacy control in settings, got {}", rt.find_all_by_role("button", "Privacy").len()));
            }
            click_in(rt, "mobile-sheet", "Privacy")?;
            if rt.state.sheet() != Some(Sheet::Privacy) || rt.find("mobile-sheet").is_none() {
                return Err("Privacy sheet did not open".into());
            }
            rt.state.back();
            paint(rt);
            prepare(rt, 0)?;
            if !rt.find_all_by_role("button", "Privacy").is_empty() {
                return Err("Privacy control shown on document bars".into());
            }
        }
        HostileLayout(kind) => {
            let str_idx = (kind as usize) % crate::ui_geometry::HOSTILE_STRINGS.len();
            let cfg_idx = ((kind as usize) / crate::ui_geometry::HOSTILE_STRINGS.len()) % 4;
            let hostile = crate::ui_geometry::HOSTILE_STRINGS[str_idx];
            let (size, scale) = [
                ((360., 640.), 1.0),
                ((580., 480.), 1.0),
                ((580., 480.), 1.5),
                (PHONE, 1.5),
            ][cfg_idx];
            cleanup(rt);
            if rt.state.dirty() {
                rt.state.saved(rt.state.revision());
            }
            rt.set_viewport(size, 1.);
            rt.set_system_text_scale(scale);
            let res = (|| -> Result<(), String> {
                let fname = format!("{hostile}.pdf");
                rt.state.open_bytes(fname, text_pdf(2))?;
                paint(rt);
                crate::ui_geometry::require_clean(rt, &format!("mobile-hostile/s{str_idx}c{cfg_idx}/doc"))?;
                for sheet in [Sheet::More, Sheet::Settings, Sheet::PageAppearance, Sheet::Privacy, Sheet::Tools, Sheet::Find] {
                    rt.state.show(Some(sheet));
                    paint(rt);
                    if sheet == Sheet::Find {
                        rt.try_click("mobile-input").map_err(|e| format!("Find mobile-input: {e}"))?;
                        rt.frame(FRAME);
                        rt.paste(hostile);
                        rt.frame(FRAME);
                        drain_search(rt, time)?;
                        paint(rt);
                    }
                    crate::ui_geometry::require_clean(rt, &format!("mobile-hostile/s{str_idx}c{cfg_idx}/{sheet:?}"))?;
                }
                Ok(())
            })();
            rt.state.show(None);
            rt.set_system_text_scale(1.0);
            rt.set_viewport(PHONE, 1.);
            paint(rt);
            res?;
            prepare(rt, 0)?;
        }
    }
    paint(rt);
    crate::ui_geometry::require_clean(rt, &format!("mobile-view/{action:?}"))?;
    let s = &rt.state;
    if s.document().is_none_or(|d| s.page() >= d.page_count())
        || !(0.001..=16.01).contains(&s.zoom())
        || s.scroll().iter().any(|v| !v.is_finite() || *v < 0.)
    {
        return Err("page, scroll or zoom escaped its bounds".into());
    }
    if let Some(e) = s.error() {
        return Err(e.into());
    }
    Ok(())
}
pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}

fn rect(rt: &Window, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).map(|e| e.rect)
}
/// A line of the text `key` that starts with a unit its number ended the line before ("3.1" /
/// "MB"), read off each line's first byte at the text's left edge, a point at a time.
fn unit_alone(rt: &Window, key: &str) -> Option<String> {
    let words = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)?;
    let (text, r) = (words.text.unwrap_or_default(), words.rect);
    let mut y = r[1] + 0.5;
    while y < r[1] + r[3] {
        if let Some(at) = rt.text_offset_at(key, r[0] + 0.5, y).filter(|&at| at > 0 && text.is_char_boundary(at))
            && text[..at].trim_end().ends_with(|c: char| c.is_ascii_digit())
        {
            return Some(text[at..].to_string());
        }
        y += 1.;
    }
    None
}
fn inside(r: [f32; 4], (w, h): (f32, f32)) -> bool {
    r[2] > 0. && r[3] > 0. && r[0] >= 0. && r[1] >= 0. && r[0] + r[2] <= w + 0.5 && r[1] + r[3] <= h + 0.5
}
fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

struct Lcg(u64);

impl Lcg {
    fn new(seed: u8) -> Self {
        Self(0x9E37_79B9_7F4A_7C15 ^ (u64::from(seed) + 1).wrapping_mul(0xBF58_476D_1CE4_E5B9))
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[(self.next() as usize) % items.len()]
    }
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = (self.next() as usize) % (i + 1);
            items.swap(i, j);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AppearanceState {
    system_dark: bool,
    appearance: Appearance,
    page_appearance: PageAppearance,
    custom_paper: [u8; 3],
    custom_ink: [u8; 3],
    keep_images: bool,
    override_preset: Option<PagePreset>,
}

impl AppearanceState {
    fn read(rt: &Window, system_dark: bool) -> Self {
        let s = &rt.state;
        Self {
            system_dark,
            appearance: s.appearance,
            page_appearance: s.page_appearance(),
            custom_paper: s.custom_paper(),
            custom_ink: s.custom_ink(),
            keep_images: s.keep_images(),
            override_preset: s.page_theme_override(),
        }
    }
    fn app_dark(&self) -> bool {
        match self.appearance {
            Appearance::System => self.system_dark,
            Appearance::Light => false,
            Appearance::Dark => true,
        }
    }
    fn default_theme(&self) -> PageTheme {
        self.page_appearance.resolve(self.app_dark(), self.custom_paper, self.custom_ink, self.keep_images)
    }
    fn page_theme(&self) -> PageTheme {
        match self.override_preset {
            Some(preset) => preset.resolve(self.custom_paper, self.custom_ink, self.keep_images),
            None => self.default_theme(),
        }
    }
    fn check(&self, rt: &Window, at: &str) -> Result<(), String> {
        let s = &rt.state;
        if s.appearance != self.appearance {
            return Err(format!("{at}: app appearance {:?}, expected {:?}", s.appearance, self.appearance));
        }
        let dark = self.app_dark();
        if s.dark != dark {
            return Err(format!("{at}: effective app dark {}, expected {dark}", s.dark));
        }
        if s.page_appearance() != self.page_appearance {
            return Err(format!("{at}: page appearance {:?}, expected {:?}", s.page_appearance(), self.page_appearance));
        }
        if s.custom_paper() != self.custom_paper || s.custom_ink() != self.custom_ink {
            return Err(format!(
                "{at}: custom colours {:?}/{:?}, expected {:?}/{:?}",
                s.custom_paper(),
                s.custom_ink(),
                self.custom_paper,
                self.custom_ink
            ));
        }
        if s.keep_images() != self.keep_images {
            return Err(format!("{at}: keep images {}, expected {}", s.keep_images(), self.keep_images));
        }
        let want_default = self.default_theme();
        if s.default_page_theme() != want_default {
            return Err(format!("{at}: default page theme {:?}, expected {want_default:?}", s.default_page_theme()));
        }
        let want = self.page_theme();
        if s.page_theme() != want {
            return Err(format!("{at}: page theme {:?}, expected {want:?}", s.page_theme()));
        }
        if s.dark_pages() != want.is_dark() {
            return Err(format!("{at}: dark_pages {} disagrees with page theme {want:?}", s.dark_pages()));
        }
        if s.page_theme_override() != self.override_preset {
            return Err(format!("{at}: page override {:?}, expected {:?}", s.page_theme_override(), self.override_preset));
        }
        Ok(())
    }
}

fn plant_follow_app_bug(rt: &mut Window, expected: &AppearanceState, bug: Option<&str>) -> Result<(), String> {
    if bug == Some(FOLLOW_APP_BUG)
        && expected.page_appearance == PageAppearance::FollowApp
        && expected.app_dark() != expected.system_dark
    {
        let raw = if expected.system_dark { PagePreset::Dark } else { PagePreset::Original };
        rt.state.set_page_preset(Some(raw));
        paint(rt);
        if rt.state.dark != expected.app_dark() {
            return Err(format!(
                "planted Follow app bug changed effective app dark to {}, expected {}",
                rt.state.dark,
                expected.app_dark()
            ));
        }
    }
    Ok(())
}

/// Scroll a keyed control into its sheet viewport, click it, and settle the view.
fn click_key_revealed(rt: &mut Window, key: &str) -> Result<(), String> {
    let k = key.to_owned();
    rt.update(move |_, tx| {
        tx.instant();
        tx.scroll_into_view(k);
    });
    paint(rt);
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    paint(rt);
    Ok(())
}

fn close_sheet_ui(rt: &mut Window) -> Result<(), String> {
    if rt.state.sheet().is_some() {
        click_key_revealed(rt, "close-sheet")?;
        if rt.state.sheet().is_some() {
            return Err(format!("close sheet left {:?}", rt.state.sheet()));
        }
    }
    Ok(())
}

fn scroll_settings_top(rt: &mut Window) -> Result<(), String> {
    if rt.state.sheet() != Some(Sheet::Settings) {
        return Err(format!("Settings is not open: {:?}", rt.state.sheet()));
    }
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_instant("sheet-Settings", 0., 0.);
    });
    paint(rt);
    Ok(())
}

fn scroll_settings_bottom(rt: &mut Window) -> Result<(), String> {
    if rt.state.sheet() != Some(Sheet::Settings) {
        return Err(format!("Settings is not open: {:?}", rt.state.sheet()));
    }
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_instant("sheet-Settings", 0., 1_000_000.);
    });
    paint(rt);
    Ok(())
}

fn scroll_sheet_bottom(rt: &mut Window, sheet: Sheet) -> Result<(), String> {
    if rt.state.sheet() != Some(sheet) {
        return Err(format!("{sheet:?} is not open: {:?}", rt.state.sheet()));
    }
    let key = format!("sheet-{sheet:?}");
    rt.update(move |_, tx| {
        tx.instant();
        tx.scroll_to_instant(key, 0., 1_000_000.);
    });
    paint(rt);
    Ok(())
}

fn check_colour_fields_aligned(rt: &Window, label: &str) -> Result<(), String> {
    let fields = rect(rt, "page-colour-fields").ok_or_else(|| format!("{label}: missing colour fields row"))?;
    let paper = rect(rt, "page-paper-input").ok_or_else(|| format!("{label}: missing paper input"))?;
    let ink = rect(rt, "page-ink-input").ok_or_else(|| format!("{label}: missing ink input"))?;
    if (paper[1] - ink[1]).abs() > 0.5 || (paper[3] - ink[3]).abs() > 0.5 || (paper[2] - ink[2]).abs() > 1.0 {
        return Err(format!("{label}: colour inputs are no longer aligned: paper {paper:?}, ink {ink:?}"));
    }
    if paper[0] >= ink[0] || ink[0] < paper[0] + paper[2] - 0.5 {
        return Err(format!("{label}: colour inputs shifted horizontally: paper {paper:?}, ink {ink:?}"));
    }
    for input in [paper, ink] {
        if input[0] < fields[0] - 0.5
            || input[1] < fields[1] - 0.5
            || input[0] + input[2] > fields[0] + fields[2] + 0.5
            || input[1] + input[3] > fields[1] + fields[3] + 0.5
        {
            return Err(format!("{label}: colour input {input:?} escaped the fields row {fields:?}"));
        }
    }
    for (input, key) in [(paper, "page-paper-error"), (ink, "page-ink-error")] {
        if let Some(error) = rect(rt, key)
            && error[1] < input[1] + input[3] - 0.5
        {
            return Err(format!("{label}: {key} {error:?} overlaps its input {input:?}"));
        }
    }
    Ok(())
}

fn plant_invalid_hex_bug(rt: &mut Window, paper_field: bool, bug: Option<&str>) {
    if bug != Some(INVALID_HEX_BUG) {
        return;
    }
    let (paper, ink) = if paper_field {
        let current = rt.state.custom_paper();
        let bad = if current == [0, 0, 0] { [0xFF, 0, 0xFF] } else { [0, 0, 0] };
        (bad, rt.state.custom_ink())
    } else {
        let current = rt.state.custom_ink();
        let bad = if current == [0, 0, 0] { [0xFF, 0, 0xFF] } else { [0, 0, 0] };
        (rt.state.custom_paper(), bad)
    };
    rt.state.set_custom_page_colours(paper, ink, false);
    paint(rt);
}

fn open_more(rt: &mut Window) -> Result<(), String> {
    click_key(rt, "mobile-more")?;
    if rt.state.sheet() != Some(Sheet::More) {
        return Err(format!("More did not open: {:?}", rt.state.sheet()));
    }
    Ok(())
}

fn open_settings_via_more(rt: &mut Window) -> Result<(), String> {
    open_more(rt)?;
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_to_instant("sheet-More", 0., 1_000_000.);
    });
    paint(rt);
    click_in(rt, "mobile-sheet", "Settings")?;
    if rt.state.sheet() != Some(Sheet::Settings) {
        return Err(format!("Settings did not open: {:?}", rt.state.sheet()));
    }
    Ok(())
}

fn open_page_appearance(rt: &mut Window) -> Result<(), String> {
    open_more(rt)?;
    // The landscape menu puts two actions on each line. Both the action name and
    // the current choice must survive the narrower column.
    let labels: Vec<_> = rt.elements().into_iter().filter(|e| {
        e.path.contains("/mobile-page-appearance-row/") && e.text.is_some() && !e.exiting
    }).collect();
    if labels.len() != 2 || labels.iter().any(|e| e.text_cut || e.rect[2] <= 0.0) {
        return Err("page appearance action or current choice cut off".into());
    }
    click_key_revealed(rt, "mobile-page-appearance-row")?;
    if rt.state.sheet() != Some(Sheet::PageAppearance) {
        return Err(format!("Page appearance did not open: {:?}", rt.state.sheet()));
    }
    Ok(())
}

fn replace_field(rt: &mut Window, key: &str, text: &str) -> Result<(), String> {
    click_key_revealed(rt, key)?;
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods { cmd: true, ..Default::default() } });
    rt.frame(FRAME);
    rt.paste(text);
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}

fn press_enter(rt: &mut Window) -> Result<(), String> {
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}

fn blur_field(rt: &mut Window) -> Result<(), String> {
    rt.update(|_, tx| tx.blur());
    rt.frame(FRAME);
    paint(rt);
    Ok(())
}

fn pick_app(rt: &mut Window, exp: &mut AppearanceState, appearance: Appearance, bug: Option<&str>) -> Result<(), String> {
    scroll_settings_top(rt)?;
    let label = match appearance {
        Appearance::System => "System",
        Appearance::Light => "Light",
        Appearance::Dark => "Dark",
    };
    click_in(rt, "mobile-sheet", label)?;
    exp.appearance = appearance;
    plant_follow_app_bug(rt, exp, bug)?;
    exp.check(rt, &format!("app appearance {label}"))
}

fn pick_os_dark(rt: &mut Window, exp: &mut AppearanceState, dark: bool, bug: Option<&str>) -> Result<(), String> {
    rt.state.set_system_dark(dark);
    paint(rt);
    exp.system_dark = dark;
    plant_follow_app_bug(rt, exp, bug)?;
    exp.check(rt, &format!("OS dark {dark}"))
}

fn pick_page_appearance(
    rt: &mut Window,
    exp: &mut AppearanceState,
    choice: PageAppearance,
    bug: Option<&str>,
) -> Result<(), String> {
    let old_global = exp.page_appearance;
    let had_override = exp.override_preset.is_some();
    click_key_revealed(rt, &format!("page-appearance-{}", choice.id()))?;
    exp.page_appearance = choice;
    if bug == Some(OVERRIDE_BUG) && old_global != choice && had_override {
        rt.state.set_page_preset(None);
        paint(rt);
    }
    exp.check(rt, &format!("page appearance {}", choice.id()))
}

fn toggle_keep_images(rt: &mut Window, exp: &mut AppearanceState) -> Result<(), String> {
    click_key_revealed(rt, "mobile-keep-image-colours")?;
    exp.keep_images = !exp.keep_images;
    exp.check(rt, "keep image colours")
}

fn pick_preset(rt: &mut Window, exp: &mut AppearanceState, preset: Option<PagePreset>) -> Result<(), String> {
    let key = match preset {
        None => "page-appearance-use-default",
        Some(PagePreset::Original) => "page-appearance-original",
        Some(PagePreset::Sepia) => "page-appearance-sepia",
        Some(PagePreset::Sage) => "page-appearance-sage",
        Some(PagePreset::Dark) => "page-appearance-dark",
        Some(PagePreset::Custom) => "page-appearance-custom",
    };
    click_key_revealed(rt, key)?;
    exp.override_preset = preset;
    exp.check(rt, &format!("page preset {preset:?}"))
}

fn click_swatch(rt: &mut Window, exp: &mut AppearanceState, index: usize) -> Result<(), String> {
    click_key_revealed(rt, &format!("page-colour-swatch-{index}"))?;
    let (paper, ink) = PageTheme::CUSTOM_SWATCHES[index];
    exp.custom_paper = paper;
    exp.custom_ink = ink;
    exp.check(rt, &format!("custom swatch {index}"))
}

fn set_live_hex(rt: &mut Window, exp: &mut AppearanceState, paper_field: bool, text: &str) -> Result<(), String> {
    let key = if paper_field { "page-paper-input" } else { "page-ink-input" };
    replace_field(rt, key, text)?;
    let rgb = reader_core::parse_hex_rgb_exact(text)
        .ok_or_else(|| format!("test hex {text:?} is not an exact six-digit colour"))?;
    if paper_field {
        exp.custom_paper = rgb;
    } else {
        exp.custom_ink = rgb;
    }
    if paper_field && rt.state.paper_error || !paper_field && rt.state.ink_error {
        return Err(format!("valid hex {text:?} marked an error"));
    }
    exp.check(rt, &format!("live hex {key} {text}"))
}

fn make_low_contrast(rt: &mut Window, exp: &mut AppearanceState, label: &str, seed: u8) -> Result<(), String> {
    let pairs = [
        ([0xF0, 0xF0, 0xF0], [0xE0, 0xE0, 0xE0]),
        ([0x30, 0x30, 0x30], [0x40, 0x40, 0x40]),
        ([0xAA, 0x88, 0xCC], [0x99, 0x77, 0xBB]),
    ];
    let (paper, ink) = pairs[(usize::from(seed)) % pairs.len()];
    set_live_hex(rt, exp, true, &format_hex_rgb(paper))?;
    set_live_hex(rt, exp, false, &format_hex_rgb(ink))?;
    if contrast_ratio(exp.custom_paper, exp.custom_ink) >= PageTheme::MIN_CONTRAST {
        return Err("fixture colours are not low contrast".into());
    }
    if rect(rt, "page-colours-low-contrast").is_none() {
        return Err("low contrast warning is missing".into());
    }
    crate::ui_geometry::require_clean(rt, &format!("{label}/low-contrast"))
}

fn improve_low_contrast(
    rt: &mut Window,
    exp: &mut AppearanceState,
    bug: Option<&str>,
    label: &str,
) -> Result<(), String> {
    let old_ink = exp.custom_ink;
    click_key_revealed(rt, "page-colours-improve")?;
    if bug == Some(CONTRAST_BUG) {
        rt.state.set_custom_page_colours(rt.state.custom_paper(), old_ink, true);
        paint(rt);
    }
    if rt.state.custom_paper() != exp.custom_paper {
        return Err("Improve contrast changed paper".into());
    }
    let improved = rt.state.custom_ink();
    let ratio = contrast_ratio(exp.custom_paper, improved);
    if ratio < PageTheme::MIN_CONTRAST {
        return Err(format!("Improve contrast left ink at contrast {ratio:.2}"));
    }
    if improved == old_ink {
        return Err("Improve contrast left ink unchanged".into());
    }
    if rect(rt, "page-colours-low-contrast").is_some() {
        return Err("low contrast warning stayed after Improve contrast".into());
    }
    if rt.state.paper_error || rt.state.ink_error {
        return Err("Improve contrast left a hex error".into());
    }
    if rt.state.ink_hex.text != format_hex_rgb(improved) {
        return Err("Improve contrast did not sync the ink draft".into());
    }
    exp.custom_ink = improved;
    exp.check(rt, "improve contrast")?;
    crate::ui_geometry::require_clean(rt, &format!("{label}/improved"))
}

fn reset_appearance(rt: &mut Window, exp: &mut AppearanceState) -> Result<(), String> {
    cleanup(rt);
    if rt.state.document().is_none() {
        return Err("appearance fixture lost its document before reset".into());
    }
    rt.state.set_system_dark(false);
    rt.state.set_custom_page_colours(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true);
    paint(rt);
    exp.system_dark = false;
    exp.custom_paper = PageTheme::DEFAULT_CUSTOM_PAPER;
    exp.custom_ink = PageTheme::DEFAULT_CUSTOM_INK;
    open_settings_via_more(rt)?;
    pick_app(rt, exp, Appearance::System, None)?;
    pick_page_appearance(rt, exp, PageAppearance::Original, None)?;
    if !exp.keep_images {
        toggle_keep_images(rt, exp)?;
    }
    if exp.override_preset.is_some() {
        close_sheet_ui(rt)?;
        open_page_appearance(rt)?;
        pick_preset(rt, exp, None)?;
        close_sheet_ui(rt)?;
    } else {
        close_sheet_ui(rt)?;
    }
    exp.check(rt, "appearance reset")
}

fn appearance_doc_prepare(rt: &mut Window, size: (f32, f32), tablet: bool) -> Result<(), String> {
    cleanup(rt);
    home(rt)?;
    rt.state.set_tablet_hint(tablet);
    rt.set_viewport(size, 1.);
    rt.set_system_text_scale(1.);
    paint(rt);
    if rt.state.dirty() {
        rt.state.saved(rt.state.revision());
    }
    open(rt, 0)?;
    rt.state.zoom_at(0.001, Point::new(0., 0.));
    rt.state.goto(0);
    paint(rt);
    if rt.state.sheet().is_some() || rt.state.document().is_none() {
        return Err("appearance fixture did not settle on a document".into());
    }
    Ok(())
}

fn appearance(rt: &mut Window, kind: AppAct, bug: Option<&str>) -> Result<(), String> {
    match kind {
        AppAct::AppAndPages(seed) => app_and_pages(rt, bug, seed),
        AppAct::CustomColours(seed) => custom_colours(rt, bug, seed),
        AppAct::OverrideSheet(seed) => override_sheet(rt, bug, seed),
        AppAct::TabsAndOpen(seed) => tabs_and_open(rt, bug, seed),
        AppAct::Geometry(seed) => appearance_geometry(rt, bug, seed),
        AppAct::SeededSequence(seed) => seeded_sequence(rt, bug, seed),
    }
}

fn app_and_pages(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    appearance_doc_prepare(rt, PHONE, false)?;
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    exp.check(rt, "appearance baseline")?;
    open_settings_via_more(rt)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    pick_page_appearance(rt, &mut exp, PageAppearance::FollowApp, bug)?;
    if rt.state.page_theme() != PageTheme::Original {
        return Err(format!("Follow app on a light system is {:?}", rt.state.page_theme()));
    }
    pick_os_dark(rt, &mut exp, true, bug)?;
    if !exp.app_dark() || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err(format!("Follow app on a dark system is {:?}", rt.state.page_theme()));
    }
    pick_app(rt, &mut exp, Appearance::Light, bug)?;
    if exp.app_dark() || rt.state.page_theme() != PageTheme::Original {
        return Err(format!("Follow app with Light app on a dark system is {:?}", rt.state.page_theme()));
    }
    pick_os_dark(rt, &mut exp, false, bug)?;
    pick_app(rt, &mut exp, Appearance::Dark, bug)?;
    if !exp.app_dark() || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err(format!("Follow app with Dark app on a light system is {:?}", rt.state.page_theme()));
    }
    pick_os_dark(rt, &mut exp, true, bug)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    let mut pages = PageAppearance::ALL;
    let mut rng = Lcg::new(seed ^ 0x11);
    rng.shuffle(&mut pages);
    for choice in pages {
        pick_page_appearance(rt, &mut exp, choice, bug)?;
        let want = choice.resolve(exp.app_dark(), exp.custom_paper, exp.custom_ink, exp.keep_images);
        if rt.state.page_theme() != want {
            return Err(format!("page appearance {} resolved to {:?}, not {want:?}", choice.id(), rt.state.page_theme()));
        }
    }
    pick_page_appearance(rt, &mut exp, PageAppearance::FollowApp, bug)?;
    toggle_keep_images(rt, &mut exp)?;
    if rt.state.page_theme() != PageTheme::dark(exp.keep_images) || rt.state.page_theme().keep_images() != exp.keep_images {
        return Err(format!("Keep image colours left dark theme {:?}", rt.state.page_theme()));
    }
    toggle_keep_images(rt, &mut exp)?;
    pick_os_dark(rt, &mut exp, false, bug)?;
    pick_app(rt, &mut exp, Appearance::Dark, bug)?;
    if !exp.app_dark() || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err("Dark app on a light system did not darken Follow app pages".into());
    }
    pick_os_dark(rt, &mut exp, true, bug)?;
    pick_app(rt, &mut exp, Appearance::Light, bug)?;
    pick_page_appearance(rt, &mut exp, PageAppearance::Original, bug)?;
    if rt.state.dark || rt.state.page_theme() != PageTheme::Original {
        return Err("Original stayed dark under a light app".into());
    }
    pick_page_appearance(rt, &mut exp, PageAppearance::Dark, bug)?;
    if rt.state.dark || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err(format!(
            "Dark page appearance did not stay dark under a light app: dark={} theme={:?}",
            rt.state.dark,
            rt.state.page_theme()
        ));
    }
    let apps = [Appearance::System, Appearance::Light, Appearance::Dark];
    let pages = PageAppearance::ALL;
    for _ in 0..4 {
        match rng.next() % 4 {
            0 => {
                let app = rng.pick(&apps);
                pick_app(rt, &mut exp, app, bug)?;
            }
            1 => {
                let dark = rng.next() % 2 == 0;
                pick_os_dark(rt, &mut exp, dark, bug)?;
            }
            2 => {
                let page = rng.pick(&pages);
                pick_page_appearance(rt, &mut exp, page, bug)?;
            }
            _ => toggle_keep_images(rt, &mut exp)?,
        }
    }
    reset_appearance(rt, &mut exp)
}

fn custom_colours(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    appearance_doc_prepare(rt, PHONE, false)?;
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    exp.check(rt, "custom baseline")?;
    open_settings_via_more(rt)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    pick_page_appearance(rt, &mut exp, PageAppearance::Custom, bug)?;
    if rect(rt, "page-colour-swatches").is_none() || rect(rt, "page-colour-fields").is_none() {
        return Err("Custom editor did not show for Custom page appearance".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/editor")?;
    crate::ui_geometry::require_clean(rt, "mobile-custom/editor")?;
    let mut rng = Lcg::new(seed ^ 0x22);
    let mut order: Vec<usize> = (0..PageTheme::CUSTOM_SWATCHES.len()).collect();
    rng.shuffle(&mut order);
    for i in order {
        click_swatch(rt, &mut exp, i)?;
        let (paper, ink) = PageTheme::CUSTOM_SWATCHES[i];
        if rt.state.paper_hex.text != format_hex_rgb(paper) || rt.state.ink_hex.text != format_hex_rgb(ink) {
            return Err(format!("swatch {i} did not sync hex drafts"));
        }
        if rt.state.paper_error || rt.state.ink_error || rect(rt, "page-paper-error").is_some() || rect(rt, "page-ink-error").is_some() {
            return Err(format!("swatch {i} left a hex error"));
        }
        check_colour_fields_aligned(rt, &format!("mobile-custom/swatch-{i}"))?;
    }
    let dark_swatches = [3usize, 4, 5];
    let dark_index = rng.pick(&dark_swatches);
    click_swatch(rt, &mut exp, dark_index)?;
    if !exp.page_theme().is_dark() || !exp.page_theme().is_custom() {
        return Err(format!("Dark swatch {dark_index} made {:?}", exp.page_theme()));
    }
    let keep = exp.keep_images;
    toggle_keep_images(rt, &mut exp)?;
    if !exp.page_theme().is_custom() || exp.page_theme().keep_images() != exp.keep_images {
        return Err("Keep image colours did not change the dark custom theme".into());
    }
    toggle_keep_images(rt, &mut exp)?;
    if exp.keep_images != keep {
        return Err("Keep image colours did not restore".into());
    }
    click_swatch(rt, &mut exp, 0)?;
    set_live_hex(rt, &mut exp, true, "1F1C18")?;
    set_live_hex(rt, &mut exp, false, "E6DFD3")?;
    check_colour_fields_aligned(rt, "mobile-custom/live")?;
    replace_field(rt, "page-paper-input", "#abc")?;
    exp.check(rt, "three-digit paper draft does not apply early")?;
    if rt.state.paper_error {
        return Err("valid three-digit draft marked an error".into());
    }
    press_enter(rt)?;
    exp.custom_paper = [0xAA, 0xBB, 0xCC];
    exp.check(rt, "three-digit Return expands paper")?;
    if rt.state.paper_hex.text != "#AABBCC" {
        return Err(format!("Return left paper draft {:?}", rt.state.paper_hex.text));
    }
    replace_field(rt, "page-ink-input", "#012")?;
    exp.check(rt, "three-digit ink draft does not apply early")?;
    blur_field(rt)?;
    exp.custom_ink = [0x00, 0x11, 0x22];
    exp.check(rt, "three-digit blur expands ink")?;
    if rt.state.ink_hex.text != "#001122" {
        return Err(format!("blur left ink draft {:?}", rt.state.ink_hex.text));
    }
    let (paper_before, ink_before) = (exp.custom_paper, exp.custom_ink);

    // Partial but syntactically valid draft: no live apply, error only on blur.
    replace_field(rt, "page-paper-input", "#12345")?;
    exp.check(rt, "partial paper draft preserves colours")?;
    if rt.state.paper_error {
        return Err("valid partial paper draft marked an error".into());
    }
    blur_field(rt)?;
    exp.check(rt, "partial paper blur preserves colours")?;
    if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
        return Err("partial paper blur did not show the error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/partial-paper-blur")?;
    crate::ui_geometry::require_clean(rt, "mobile-custom/partial-paper")?;
    replace_field(rt, "page-paper-input", &format_hex_rgb(paper_before))?;
    exp.custom_paper = paper_before;
    exp.custom_ink = ink_before;
    exp.check(rt, "valid paper clears the partial error")?;
    if rt.state.paper_error || rect(rt, "page-paper-error").is_some() {
        return Err("valid paper did not clear the partial error".into());
    }

    // Empty ink draft: live preserves, Return flags the error and keeps the colour.
    replace_field(rt, "page-ink-input", "")?;
    exp.check(rt, "empty ink draft preserves colours")?;
    if rt.state.ink_error {
        return Err("empty ink draft marked a live error".into());
    }
    press_enter(rt)?;
    exp.check(rt, "empty ink Return preserves colours")?;
    if !rt.state.ink_error || rect(rt, "page-ink-error").is_none() {
        return Err("empty ink Return did not show the error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/empty-ink-return")?;
    replace_field(rt, "page-ink-input", &format_hex_rgb(ink_before))?;
    exp.custom_ink = ink_before;
    exp.check(rt, "valid ink clears the empty error")?;
    if rt.state.ink_error || rect(rt, "page-ink-error").is_some() {
        return Err("valid ink did not clear the empty error".into());
    }

    // Invalid live paper draft: error immediately, blur keeps it, colour stays untouched.
    replace_field(rt, "page-paper-input", "#12G")?;
    plant_invalid_hex_bug(rt, true, bug);
    exp.check(rt, "invalid #12G preserves last valid colours")?;
    if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
        return Err("invalid #12G did not show the paper error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/invalid-paper-live")?;
    crate::ui_geometry::require_clean(rt, "mobile-custom/invalid-paper")?;
    blur_field(rt)?;
    exp.check(rt, "invalid paper blur preserves last valid colours")?;
    if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
        return Err("invalid paper blur did not keep the error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/invalid-paper-blur")?;
    replace_field(rt, "page-paper-input", &format_hex_rgb(paper_before))?;
    exp.custom_paper = paper_before;
    exp.custom_ink = ink_before;
    exp.check(rt, "valid paper clears the invalid error")?;
    if rt.state.paper_error || rect(rt, "page-paper-error").is_some() {
        return Err("valid paper did not clear the invalid error".into());
    }

    // Invalid ink draft: error immediately, blur keeps it, colour stays untouched.
    replace_field(rt, "page-ink-input", "ZZZZZZ")?;
    plant_invalid_hex_bug(rt, false, bug);
    exp.check(rt, "invalid ink preserves last valid colours")?;
    if !rt.state.ink_error || rect(rt, "page-ink-error").is_none() {
        return Err("invalid ink did not show the ink error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/invalid-ink-live")?;
    crate::ui_geometry::require_clean(rt, "mobile-custom/invalid-ink")?;
    blur_field(rt)?;
    exp.check(rt, "invalid ink blur preserves last valid colours")?;
    if !rt.state.ink_error || rect(rt, "page-ink-error").is_none() {
        return Err("invalid ink blur did not keep the error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/invalid-ink-blur")?;
    replace_field(rt, "page-ink-input", &format_hex_rgb(ink_before))?;
    exp.custom_ink = ink_before;
    exp.check(rt, "valid ink clears the invalid error")?;
    if rt.state.ink_error || rect(rt, "page-ink-error").is_some() {
        return Err("valid ink did not clear the invalid error".into());
    }

    // Invalid paper with Return keeps the colour and error.
    replace_field(rt, "page-paper-input", "ZZZZZZ")?;
    plant_invalid_hex_bug(rt, true, bug);
    exp.check(rt, "invalid paper preserves last valid colours")?;
    if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
        return Err("invalid paper did not show the paper error".into());
    }
    press_enter(rt)?;
    exp.check(rt, "invalid paper Return preserves last valid colours")?;
    if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
        return Err("invalid paper Return did not keep the error".into());
    }
    check_colour_fields_aligned(rt, "mobile-custom/invalid-paper-return")?;
    crate::ui_geometry::require_clean(rt, "mobile-custom/invalid-paper-return")?;
    replace_field(rt, "page-paper-input", &format_hex_rgb(paper_before))?;
    exp.custom_paper = paper_before;
    exp.custom_ink = ink_before;
    exp.check(rt, "valid paper clears the final error")?;
    if rt.state.paper_error || rect(rt, "page-paper-error").is_some() {
        return Err("valid paper did not clear the final error".into());
    }
    click_swatch(rt, &mut exp, 0)?;
    make_low_contrast(rt, &mut exp, "mobile-custom", seed)?;
    improve_low_contrast(rt, &mut exp, bug, "mobile-custom")?;
    reset_appearance(rt, &mut exp)
}

fn override_sheet(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    appearance_doc_prepare(rt, PHONE, false)?;
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    exp.check(rt, "override baseline")?;
    let mut rng = Lcg::new(seed ^ 0x33);
    let defaults = [PageAppearance::Original, PageAppearance::Sepia, PageAppearance::Sage];
    let start_global = rng.pick(&defaults);
    let other_global = defaults[(usize::from(seed) + 1) % defaults.len()];
    let pinned_preset = match start_global {
        PageAppearance::Original => PagePreset::Original,
        PageAppearance::Sepia => PagePreset::Sepia,
        PageAppearance::Sage => PagePreset::Sage,
        _ => return Err("unexpected default fixture".into()),
    };
    open_settings_via_more(rt)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    pick_page_appearance(rt, &mut exp, start_global, bug)?;
    let default_theme = start_global.resolve(exp.app_dark(), exp.custom_paper, exp.custom_ink, exp.keep_images);
    close_sheet_ui(rt)?;
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, None)?;
    let mut presets = PagePreset::ALL;
    rng.shuffle(&mut presets);
    for preset in presets {
        pick_preset(rt, &mut exp, Some(preset))?;
        let want = preset.resolve(exp.custom_paper, exp.custom_ink, exp.keep_images);
        if rt.state.page_theme() != want {
            return Err(format!("pinned preset {preset:?} resolved to {:?}, not {want:?}", rt.state.page_theme()));
        }
    }
    pick_preset(rt, &mut exp, Some(pinned_preset))?;
    if exp.override_preset != Some(pinned_preset) || rt.state.page_theme() != default_theme {
        return Err(format!(
            "pinning {pinned_preset:?} equal to the default did not keep an override: {:?} {:?}",
            rt.state.page_theme_override(),
            rt.state.page_theme()
        ));
    }
    close_sheet_ui(rt)?;
    open_settings_via_more(rt)?;
    pick_page_appearance(rt, &mut exp, other_global, bug)?;
    if exp.override_preset != Some(pinned_preset) || rt.state.page_theme() != default_theme {
        return Err("changing the global default moved a pinned tab".into());
    }
    close_sheet_ui(rt)?;
    open_page_appearance(rt)?;
    let (global_before, override_before, theme_before) = (exp.page_appearance, exp.override_preset, exp.page_theme());
    click_key_revealed(rt, "page-appearance-change-colours")?;
    if bug == Some(CHANGE_COLOURS_BUG) && global_before != PageAppearance::Custom {
        rt.state.set_page_appearance(PageAppearance::Custom);
        paint(rt);
    }
    exp.check(rt, "Change page colours keeps the global default")?;
    if rt.state.sheet() != Some(Sheet::Settings) || !rt.state.custom_colours_open {
        return Err(format!("Change page colours did not open Settings on the editor: {:?}", rt.state.sheet()));
    }
    if rect(rt, "page-colour-fields").is_none() || rect(rt, "page-colour-swatches").is_none() {
        return Err("Change page colours did not show the Custom editor".into());
    }
    if exp.page_appearance != global_before || exp.override_preset != override_before || exp.page_theme() != theme_before {
        return Err("Change page colours changed the page appearance state".into());
    }
    crate::ui_geometry::require_clean(rt, "mobile-override/change-colours")?;
    close_sheet_ui(rt)?;
    if rt.state.custom_colours_open {
        return Err("closing Settings left the Custom editor forced open".into());
    }
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, None)?;
    let other_theme = other_global.resolve(exp.app_dark(), exp.custom_paper, exp.custom_ink, exp.keep_images);
    if exp.override_preset.is_some() || rt.state.page_theme() != other_theme {
        return Err("Use default did not follow the global default".into());
    }
    close_sheet_ui(rt)?;
    open_settings_via_more(rt)?;
    pick_page_appearance(rt, &mut exp, PageAppearance::FollowApp, bug)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    pick_os_dark(rt, &mut exp, true, bug)?;
    if exp.override_preset.is_some() || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err("Use default did not track Follow app turning dark".into());
    }
    pick_os_dark(rt, &mut exp, false, bug)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    close_sheet_ui(rt)?;
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, Some(PagePreset::Original))?;
    close_sheet_ui(rt)?;
    rt.state.set_system_dark(true);
    paint(rt);
    exp.system_dark = true;
    plant_follow_app_bug(rt, &exp, bug)?;
    exp.check(rt, "pinned Original survives an OS dark flip")?;
    if exp.default_theme() != PageTheme::dark(exp.keep_images) || rt.state.page_theme() != PageTheme::Original {
        return Err("pinned Original did not stay light when the default turned dark".into());
    }
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, None)?;
    if rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
        return Err("Use default did not switch to the new dark default".into());
    }
    reset_appearance(rt, &mut exp)
}

fn tabs_and_open(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    appearance_doc_prepare(rt, (768., 1024.), true)?;
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    exp.check(rt, "tabs baseline")?;
    let mut rng = Lcg::new(seed ^ 0x44);
    let ids = rt.state.tab_ids();
    if ids.len() != 1 {
        return Err(format!("tablet fixture expected one tab, got {}", ids.len()));
    }
    let id_a = ids[0];
    let globals = [PageAppearance::Original, PageAppearance::Sepia, PageAppearance::Sage, PageAppearance::Dark];
    let global_initial = rng.pick(&globals);
    open_settings_via_more(rt)?;
    pick_app(rt, &mut exp, Appearance::System, bug)?;
    pick_page_appearance(rt, &mut exp, PageAppearance::Custom, bug)?;
    let swatch = (rng.next() as usize) % PageTheme::CUSTOM_SWATCHES.len();
    click_swatch(rt, &mut exp, swatch)?;
    if seed & 1 != 0 {
        toggle_keep_images(rt, &mut exp)?;
    }
    if seed & 2 != 0 {
        toggle_keep_images(rt, &mut exp)?;
    }
    pick_page_appearance(rt, &mut exp, global_initial, bug)?;
    if exp.page_appearance == PageAppearance::Custom {
        return Err("global page appearance should not be Custom here".into());
    }
    close_sheet_ui(rt)?;
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, Some(PagePreset::Custom))?;
    if !rt.state.any_tab_uses_custom() {
        return Err("active Custom override not reported by any_tab_uses_custom".into());
    }
    close_sheet_ui(rt)?;
    let saved_override = exp.override_preset;
    open(rt, 1)?;
    let ids = rt.state.tab_ids();
    if ids.len() != 2 {
        return Err(format!("opening a tablet document expected two tabs, got {}", ids.len()));
    }
    let id_b = ids[1];
    if rt.state.active_tab_id() != Some(id_b) {
        return Err("new tablet document is not the active tab".into());
    }
    exp.override_preset = None;
    if bug == Some(OVERRIDE_BUG) && saved_override.is_some() {
        rt.state.set_page_preset(saved_override);
        paint(rt);
    }
    exp.check(rt, "new tab starts unpinned while global settings persist")?;
    if rt.state.page_theme_override().is_some() {
        return Err("a new document inherited the pinned override".into());
    }
    if !rt.state.any_tab_uses_custom() {
        return Err("stashed tab's Custom override not reported by any_tab_uses_custom".into());
    }
    open_settings_via_more(rt)?;
    if exp.page_appearance == PageAppearance::Custom || !rt.state.any_tab_uses_custom() {
        return Err("unpinned tab lost the stashed tab's Custom editor condition".into());
    }
    if rect(rt, "page-colour-fields").is_none() || rect(rt, "page-colour-swatches").is_none() {
        return Err("Custom colour editor not visible on the unpinned tab while another tab is pinned Custom".into());
    }
    crate::ui_geometry::require_clean(rt, "mobile-tabs/custom-editor-visible")?;
    pick_page_appearance(rt, &mut exp, PageAppearance::FollowApp, bug)?;
    if rt.state.page_theme_override().is_some() || rt.state.page_theme() != PageTheme::Original {
        return Err("unpinned tab did not start Follow app light".into());
    }
    if seed % 2 == 0 {
        pick_os_dark(rt, &mut exp, true, bug)?;
        if rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
            return Err("unpinned tab did not follow OS dark".into());
        }
        pick_app(rt, &mut exp, Appearance::Light, bug)?;
        if rt.state.dark || rt.state.page_theme() != PageTheme::Original {
            return Err(format!(
                "unpinned tab did not follow a light app on a dark system: dark={} theme={:?}",
                rt.state.dark,
                rt.state.page_theme()
            ));
        }
    } else {
        pick_app(rt, &mut exp, Appearance::Dark, bug)?;
        if !rt.state.dark || rt.state.page_theme() != PageTheme::dark(exp.keep_images) {
            return Err("unpinned tab did not follow a dark app".into());
        }
        pick_os_dark(rt, &mut exp, true, bug)?;
        pick_app(rt, &mut exp, Appearance::Light, bug)?;
        if rt.state.dark || rt.state.page_theme() != PageTheme::Original {
            return Err("unpinned tab did not follow a light app after OS dark".into());
        }
    }
    exp.check(rt, "unpinned tab tracks Follow app")?;
    close_sheet_ui(rt)?;
    click_key(rt, &format!("tab-{id_a}"))?;
    if rt.state.active_tab_id() != Some(id_a) {
        return Err("tab strip did not switch back to the first tab".into());
    }
    exp.override_preset = saved_override;
    if rt.state.page_theme_override() != saved_override {
        return Err(format!("first tab lost its override: {:?}", rt.state.page_theme_override()));
    }
    let pinned_theme = saved_override
        .ok_or("pinned tab should have a Custom override")?
        .resolve(exp.custom_paper, exp.custom_ink, exp.keep_images);
    if rt.state.page_theme() != pinned_theme {
        return Err(format!("pinned tab theme moved to {:?}, not {pinned_theme:?}", rt.state.page_theme()));
    }
    exp.check(rt, "pinned tab stays pinned while other tab follows global")?;
    if !rt.state.any_tab_uses_custom() {
        return Err("pinned Custom tab not reported by any_tab_uses_custom".into());
    }
    click_key(rt, &format!("tab-{id_b}"))?;
    exp.override_preset = None;
    if rt.state.page_theme_override().is_some() || rt.state.page_theme() != PageTheme::Original {
        return Err("second tab did not stay unpinned after switching".into());
    }
    exp.check(rt, "second tab stays unpinned after Follow app change")?;
    cleanup(rt);
    click_key(rt, "mobile-back")?;
    if rt.state.active_tab_id() != Some(id_a) || rt.state.document().is_none() {
        return Err("closing the unpinned tab did not reveal the pinned tab".into());
    }
    rt.state.set_tablet_hint(false);
    rt.set_viewport(PHONE, 1.);
    paint(rt);
    exp.override_preset = saved_override;
    exp.check(rt, "pinned tab before phone Open")?;
    open(rt, 0)?;
    exp.override_preset = None;
    exp.check(rt, "phone Open starts unpinned while global settings persist")?;
    if rt.state.any_tab_uses_custom() {
        return Err("replaced Custom override lingered in any_tab_uses_custom".into());
    }
    reset_appearance(rt, &mut exp)
}

fn appearance_geometry(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    let mut cases: Vec<((f32, f32), f32, bool)> = vec![
        ((390., 844.), 1., false),
        ((360., 800.), 1., false),
        ((844., 390.), 1., false),
        ((800., 360.), 1., false),
        ((560., 375.), 1., false),
    ];
    if seed & 1 == 0 {
        cases.push(((390., 844.), 1.5, false));
        cases.push(((768., 1024.), 1., true));
    } else {
        cases.push(((844., 390.), 1.5, false));
        cases.push(((1024., 768.), 1., true));
    }
    for ((w, h), scale, tablet) in cases {
        let label = format!("{w}x{h}@{scale}{}", if tablet { "/tablet" } else { "" });
        cleanup(rt);
        if rt.state.dirty() {
            rt.state.saved(rt.state.revision());
        }
        home(rt)?;
        rt.state.set_tablet_hint(tablet);
        rt.set_viewport((w, h), 1.);
        rt.set_system_text_scale(scale);
        paint(rt);
        open(rt, 0)?;
        rt.state.zoom_at(0.001, Point::new(0., 0.));
        rt.state.goto(0);
        paint(rt);
        rt.state.set_system_dark(false);
        paint(rt);
        let mut exp = AppearanceState::read(rt, false);
        exp.check(rt, &format!("{label} geometry baseline"))?;
        open_settings_via_more(rt)?;
        pick_app(rt, &mut exp, Appearance::System, bug)?;
        pick_page_appearance(rt, &mut exp, PageAppearance::Original, bug)?;
        if rect(rt, "page-colour-fields").is_some() {
            return Err(format!("{label}: Custom editor shown for a non-Custom default"));
        }
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-default"))?;
        scroll_settings_bottom(rt)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-default-bottom"))?;
        pick_page_appearance(rt, &mut exp, PageAppearance::Custom, bug)?;
        if rect(rt, "page-colour-fields").is_none() || rect(rt, "page-colour-swatches").is_none() {
            return Err(format!("{label}: Custom editor missing for Custom default"));
        }
        check_colour_fields_aligned(rt, &format!("{label} settings-custom"))?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-custom"))?;
        scroll_settings_bottom(rt)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-custom-bottom"))?;
        replace_field(rt, "page-paper-input", "ZZZZZZ")?;
        plant_invalid_hex_bug(rt, true, bug);
        exp.check(rt, &format!("{label}: invalid hex preserves colours"))?;
        if !rt.state.paper_error || rect(rt, "page-paper-error").is_none() {
            return Err(format!("{label}: invalid hex error is not shown"));
        }
        check_colour_fields_aligned(rt, &format!("{label} settings-invalid"))?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-invalid"))?;
        scroll_settings_bottom(rt)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-invalid-bottom"))?;
        click_swatch(rt, &mut exp, 0)?;
        if rt.state.paper_error || rect(rt, "page-paper-error").is_some() {
            return Err(format!("{label}: swatch did not clear the hex error"));
        }
        make_low_contrast(rt, &mut exp, &format!("mobile-geometry/{label}/settings"), seed)?;
        scroll_settings_bottom(rt)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-low-contrast-bottom"))?;
        improve_low_contrast(rt, &mut exp, bug, &format!("mobile-geometry/{label}/settings"))?;
        scroll_settings_bottom(rt)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/settings-improved-bottom"))?;
        close_sheet_ui(rt)?;
        open_page_appearance(rt)?;
        for key in [
            "page-appearance-use-default",
            "page-appearance-original",
            "page-appearance-sepia",
            "page-appearance-sage",
            "page-appearance-dark",
            "page-appearance-custom",
        ] {
            if rect(rt, key).is_none() {
                return Err(format!("{label}: Page appearance sheet missing {key}"));
            }
        }
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/page-appearance"))?;
        scroll_sheet_bottom(rt, Sheet::PageAppearance)?;
        crate::ui_geometry::require_clean(rt, &format!("mobile-geometry/{label}/page-appearance-bottom"))?;
        close_sheet_ui(rt)?;
    }
    rt.state.set_tablet_hint(false);
    rt.set_viewport(PHONE, 1.);
    rt.set_system_text_scale(1.);
    paint(rt);
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    reset_appearance(rt, &mut exp)?;
    prepare(rt, 0)
}

fn seeded_sequence(rt: &mut Window, bug: Option<&str>, seed: u8) -> Result<(), String> {
    appearance_doc_prepare(rt, PHONE, false)?;
    rt.state.set_system_dark(false);
    paint(rt);
    let mut exp = AppearanceState::read(rt, false);
    exp.check(rt, "seeded baseline")?;
    let mut rng = Lcg::new(seed ^ 0x55);
    open_settings_via_more(rt)?;
    let apps = [Appearance::System, Appearance::Light, Appearance::Dark];
    let app = rng.pick(&apps);
    pick_app(rt, &mut exp, app, bug)?;
    let dark = rng.next() % 2 == 0;
    pick_os_dark(rt, &mut exp, dark, bug)?;
    let pages = PageAppearance::ALL;
    let page = rng.pick(&pages);
    pick_page_appearance(rt, &mut exp, page, bug)?;
    if page == PageAppearance::Custom {
        let swatch = (rng.next() as usize) % PageTheme::CUSTOM_SWATCHES.len();
        click_swatch(rt, &mut exp, swatch)?;
    }
    if rng.next() % 2 == 0 {
        toggle_keep_images(rt, &mut exp)?;
    }
    if rng.next() % 2 == 0 {
        let page = rng.pick(&pages);
        pick_page_appearance(rt, &mut exp, page, bug)?;
    }
    close_sheet_ui(rt)?;
    let presets = PagePreset::ALL;
    let preset = rng.pick(&presets);
    open_page_appearance(rt)?;
    pick_preset(rt, &mut exp, Some(preset))?;
    close_sheet_ui(rt)?;
    let zoom_before = rt.state.zoom();
    rt.state.zoom_at(1.5, Point::new(190., 420.));
    paint(rt);
    if (rt.state.zoom() / zoom_before - 1.5).abs() > 0.05 {
        return Err(format!("themed zoom changed {zoom_before} to {}", rt.state.zoom()));
    }
    let scroll_before = rt.state.scroll()[1];
    rt.state.pan(0., 36.);
    paint(rt);
    if rt.state.scroll()[1] < scroll_before + 30. {
        return Err(format!("themed pan moved scroll from {scroll_before} to {}", rt.state.scroll()[1]));
    }
    let bytes = save_via_more(rt, false)?;
    rt.state.saved(rt.state.revision());
    rt.state.open("saved.pdf", bytes.into()).map_err(|e| e.to_string())?;
    paint(rt);
    exp.override_preset = None;
    exp.check(rt, "save/reopen preserves global appearance")?;
    open(rt, 1)?;
    exp.check(rt, "Open preserves appearance settings")?;
    reset_appearance(rt, &mut exp)
}

/// Settings' Keep recent files, as the browser host keeps it (`recent-files`): off, the list and
/// the kept copies go and nothing opened is added; on again, files opened from then on are.
fn keep_recents(rt: &mut Window, from_document: bool, bug: bool) -> Result<(), String> {
    let listed = |rt: &Window| rt.find_all_by_role("button", "Remove report from recent files").len();
    home(rt)?;
    rt.state.clear_recents();
    open(rt, 0)?;
    rt.state.back();
    paint(rt);
    if rt.state.recent_files().len() != 1 || listed(rt) != 1 {
        return Err("the file opened isn't in recents before the switch".into());
    }
    while rt.state.take_recent_change().is_some() {}
    if from_document {
        open(rt, 0)?;
        click_key(rt, "mobile-more")?;
        click_in(rt, "mobile-sheet", "Settings")?;
    } else {
        click_key(rt, "mobile-settings")?;
    }
    if rt.state.sheet() != Some(Sheet::Settings) {
        return Err(format!("Settings did not open: {:?}", rt.state.sheet()));
    }
    if rt.find_all_by_role_in("mobile-sheet", "switch", "Keep recent files").len() != 1 {
        return Err("Settings has no Keep recent files switch".into());
    }
    click_key(rt, "mobile-recent-files")?;
    if bug {
        rt.state.set_keep_recents(true);
    }
    let mut cleared = false;
    while let Some(change) = rt.state.take_recent_change() {
        cleared |= matches!(change, RecentChange::Clear);
    }
    if !rt.state.recent_files().is_empty() || !cleared {
        return Err("turning Keep recent files off kept the list or its copies".into());
    }
    rt.state.show(None);
    paint(rt);
    if from_document {
        rt.state.back();
        paint(rt);
    }
    if rt.find("mobile-home").is_none() || rt.find("mobile-open").is_none() || listed(rt) != 0 || !rt.find_all_by_role("button", "report").is_empty() {
        return Err("Home still lists recent files with Keep recent files off".into());
    }
    open(rt, 0)?;
    rt.state.back();
    paint(rt);
    if !rt.state.recent_files().is_empty() || listed(rt) != 0 {
        return Err("a file opened with Keep recent files off was kept".into());
    }
    click_key(rt, "mobile-settings")?;
    click_key(rt, "mobile-recent-files")?;
    if !rt.state.keep_recents() {
        return Err("Keep recent files didn't turn on again".into());
    }
    rt.state.show(None);
    paint(rt);
    open(rt, 0)?;
    rt.state.back();
    paint(rt);
    if rt.state.recent_files().len() != 1 || listed(rt) != 1 {
        return Err("a file opened after turning Keep recent files on again isn't kept".into());
    }
    prepare(rt, 0)
}

/// Frames for the view to look at the pages on screen (one unknown page a frame).
fn settle_ocr(rt: &mut Window, time: f64) {
    for i in 0..8 {
        rt.state.tick(time + i as f64 * FRAME);
    }
}

/// A text PDF names no page to the recogniser, wherever it's read: the browser host never loads
/// it or fetches its models.
fn text_asks_nothing(rt: &mut Window, time: f64) -> Result<(), String> {
    prepare(rt, 0)?;
    for page in 0..4 {
        rt.state.goto(page);
        paint(rt);
        settle_ocr(rt, time);
        if rt.state.ocr_pages().is_some() {
            return Err(format!("a text PDF asked for recognition on page {page}"));
        }
    }
    if rt.find("mobile-ocr").is_some() {
        return Err("a recognition pill over a text PDF".into());
    }
    Ok(())
}

/// What the host's recogniser returns for the fixture's pages: two words where text would be.
fn recognised() -> reader_core::OcrPage {
    use reader_core::{OcrLine, OcrPage, OcrWord, Quad, Rect};
    let word = |text: &str, x0: f32, x1: f32| OcrWord { text: text.into(), quad: Quad::from_rect(Rect::new(x0, 180., x1, 204.)), confidence: 0.98 };
    OcrPage { lines: vec![OcrLine { words: vec![word("Scanned", 60., 170.), word("words", 180., 250.)], ..Default::default() }], engine: "tear".into(), ..Default::default() }
}

fn hold(rt: &mut Window, at: Point, time: f64) -> String {
    rt.touch(2, Started, at.x, at.y, time);
    rt.frame(FRAME);
    rt.state.tick(time + 0.42);
    rt.touch(2, Ended, at.x, at.y, time + 0.45);
    paint(rt);
    rt.state.selected_text()
}

/// A scan names the pages on screen; the words the host recognises are found by a search typed
/// before they came, select and copy, and stay when an edit replaces the document.
fn scanned_words(rt: &mut Window, time: f64, bug: bool) -> Result<(), String> {
    prepare(rt, 3)?;
    settle_ocr(rt, time);
    let (doc, pages) = rt.state.ocr_pages().map(|(doc, pages)| (doc.clone(), pages)).ok_or("a scan named no page to the recogniser")?;
    if !pages.contains(&rt.state.page()) {
        return Err(format!("the recogniser was given pages {pages:?}, not page {} on screen", rt.state.page()));
    }
    rt.state.goto(2);
    paint(rt);
    settle_ocr(rt, time);
    if !rt.state.ocr_pages().is_some_and(|(_, pages)| pages.contains(&2)) {
        return Err("scrolling didn't name the pages now on screen".into());
    }
    rt.state.goto(0);
    paint(rt);
    rt.state.show(Some(Sheet::Find));
    paint(rt);
    rt.try_click("mobile-input").map_err(|e| e.to_string())?;
    rt.frame(FRAME);
    rt.paste("Scanned");
    rt.frame(FRAME);
    drain_search(rt, time)?;
    paint(rt);
    let id = doc.id();
    let mut done = Vec::new();
    for page in 0..doc.page_count() {
        doc.set_ocr(page, recognised()).map_err(|e| e.to_string())?;
        done.push((id, page));
    }
    if !rt.state.ocr_recognised(&done) {
        return Err("the view ignored the pages recognised".into());
    }
    drain_search(rt, time)?;
    paint(rt);
    rt.state.step_hit(true);
    paint(rt);
    if rt.state.page() != 1 {
        return Err(format!("a search typed before the words came didn't find them (page {})", rt.state.page()));
    }
    rt.state.show(None);
    rt.state.goto(0);
    paint(rt);
    let at = view_at(rt, 115., 192.);
    if hold(rt, at, time) != "Scanned" {
        return Err(format!("a recognised word didn't select: {:?}", rt.state.selected_text()));
    }
    click_in(rt, "selection-actions", "Copy")?;
    if !matches!(rt.state.take_request(), Some(Request::Copy(words)) if words == "Scanned") {
        return Err("a recognised word didn't copy".into());
    }
    hold(rt, at, time + 1.);
    if bug {
        rt.state.recognizes = false;
    }
    click_in(rt, "selection-actions", "Highlight")?;
    rt.state.recognizes = true;
    let edited = rt.state.document().ok_or("no document")?.clone();
    if edited.id() == id || !rt.state.dirty() {
        return Err("the highlight didn't replace the document".into());
    }
    if (0..edited.page_count()).any(|page| edited.ocr_page(page).is_none()) || !edited.text_page(0).map_err(|e| e.to_string())?.text().contains("Scanned") {
        return Err("an edit dropped the recognised words".into());
    }
    settle_ocr(rt, time + 2.);
    if rt.state.document_ids().contains(&id) || rt.state.ocr_pages().map(|(doc, _)| doc.id()) != Some(edited.id()) {
        return Err("the recogniser still has the document the edit replaced".into());
    }
    rt.state.undo();
    Ok(())
}

/// The recognition pill on a phone: inside the window, above the dock and any error pill, its
/// buttons whole and apart, each sending its request; the pages stay put under it.
fn recognition_pill(rt: &mut Window, size: (f32, f32)) -> Result<(), String> {
    cleanup(rt);
    rt.set_viewport(size, 1.);
    paint(rt);
    if rt.state.dirty() {
        rt.state.saved(rt.state.revision());
    }
    open(rt, 3)?;
    rt.state.zoom_at(0.001, Point::new(0., 0.));
    rt.state.goto(0);
    paint(rt);
    let before = (rt.state.scroll(), rt.state.zoom(), rt.state.page(), rect(rt, "mobile-canvas"), rect(rt, "page-0"));
    let error = |kind| WebOcrPrompt::Error { kind, detail: "NetworkError when attempting to fetch resource.".into(), details_open: false };
    let cases = [
        (WebOcrPrompt::Downloading { loaded: 1_234_567, total: 5_678_901 }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Downloading { loaded: 802_816, total: 3_250_586 }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Downloading { loaded: 0, total: 0 }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Batch { done: 3, total: 120, saving: false }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Batch { done: 3, total: 120, saving: true }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Saving { done: 3, total: 120 }, &["mobile-ocr-cancel"][..]),
        (WebOcrPrompt::Saving { done: 120, total: 120 }, &["mobile-ocr-cancel"][..]),
        (error(WebOcrErrorKind::DownloadOffline), &["mobile-ocr-retry", "mobile-ocr-close"][..]),
        (error(WebOcrErrorKind::PageFailed), &["mobile-ocr-retry", "mobile-ocr-close"][..]),
    ];
    for (prompt, keys) in cases {
        for with_error in [false, true] {
            if with_error {
                rt.state.report("Couldn’t save this PDF. Try again.");
            }
            rt.state.set_ocr_prompt(Some(prompt.clone()));
            paint(rt);
            let pill = rect(rt, "mobile-ocr").ok_or_else(|| format!("{prompt:?}: no pill"))?;
            if !inside(pill, size) || rect(rt, "mobile-dock").is_some_and(|dock| overlap(pill, dock)) {
                return Err(format!("{prompt:?}: the pill {pill:?} leaves the window or covers the dock"));
            }
            if with_error && rect(rt, "mobile-message").is_none_or(|message| !inside(message, size) || overlap(pill, message)) {
                return Err(format!("{prompt:?}: the pill covers the error pill"));
            }
            if let Some(line) = unit_alone(rt, "mobile-ocr-words") {
                return Err(format!("{prompt:?}: at {} pt the pill's words wrap between a size and its unit, a line starting {line:?}", size.0));
            }
            let mut seen: Vec<[f32; 4]> = Vec::new();
            for key in keys {
                let r = rect(rt, key).ok_or_else(|| format!("{prompt:?}: no {key}"))?;
                if !inside(r, size) || r[0] + r[2] > pill[0] + pill[2] + 0.5 || r[2] < 44. || r[3] < 44. || seen.iter().any(|o| overlap(r, *o)) {
                    return Err(format!("{prompt:?}: {key} {r:?} isn't whole inside the pill {pill:?}"));
                }
                seen.push(r);
            }
            if (rt.state.scroll(), rt.state.zoom(), rt.state.page(), rect(rt, "mobile-canvas"), rect(rt, "page-0")) != before {
                return Err(format!("{prompt:?}: the pill moved the pages"));
            }
            for key in keys {
                click_key(rt, key)?;
                let sent = rt.state.take_request();
                let right = match *key {
                    "mobile-ocr-cancel" => matches!(sent, Some(Request::OcrCancel)),
                    "mobile-ocr-retry" => matches!(sent, Some(Request::OcrRetry)),
                    _ => matches!(sent, Some(Request::OcrDismiss)),
                };
                if !right {
                    return Err(format!("{prompt:?}: {key} sent the wrong request"));
                }
            }
            if with_error {
                rt.try_click_by_role_in("mobile-message", "button", "Close").map_err(|e| e.to_string())?;
                paint(rt);
            }
        }
    }
    rt.state.set_ocr_prompt(None);
    paint(rt);
    if rt.find("mobile-ocr").is_some() {
        return Err("the pill stayed after the host cleared it".into());
    }
    Ok(())
}
fn pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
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

fn text_content() -> String {
    "BT /F1 20 Tf 56 300 Td (Sample text) Tj ET".into()
}
fn content_obj(content: &str) -> String {
    format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content)
}

fn text_pdf(n: usize) -> Vec<u8> {
    let content = text_content();
    let content_ref = 4 + n;
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 4)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string());
    for _ in 0..n {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_ref} 0 R >>"));
    }
    objs.push(content_obj(&content));
    pdf(&objs)
}

fn form_pdf() -> Vec<u8> {
    let content = text_content();
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /AcroForm 6 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R /Annots [8 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /Font << /F1 5 0 R >> >> /Contents 9 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        "<< /Fields [8 0 R] /DR << /Font << /Helv 5 0 R >> >> /DA (/Helv 0 Tf 0 g) >>".to_string(),
        content_obj(&content),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [60 360 320 384] /P 3 0 R /V (Alice) /DA (/Helv 12 Tf 0 g) >>".to_string(),
        content_obj(&content),
    ];
    pdf(&objs)
}

/// Scanned pages as a phone's camera app writes them: one image over the whole page, no text.
fn full_scan_pdf(n: usize) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 5)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    objs.push(content_obj("q 420 0 0 500 0 0 cm /Im0 Do Q"));
    objs.push("<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 4 >>\nstream\nzzzz\nendstream".to_string());
    for _ in 0..n {
        objs.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 3 0 R >>".to_string());
    }
    pdf(&objs)
}

fn scan_pdf() -> Vec<u8> {
    let mut content = String::new();
    content.push_str("q 200 0 0 200 110 120 cm /Im0 Do Q\n");
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 420 500] /Resources << /XObject << /Im0 5 0 R >> /Font << /F1 6 0 R >> >> /Contents 4 0 R >>"
            .to_string(),
        content_obj(&content),
        "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 4 >>\nstream\nAAAA\nendstream"
            .to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    pdf(&objs)
}
