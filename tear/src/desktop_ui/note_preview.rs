//! #1263: EPUB footnote hover preview cards must size accurately for CJK, unspaced URLs,
//! English prose, and RTL text, place cleanly inside normal, short-landscape, and scaled
//! viewports without overlapping the hovered link, align short notes to the top inset, and
//! scroll overflowing notes smoothly via real wheel events without scrolling the document behind.
//!
//! Driven through the real desktop app on Rune's headless Runtime with a self-contained EPUB 3
//! book containing five footnotes (short ASCII, medium CJK, long unspaced URL, very long CJK,
//! and RTL Arabic).
//!
//! `--plant-bug --bug-name epub-note-preview-clips-cjk` injects the pre-#1263 view fault where
//! CJK / unspaced note previews underestimate their height to 80 pt and clip the text; the
//! anti-clipping invariant catches and shrinks it immediately.

use super::{Desktop, FRAME, Rt, settle};
use crate::common;
use crate::desktop_ui::invariants::BUG_EPUB_NOTE_CLIPS_CJK;
use reader_desktop::rune::WheelEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-note-preview";
const BUG: &str = BUG_EPUB_NOTE_CLIPS_CJK;
const MAX_STEPS: u32 = 16;

const VIEWPORTS: [(f32, f32); 3] = [(1180.0, 860.0), (620.0, 500.0), (1000.0, 340.0)];
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];
const NOTE_COUNT: usize = 5;

const NOTE_SHORT: usize = 0;
const NOTE_MEDIUM_CJK: usize = 1;
const NOTE_LONG_URL: usize = 2;
const NOTE_VERY_LONG_CJK: usize = 3;
const NOTE_RTL: usize = 4;

fn build_notes_epub() -> Result<Vec<u8>, String> {
    let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="pub-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="pub-id">urn:uuid:12631263-1263-4263-8263-126312631263</dc:identifier>
    <dc:title>Note Preview EPUB</dc:title>
    <dc:language>zh</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
    let medium_cjk = "这是一段没有空格的中文脚注内容用来验证电子书脚注预览卡片在遇到中日韩文字时能够正确计算折行后的真实高度而不会像按空格分词那样误判为只有一行从而把下面的文字直接裁切掉影响阅读体验";
    let long_url = "https://example.org/epub/footnotes/reference/section/2027/very-long-unspaced-identifier-segment-that-must-wrap-cleanly-inside-the-preview-card";
    let very_long_cjk = "这是一段很长的中文注释内容，用于测试超过最大高度时的滚动条与滚轮滚动行为，确保卡片高度受限于上限并且可以通过滚轮顺畅浏览全部内容。".repeat(16);
    let rtl = "هذه ملاحظة هامشية طويلة باللغة العربية لاختبار حساب الارتفاع واتجاه النص التلقائي داخل بطاقة المعاينة دون قص أو تداخل";
    let filler = "<p>Paragraph text to give the chapter enough vertical length so document scrolling can be observed if wheel events leak through the preview card.</p>".repeat(18);
    let ch1 = format!(
        r##"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>Chapter One</title></head>
<body>
  <h1>Notes</h1>
  <p>Footnote links:
    <sup><a id="ref0" href="#fn0" epub:type="noteref" role="doc-noteref">[1]</a></sup>
    <sup><a id="ref1" href="#fn1" epub:type="noteref" role="doc-noteref">[2]</a></sup>
    <sup><a id="ref2" href="#fn2" epub:type="noteref" role="doc-noteref">[3]</a></sup>
    <sup><a id="ref3" href="#fn3" epub:type="noteref" role="doc-noteref">[4]</a></sup>
    <sup><a id="ref4" href="#fn4" epub:type="noteref" role="doc-noteref">[5]</a></sup>
  </p>
  {filler}
  <aside id="fn0" epub:type="footnote"><p>Short note.</p></aside>
  <aside id="fn1" epub:type="footnote"><p>{medium_cjk}</p></aside>
  <aside id="fn2" epub:type="footnote"><p>{long_url}</p></aside>
  <aside id="fn3" epub:type="footnote"><p>{very_long_cjk}</p></aside>
  <aside id="fn4" epub:type="footnote"><p>{rtl}</p></aside>
</body>
</html>"##
    );
    let entries = vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec()),
        ("META-INF/container.xml".to_string(), container.as_bytes().to_vec()),
        ("OEBPS/content.opf".to_string(), opf.as_bytes().to_vec()),
        ("OEBPS/ch1.xhtml".to_string(), ch1.into_bytes()),
    ];
    reader_export::images::bundle_zip(&entries).map_err(|e| format!("bundle epub: {e}"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    SetViewport(usize),
    SetTextScale(usize),
    HoverNote(usize),
    WheelNote,
    Dismiss,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    viewport_idx: usize,
    scale_idx: usize,
    active_note: Option<usize>,
    wheeled: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self { viewport_idx: 0, scale_idx: 0, active_note: None, wheeled: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Snap {
    viewport: [f32; 2],
    link_rect: Option<[f32; 4]>,
    card_rect: Option<[f32; 4]>,
    scroll_rect: Option<[f32; 4]>,
    text_rect: Option<[f32; 4]>,
    scroll_max_y: f64,
    scroll_offset_y: f64,
    wheel_before_note_y: Option<f64>,
    wheel_after_note_y: Option<f64>,
    wheel_before_doc_y: Option<f32>,
    wheel_after_doc_y: Option<f32>,
    has_room: bool,
}

fn poll_preview(rt: &mut Rt) {
    rt.update(|s, tx| {
        let now = tx.clock();
        reader_desktop::link_preview::poll(s, now, tx);
    });
}

fn dwell_and_wait(rt: &mut Rt, expect_card: bool) {
    rt.frame(FRAME);
    rt.frame(0.35);
    poll_preview(rt);
    rt.frame(FRAME);
    let wait = if expect_card { std::time::Duration::from_secs(5) } else { std::time::Duration::from_millis(80) };
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline {
        poll_preview(rt);
        rt.frame(FRAME);
        if rt.presented("link-preview").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    rt.frame(FRAME);
}

fn link_screen_rect(rt: &Rt, note_idx: usize) -> Option<([f32; 4], [f32; 4])> {
    let tab = rt.state.tab()?;
    let doc = tab.doc.as_ref()?;
    let links = doc.links(0);
    let link = links.get(note_idx)?;
    let pr = tab.view.layout.page_rect(0);
    let z = tab.view.layout.zoom;
    let pane_rect = [
        pr.x0 + link.rect[0] * z - tab.view.scroll[0],
        pr.y0 + link.rect[1] * z - tab.view.scroll[1],
        pr.x0 + link.rect[2] * z - tab.view.scroll[0],
        pr.y0 + link.rect[3] * z - tab.view.scroll[1],
    ];
    let origin = rt.presented("canvas").map(|(r, _)| [r[0], r[1]]).unwrap_or(rt.state.canvas_at);
    let win_rect = [origin[0] + pane_rect[0], origin[1] + pane_rect[1], origin[0] + pane_rect[2], origin[1] + pane_rect[3]];
    Some((pane_rect, win_rect))
}

fn has_card_room(link: [f32; 4], vp: [f32; 2]) -> bool {
    let edge = 10.0;
    let gap = 8.0;
    if vp[0] <= 2.0 * edge || vp[1] <= 2.0 * edge {
        return false;
    }
    let x0 = link[0].clamp(0.0, vp[0]);
    let y0 = link[1].clamp(0.0, vp[1]);
    let x1 = link[2].clamp(x0, vp[0]);
    let y1 = link[3].clamp(y0, vp[1]);
    let full_w = vp[0] - 2.0 * edge;
    let full_h = vp[1] - 2.0 * edge;
    let below = vp[1] - edge - y1 - gap;
    let above = y0 - gap - edge;
    let right = vp[0] - edge - x1 - gap;
    let left = x0 - gap - edge;
    let min_w = 202.0;
    let min_h = 80.0 + 32.0 + 2.0;
    (full_w >= min_w && below.max(above) >= min_h) || (right.max(left) >= min_w && full_h >= min_h)
}

fn observe_snap(rt: &Rt, active_note: Option<usize>) -> Snap {
    let pages_origin = rt.presented("canvas").map(|(r, _)| [r[0], r[1]]).unwrap_or(rt.state.canvas_at);
    let rel = |r: [f32; 4]| [r[0] - pages_origin[0], r[1] - pages_origin[1], r[2], r[3]];
    let vp = rt.state.viewport;
    let link_rect = active_note.and_then(|i| link_screen_rect(rt, i)).map(|(pane, _)| pane);
    let has_room = link_rect.is_some_and(|l| has_card_room(l, vp));
    let card_rect = rt.presented("link-preview").map(|(r, _)| rel(r));
    let scroll_rect = rt.presented("link-preview-note-scroll").map(|(r, _)| rel(r));
    let text_rect = rt.presented("link-preview-note-text").map(|(r, _)| rel(r));
    let scroll_max_y = rt.scroll_max_f64("link-preview-note-scroll").map(|(_, y)| y).unwrap_or(0.0);
    let scroll_offset_y = rt.scroll_offset_f64("link-preview-note-scroll").map(|(_, y)| y).unwrap_or(0.0);
    Snap {
        viewport: vp,
        link_rect,
        card_rect,
        scroll_rect,
        text_rect,
        scroll_max_y,
        scroll_offset_y,
        wheel_before_note_y: None,
        wheel_after_note_y: None,
        wheel_before_doc_y: None,
        wheel_after_doc_y: None,
        has_room,
    }
}

fn apply(rt: &mut Rt, action: &Action, active_note: &mut Option<usize>) -> Result<Snap, String> {
    match *action {
        Action::SetViewport(idx) => {
            let (w, h) = *VIEWPORTS.get(idx).ok_or("viewport out of range")?;
            *active_note = None;
            rt.update(|s, _| {
                reader_desktop::link_preview::dismiss(s);
            });
            rt.set_viewport((w, h), 1.0);
            settle(rt);
            Ok(observe_snap(rt, *active_note))
        }
        Action::SetTextScale(idx) => {
            let scale = *SCALES.get(idx).ok_or("scale out of range")?;
            *active_note = None;
            rt.update(|s, _| {
                reader_desktop::link_preview::dismiss(s);
            });
            rt.set_system_text_scale(scale);
            settle(rt);
            Ok(observe_snap(rt, *active_note))
        }
        Action::HoverNote(idx) => {
            if idx >= NOTE_COUNT {
                return Err("note index out of range".into());
            }
            // Dismiss any prior note and scroll the target footnote link into the visible pane.
            rt.update(|s, _| {
                reader_desktop::link_preview::dismiss(s);
                let vp = s.viewport;
                let scale = s.scale;
                if let Some(t) = s.tab_mut()
                    && let Some(doc) = t.doc.as_ref()
                    && let Some(link) = doc.links(0).get(idx)
                {
                    let pr = t.view.layout.page_rect(0);
                    let z = t.view.layout.zoom;
                    let lx = pr.x0 + (link.rect[0] + link.rect[2]) * 0.5 * z;
                    let ly = pr.y0 + (link.rect[1] + link.rect[3]) * 0.5 * z;
                    t.view.scroll = [(lx - vp[0] * 0.3).max(0.0), (ly - vp[1] * 0.25).max(0.0)];
                    t.view.apply_scroll(vp, scale);
                }
            });
            settle(rt);
            let (pane_rect, win_rect) = link_screen_rect(rt, idx).ok_or_else(|| format!("missing link {idx} on page 0"))?;
            let vp = rt.state.viewport;
            let expect_card = has_card_room(pane_rect, vp)
                && pane_rect[0] >= 0.0
                && pane_rect[1] >= 0.0
                && pane_rect[2] <= vp[0]
                && pane_rect[3] <= vp[1];
            let cx = (win_rect[0] + win_rect[2]) * 0.5;
            let cy = (win_rect[1] + win_rect[3]) * 0.5;
            rt.pointer_move(cx, cy);
            dwell_and_wait(rt, expect_card);
            *active_note = Some(idx);
            Ok(observe_snap(rt, *active_note))
        }
        Action::WheelNote => {
            let before_note = rt.scroll_offset_f64("link-preview-note-scroll").map(|(_, y)| y);
            let before_doc = rt.state.tab().map(|t| t.view.scroll[1]);
            if let Some((scroll, _)) = rt.presented("link-preview-note-scroll") {
                let mx = scroll[0] + scroll[2] * 0.5;
                let my = scroll[1] + scroll[3] * 0.5;
                rt.pointer_move(mx, my);
                rt.frame(FRAME);
                rt.wheel_event(WheelEvent::new(0.0, -120.0).precise(true).at(mx, my));
                rt.frame(0.05);
                rt.frame(0.05);
            }
            let after_note = rt.scroll_offset_f64("link-preview-note-scroll").map(|(_, y)| y);
            let after_doc = rt.state.tab().map(|t| t.view.scroll[1]);
            let mut snap = observe_snap(rt, *active_note);
            snap.wheel_before_note_y = before_note;
            snap.wheel_after_note_y = after_note;
            snap.wheel_before_doc_y = before_doc;
            snap.wheel_after_doc_y = after_doc;
            Ok(snap)
        }
        Action::Dismiss => {
            rt.pointer_move(2.0, 2.0);
            rt.frame(FRAME);
            rt.frame(0.35);
            poll_preview(rt);
            rt.frame(FRAME);
            *active_note = None;
            Ok(observe_snap(rt, *active_note))
        }
    }
}

thread_local! {
    static LAST: std::cell::RefCell<Option<Snap>> = const { std::cell::RefCell::new(None) };
    static ACTIVE_NOTE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(super) struct NoteApp(Option<Desktop>);

struct NoteHost;

fn run_on(desktop: &Desktop, f: impl FnOnce(&mut Rt) -> Result<Snap, String> + Send + 'static) -> Result<Snap, Failure> {
    let (tx, rx) = std::sync::mpsc::channel();
    desktop
        .run(move |rt| {
            let res = f(rt);
            let _ = tx.send(res);
            Ok(super::Snap::default())
        })
        .map_err(|e| Failure::assert(HOST, e))?;
    rx.recv()
        .map_err(|_| Failure::assert(HOST, "note preview channel closed"))?
        .map_err(|e| Failure::assert(HOST, e))
}

impl Host for NoteHost {
    type App = NoteApp;
    type Action = Action;
    type Reply = ();
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<NoteApp, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let epub = build_notes_epub().map_err(|e| Failure::assert(HOST, e))?;
        let path = dir.join("notes.epub");
        std::fs::write(&path, epub).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let view_bug = ctx.bug.as_deref().filter(|b| *b == BUG).map(str::to_string);
        let desktop = Desktop::start_with_bug(dir, view_bug)?;
        let open_path = path.clone();
        let snap = run_on(&desktop, move |rt| {
            ACTIVE_NOTE.with(|a| a.set(None));
            rt.update(|s, _| {
                s.tabs.clear();
                s.open_path(open_path);
            });
            settle(rt);
            // Wait for EPUB open to finish.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while rt.state.tab().and_then(|t| t.doc.as_ref()).is_none() {
                if std::time::Instant::now() >= deadline {
                    return Err("timed out opening notes.epub".into());
                }
                settle(rt);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            settle(rt);
            Ok(observe_snap(rt, None))
        })?;
        LAST.with(|l| *l.borrow_mut() = Some(snap));
        Ok(NoteApp(Some(desktop)))
    }

    fn act(&self, app: &mut NoteApp, action: Action, _ctx: &HostCtx) -> Result<(), Failure> {
        let desktop = app.0.as_ref().ok_or_else(|| Failure::assert(HOST, "host closed"))?;
        let snap = run_on(desktop, move |rt| {
            let mut active = ACTIVE_NOTE.with(|a| a.get());
            let snap = apply(rt, &action, &mut active)?;
            ACTIVE_NOTE.with(|a| a.set(active));
            Ok(snap)
        })?;
        LAST.with(|l| *l.borrow_mut() = Some(snap));
        Ok(())
    }

    fn observe(&self, _app: &NoteApp, _ctx: &HostCtx) -> Option<Snap> {
        LAST.with(|l| l.borrow().clone())
    }
}

pub(super) struct NotePreviewUi;

impl Test for NotePreviewUi {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("EPUB footnote hover preview cards size accurately for CJK/URL/RTL notes, align short notes to top inset, and scroll overflowing notes via real wheel events".into()),
            max_steps: Some(MAX_STEPS),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, NoteHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let mut c = Vec::new();
        for i in 0..NOTE_COUNT {
            c.push(Choice::exact(Action::HoverNote(i)).weight(4));
        }
        if w.state.active_note.is_some() {
            c.push(Choice::exact(Action::WheelNote).weight(4));
            c.push(Choice::exact(Action::Dismiss).weight(2));
        }
        for i in 0..VIEWPORTS.len() {
            c.push(Choice::exact(Action::SetViewport(i)).weight(2));
        }
        for i in 0..SCALES.len() {
            c.push(Choice::exact(Action::SetTextScale(i)).weight(1));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::SetViewport(i) => {
                m.viewport_idx = *i;
                m.active_note = None;
                m.wheeled = false;
            }
            Action::SetTextScale(i) => {
                m.scale_idx = *i;
                m.active_note = None;
                m.wheeled = false;
            }
            Action::HoverNote(i) => {
                m.active_note = Some(*i);
                m.wheeled = false;
            }
            Action::WheelNote => {
                m.wheeled = true;
            }
            Action::Dismiss => {
                m.active_note = None;
                m.wheeled = false;
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let snap: Snap = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or(Value::Null)).map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let m = &*w.state;
        let fail = |what: &str, detail: String| Failure::assert(what, format!("{detail}; model={m:?}; snap={snap:?}"));

        let Some(note_idx) = m.active_note else {
            if snap.card_rect.is_some() {
                return Err(fail("dismissed-card", "preview card remained mounted after dismiss".into()));
            }
            return Ok(());
        };

        if !snap.has_room {
            return Ok(());
        }
        let Some(card) = snap.card_rect else {
            return Err(fail("missing-card", format!("note {note_idx} card did not appear despite room in viewport {:?}", snap.viewport)));
        };
        let Some(scroll) = snap.scroll_rect else {
            return Err(fail("missing-scroll", "note card missing scroll viewport".into()));
        };
        let Some(txt) = snap.text_rect else {
            return Err(fail("missing-text", "note card missing text element".into()));
        };
        let vp = snap.viewport;
        if card[0] < -0.5 || card[1] < -0.5 || card[0] + card[2] > vp[0] + 0.5 || card[1] + card[3] > vp[1] + 0.5 {
            return Err(fail("card-out-of-bounds", format!("card {card:?} escapes viewport {vp:?}")));
        }
        if let Some(link) = snap.link_rect {
            let overlaps = card[0] < link[2] - 0.5 && card[0] + card[2] > link[0] + 0.5 && card[1] < link[3] - 0.5 && card[1] + card[3] > link[1] + 0.5;
            if overlaps {
                return Err(fail("card-overlaps-link", format!("card {card:?} overlaps hovered link {link:?}")));
            }
        }
        // Width wrapping: text never overflows horizontally past scroll viewport inner width.
        if txt[2] > scroll[2] - 20.0 {
            return Err(fail("text-width-overflow", format!("text width {:.1} exceeds scroll inner width {:.1}", txt[2], scroll[2] - 24.0)));
        }
        // Before scrolling, text must sit at top padding (~12 pt), proving body is inside the scroll viewport.
        if !m.wheeled && snap.scroll_offset_y <= 0.5 {
            let top_inset = txt[1] - scroll[1];
            if !(8.0..=18.0).contains(&top_inset) {
                return Err(fail("top-inset", format!("note {note_idx} text top inset {top_inset:.1} outside [8, 18] (short notes must not sink to bottom)")));
            }
        }
        // Core #1263 anti-clipping invariant: when the card is NOT clamped to NOTE_MAX_H (406 pt content)
        // and there is vertical headroom on its placed side, medium CJK / URL / RTL / short notes must show
        // all text without clipping or unexpected overflow.
        let headroom = snap.link_rect.map_or(0.0, |l| {
            let placed_beside = card[0] >= l[2] - 0.5 || card[0] + card[2] <= l[0] + 0.5;
            if placed_beside {
                vp[1] - 20.0 - 34.0
            } else {
                let below = vp[1] - 10.0 - l[3] - 8.0 - 34.0;
                let above = l[1] - 18.0 - 34.0;
                below.max(above)
            }
        });
        if matches!(note_idx, NOTE_SHORT | NOTE_MEDIUM_CJK | NOTE_LONG_URL | NOTE_RTL) && scroll[3] < 400.0 && headroom > scroll[3] + 2.0 {
            if snap.scroll_max_y > 1.0 {
                return Err(fail(
                    "note-height-clips-text",
                    format!("note {note_idx} clipped inside undersized {:.1} pt viewport (scroll_max_y={:.1}, headroom={headroom:.1})", scroll[3], snap.scroll_max_y),
                ));
            }
            if !m.wheeled && txt[1] + txt[3] > scroll[1] + scroll[3] + 1.0 {
                return Err(fail(
                    "note-text-bottom-clipped",
                    format!("note {note_idx} text bottom {:.1} clipped by scroll bottom {:.1}", txt[1] + txt[3], scroll[1] + scroll[3]),
                ));
            }
        }
        // Very long CJK note must clamp to NOTE_MAX_H (440 pt) and actually be scrollable.
        if note_idx == NOTE_VERY_LONG_CJK {
            if card[3] > 440.5 {
                return Err(fail("card-exceeds-max-h", format!("card height {:.1} > 440", card[3])));
            }
            if snap.scroll_max_y <= 20.0 {
                return Err(fail("long-note-unscrollable", format!("very long CJK note has scroll_max_y={:.1}", snap.scroll_max_y)));
            }
        }
        // Wheel scrolling over the note card must scroll overflowing notes and never scroll the document behind.
        if m.wheeled {
            if let (Some(bd), Some(ad)) = (snap.wheel_before_doc_y, snap.wheel_after_doc_y)
                && (ad - bd).abs() > 0.5
            {
                return Err(fail("wheel-leaked-to-doc", format!("document scrolled from {bd:.1} to {ad:.1} while wheeling over note card")));
            }
            if snap.scroll_max_y > 10.0
                && let (Some(bn), Some(an)) = (snap.wheel_before_note_y, snap.wheel_after_note_y)
                && bn < snap.scroll_max_y - 5.0
                && an <= bn + 1.0
            {
                return Err(fail("wheel-did-not-scroll-note", format!("note scroll stayed at {an:.1} (before={bn:.1}, max={:.1})", snap.scroll_max_y)));
            }
        }
        Ok(())
    }
}