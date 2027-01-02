//! Touchscreen one-finger scroll, flick coasting, tap-to-catch, long-press word selection,
//! pinch cancellation, Split View secondary-pane routing, and mid-drag interruption invariants
//! (#1290) driven black-box through the real desktop app on Rune's headless Runtime.
//!
//! `--plant-bug` / `--bug-name touch-drag-selects-instead-of-scrolls` routes one-finger touch
//! drags through the mouse pointer path to reproduce pre-#1291 behavior where dragging a finger
//! on a touchscreen selected text instead of scrolling.

use super::{Desktop, FRAME, finish_tiles, settle, snap};
use crate::common;
use reader_core::Point;
use reader_desktop::app::App;
use reader_desktop::arrange;
use reader_desktop::edit;
use reader_desktop::edit::markup::Tool;
use reader_desktop::own_menu;
use reader_desktop::rune::{Runtime, TouchPhase};
use reader_desktop::split;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-touch-scroll";
const BUG_SELECTS: &str = "touch-drag-selects-instead-of-scrolls";
/// Upper bound on 60 Hz coast frames from `MAX_COAST_VELOCITY` (8000 pt/s) to 1 pt/s at
/// `SCROLL_DECAY = 2.002`: `ln(8000) / 2.002 * 60 ≈ 269` frames, plus margin.
const MAX_COAST_FRAMES: u32 = 360;
const PDF_A: &str = "touch_doc.pdf";
const PDF_B: &str = "touch_doc_b.pdf";
const EPUB_RO: &str = "touch_book.epub";

type Rt = Runtime<App>;

pub(super) struct TouchScroll;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum TapKind {
    ClearSelection,
    FollowLink,
    PickGridPage,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    /// One-finger drag scrolls 1:1 and preserves existing selection (or leaves selection empty).
    DragScroll { down: bool, dist: u8, keep_selection: bool },
    /// Slow positioning drag below `TOUCH_MIN_FLING_VEL` (250 pt/s) stops cleanly on lift.
    SlowReleaseNoCoast { down: bool },
    /// Fast one-finger flick coasts monotonically and stops in `<= MAX_COAST_FRAMES` (unless Reduce Motion).
    Flick { down: bool, step: u8 },
    /// Tap with `<= 8 pt` jitter still acts as a tap (clears selection, follows link, or picks grid page).
    TapJitter { kind: TapKind },
    /// Tap during active coast catches and halts motion without clearing selection or clicking links.
    TapToCatch { with_selection: bool, on_link: bool },
    /// Long-press on word selects, drag extends by words, lift opens selection menu (EPUB hides Highlight).
    LongPressText { on_epub: bool },
    /// Long-press off text opens page context menu without selecting text.
    LongPressOffText,
    /// Highlight tool keeps one-finger drag marking text instead of scrolling.
    HighlightToolDrag,
    /// Landing a second finger to pinch cancels active scroll with no post-lift fling.
    SecondFingerPinchCancels,
    /// Split View secondary pane (`side: Some(1)`) supports one-finger scroll and long-press selection.
    SplitSecondaryPane,
    /// Mid-drag tab switch or window blur clears touch scroll without scrolling the new tab.
    InterruptMidDrag { blur: bool },
    /// Toggle system Reduce Motion.
    ReduceMotion { on: bool },
}

#[derive(Default)]
struct Track {
    reduced: bool,
}

pub(super) struct Harness {
    app: Desktop,
    track: Arc<Mutex<Track>>,
}

// ---- Self-contained fixtures ----

struct Pdf {
    objs: Vec<Vec<u8>>,
}

impl Pdf {
    fn new() -> Self {
        Self { objs: Vec::new() }
    }
    fn str(&mut self, at: usize, body: impl AsRef<[u8]>) {
        if self.objs.len() < at {
            self.objs.resize(at, b"null".to_vec());
        }
        self.objs[at - 1] = body.as_ref().to_vec();
    }
    fn finish(self) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::with_capacity(self.objs.len());
        for (i, body) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", self.objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", self.objs.len() + 1).as_bytes());
        out
    }
}

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// 5 tall pages (600x800) with clear multi-word lines in the upper half, an internal `/GoTo` link
/// to page 4 (index 3) in the middle of page 0, and blank margin in the lower half.
fn build_touch_pdf(tag: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R] /Count 5 >>");
    for i in 0..5 {
        let annots = if i == 0 { " /Annots [14 0 R]" } else { "" };
        p.str(
            3 + i,
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 13 0 R >> >> /Contents {} 0 R{annots} >>", 8 + i),
        );
        let body = format!(
            "0.98 0.98 0.99 rg 0 0 600 800 re f\n\
             0.1 0.1 0.15 rg\n\
             BT /F1 20 Tf 60 700 Td ({tag} alpha beta gamma delta page {}) Tj ET\n\
             BT /F1 20 Tf 60 650 Td (Second line holding clear distinct words here) Tj ET\n\
             BT /F1 20 Tf 60 600 Td (Third sentence for touchscreen scroll and selection) Tj ET\n",
            i + 1
        );
        p.str(8 + i, stream(&body));
    }
    p.str(13, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    // Internal /GoTo link on page 0 -> page 4 (0-based index 3, obj 6 0 R), PDF y in [360, 420].
    p.str(14, "<< /Type /Annot /Subtype /Link /Rect [80 360 360 420] /Border [0 0 0] /Dest [6 0 R /Fit] >>");
    p.finish()
}

fn build_touch_epub() -> Result<Vec<u8>, String> {
    let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="pub-id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="pub-id">urn:uuid:12901290-1290-4290-8290-129012901290</dc:identifier>
    <dc:title>Touch Scroll EPUB</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
    let ch1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<head><title>Chapter One</title></head>
<body>
  <p>Harbor lantern compass anchor voyage meridian horizon.</p>
  <p>Additional paragraph content ensuring the chapter has readable lines across the page.</p>
</body>
</html>"#;
    let entries = vec![
        ("mimetype".to_string(), b"application/epub+zip".to_vec()),
        ("META-INF/container.xml".to_string(), container.as_bytes().to_vec()),
        ("OEBPS/content.opf".to_string(), opf.as_bytes().to_vec()),
        ("OEBPS/ch1.xhtml".to_string(), ch1.as_bytes().to_vec()),
    ];
    reader_export::images::bundle_zip(&entries).map_err(|e| format!("bundle epub: {e}"))
}

fn write_touch_fixtures(dir: &Path) -> Result<(), Failure> {
    std::fs::write(dir.join(PDF_A), build_touch_pdf("Primary")).map_err(|e| Failure::assert(HOST, format!("write {PDF_A}: {e}")))?;
    std::fs::write(dir.join(PDF_B), build_touch_pdf("Secondary")).map_err(|e| Failure::assert(HOST, format!("write {PDF_B}: {e}")))?;
    let epub = build_touch_epub().map_err(|e| Failure::assert(HOST, e))?;
    std::fs::write(dir.join(EPUB_RO), epub).map_err(|e| Failure::assert(HOST, format!("write {EPUB_RO}: {e}")))?;
    Ok(())
}

// ---- Runtime helpers ----

fn y(rt: &Rt) -> f32 {
    rt.state.tab().map_or(0.0, |t| t.view.scroll[1])
}

fn coasting(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.view.coasting())
}

fn bottom(rt: &Rt) -> f32 {
    rt.state.tab().map_or(0.0, |t| (t.view.layout.height - rt.state.viewport[1]).max(0.0))
}

fn selected_text(rt: &Rt) -> String {
    let Some(t) = rt.state.tab() else { return String::new() };
    let (Some(doc), Some(sel)) = (t.doc.as_ref(), t.view.selection) else { return String::new() };
    doc.selection_text(&sel).unwrap_or_default()
}

fn pane_rect(rt: &Rt, side: Option<usize>) -> Result<[f32; 4], String> {
    let key = match side {
        Some(i) => format!("viewport-{i}"),
        None => "viewport".to_string(),
    };
    rt.presented(&key).map(|p| p.0).ok_or_else(|| format!("no presented element {key:?}"))
}

fn pane_center(rt: &Rt, side: Option<usize>) -> Result<(f32, f32), String> {
    let r = pane_rect(rt, side)?;
    Ok((r[0] + r[2] * 0.5, r[1] + r[3] * 0.5))
}

/// Convert a page-space point on `page` in the active tab (or split `other_view` when
/// `secondary` is true) into window coordinates inside `side`'s viewport.
fn page_to_window(rt: &Rt, side: Option<usize>, secondary: bool, page: usize, pt: Point) -> Result<(f32, f32), String> {
    let r = pane_rect(rt, side)?;
    let v = if secondary {
        &split::other_view(&rt.state).ok_or("no other split view")?.1
    } else {
        &rt.state.tab().ok_or("no tab")?.view
    };
    if v.layout.is_empty() {
        return Err("empty layout".into());
    }
    let at = v.layout.to_view(page, pt);
    let lx = at.x - v.scroll[0];
    let ly = at.y - v.scroll[1];
    if lx < 4.0 || lx > r[2] - 4.0 || ly < 4.0 || ly > r[3] - 4.0 {
        return Err(format!("page point ({lx:.1}, {ly:.1}) outside pane {:?} size {}x{}", side, r[2], r[3]));
    }
    Ok((r[0] + lx, r[1] + ly))
}

/// Window coordinates of two characters on the first readable line of `page` (start of first word,
/// and near the end of the same line) for selection / long-press tests.
fn line_word_points(rt: &Rt, side: Option<usize>, secondary: bool, page: usize) -> Result<[(f32, f32); 2], String> {
    let tab = if secondary {
        split::other_view(&rt.state).ok_or("no other split view")?.0
    } else {
        rt.state.tab().ok_or("no tab")?
    };
    let doc = tab.doc.as_ref().ok_or("no document")?;
    let tp = doc.text_page(page).map_err(|e| format!("text_page({page}): {e}"))?;
    let line = tp
        .lines
        .iter()
        .find(|l| l.chars.len() >= 10)
        .ok_or_else(|| format!("no readable text line on page {page}"))?;
    let mut pts = Vec::with_capacity(2);
    for idx in [line.chars.start + 1, line.chars.end.saturating_sub(2)] {
        let c = tp.chars[idx].quad.bbox();
        let pt = Point::new((c.x0 + c.x1) * 0.5, (c.y0 + c.y1) * 0.5);
        pts.push(page_to_window(rt, side, secondary, page, pt)?);
    }
    Ok([pts[0], pts[1]])
}

/// Window coordinates of page 0's `/GoTo` link center on `touch_doc.pdf`.
fn link_window_point(rt: &Rt) -> Result<(f32, f32), String> {
    let tab = rt.state.tab().ok_or("no tab")?;
    let doc = tab.doc.as_ref().ok_or("no document")?;
    let link = doc
        .links(0)
        .into_iter()
        .find(|l| matches!(l.target, reader_core::LinkTarget::Page { .. }))
        .ok_or("page 0 missing /GoTo link")?;
    let cx = (link.rect[0] + link.rect[2]) * 0.5;
    let cy = (link.rect[1] + link.rect[3]) * 0.5;
    page_to_window(rt, None, false, 0, Point::new(cx, cy))
}

fn ensure_pdf_a(rt: &mut Rt) {
    own_menu::close(&mut rt.state);
    if arrange::grid(&rt.state) {
        arrange::leave_grid(&mut rt.state);
    }
    if split::shown(&rt.state) {
        split::separate(&mut rt.state);
    }
    rt.state.edit.mk.tool = Tool::Select;
    if rt.state.active != 0 {
        rt.state.activate(0);
    }
    if let Some(tab) = rt.state.tab_mut() {
        tab.view.stop_scroll_motion();
    }
    if rt.state.tab().is_some_and(|t| (t.view.layout.zoom - 1.0).abs() > 0.05) {
        rt.state.set_zoom(1.0, None);
    }
    rt.invalidate();
    settle(rt);
}

fn scroll_to_y(rt: &mut Rt, target_y: f32) {
    let vp = rt.state.viewport;
    let scale = rt.state.scale;
    if let Some(tab) = rt.state.tab_mut() {
        tab.view.stop_scroll_motion();
        tab.view.scroll = [0.0, target_y];
        tab.view.apply_scroll(vp, scale);
    }
    rt.invalidate();
    settle(rt);
}

fn mouse_select_page0_line(rt: &mut Rt) -> Result<String, String> {
    scroll_to_y(rt, 0.0);
    let [(x1, y1), (x2, y2)] = line_word_points(rt, None, false, 0)?;
    rt.pointer_move(x1, y1);
    rt.pointer_down(x1, y1);
    rt.frame(FRAME);
    rt.pointer_move(x2, y2);
    rt.frame(FRAME);
    rt.pointer_up(x2, y2);
    rt.frame(FRAME);
    let txt = selected_text(rt);
    if txt.is_empty() {
        return Err("mouse selection on page 0 produced empty text".into());
    }
    Ok(txt)
}

fn touch(rt: &mut Rt, id: u64, phase: TouchPhase, x: f32, y: f32) {
    let t = rt.clock();
    rt.touch(id, phase, x, y, t);
    rt.frame(FRAME);
}

/// Drive a coast to rest and check monotonicity, bounds, and frame budget.
fn drain_coast(rt: &mut Rt, down: bool) -> Result<(u32, f32), String> {
    let start = y(rt);
    let mut prev = start;
    let mut frames = 0_u32;
    while coasting(rt) {
        rt.frame(FRAME);
        frames += 1;
        let now = y(rt);
        let delta = now - prev;
        if down && delta < -0.5 {
            return Err(format!("downward touch coast reversed from {prev} to {now}"));
        }
        if !down && delta > 0.5 {
            return Err(format!("upward touch coast reversed from {prev} to {now}"));
        }
        let max = bottom(rt);
        if now < -0.5 || now > max + 0.5 {
            return Err(format!("touch coast overshot [0, {max}] to {now}"));
        }
        if frames > MAX_COAST_FRAMES {
            return Err(format!("touch coast did not stop within {MAX_COAST_FRAMES} frames (at {now})"));
        }
        prev = now;
    }
    Ok((frames, prev - start))
}

fn apply(rt: &mut Rt, track: &mut Track, action: Action, bug: Option<&str>) -> Result<(), String> {
    match action {
        Action::DragScroll { down, dist, keep_selection } => {
            ensure_pdf_a(rt);
            if keep_selection {
                mouse_select_page0_line(rt)?;
            } else if let Some(t) = rt.state.tab_mut() {
                t.view.selection = None;
            }
            let max = bottom(rt);
            let start_y = if down { 0.0 } else { (max * 0.5).max(300.0).min(max) };
            scroll_to_y(rt, start_y);
            let before_sel = rt.state.tab().and_then(|t| t.view.selection);
            let before_y = y(rt);
            // Start drag directly over text on page 0 when at top, or over pane center otherwise.
            let (sx, sy) = if down {
                line_word_points(rt, None, false, 0)?[0]
            } else {
                pane_center(rt, None)?
            };
            let d = f32::from(dist).max(30.0);
            let finger_dy = if down { -d } else { d };
            if bug == Some(BUG_SELECTS) {
                // Pre-#1291 fault: one-finger touch drag routed like mouse selection instead of scroll.
                rt.pointer_move(sx, sy);
                rt.pointer_down(sx, sy);
                rt.frame(FRAME);
                for i in 1..=10 {
                    let frac = i as f32 / 10.0;
                    rt.pointer_move(sx + 60.0 * frac, sy + finger_dy * frac);
                    rt.frame(FRAME);
                }
                rt.pointer_up(sx + 60.0, sy + finger_dy);
                rt.frame(FRAME);
            } else {
                touch(rt, 1, TouchPhase::Started, sx, sy);
                for i in 1..=10 {
                    let frac = i as f32 / 10.0;
                    touch(rt, 1, TouchPhase::Moved, sx, sy + finger_dy * frac);
                }
                // Hold finger still (> 0.25s) before lift so velocity settles to 0 (no coast).
                for _ in 0..18 {
                    rt.frame(FRAME);
                }
                touch(rt, 1, TouchPhase::Ended, sx, sy + finger_dy);
            }
            let after_y = y(rt);
            let expected = (before_y - finger_dy).clamp(0.0, bottom(rt));
            if (after_y - expected).abs() > 2.0 {
                return Err(format!("1-finger drag by {finger_dy} from {before_y} expected scroll ~{expected}, got {after_y}"));
            }
            let after_sel = rt.state.tab().and_then(|t| t.view.selection);
            if after_sel != before_sel {
                return Err(format!("1-finger scroll changed selection from {before_sel:?} to {after_sel:?}"));
            }
            if coasting(rt) {
                return Err("1-finger drag that rested before lift unexpectedly coasted".into());
            }
        }
        Action::SlowReleaseNoCoast { down } => {
            ensure_pdf_a(rt);
            let max = bottom(rt);
            scroll_to_y(rt, if down { 100.0 } else { (max - 100.0).max(200.0) });
            let before_y = y(rt);
            let (sx, sy) = pane_center(rt, None)?;
            // 2.0 pt / (1/60 s) = 120 pt/s: above touchpad MIN_COAST_VELOCITY (40) but below
            // TOUCH_MIN_FLING_VEL (250), so slow positioning drags must stop dead on lift.
            let step = if down { -2.0_f32 } else { 2.0_f32 };
            touch(rt, 1, TouchPhase::Started, sx, sy);
            for i in 1..=14 {
                touch(rt, 1, TouchPhase::Moved, sx, sy + step * i as f32);
            }
            touch(rt, 1, TouchPhase::Ended, sx, sy + step * 14.0);
            let expected = (before_y - step * 14.0).clamp(0.0, bottom(rt));
            if (y(rt) - expected).abs() > 2.0 {
                return Err(format!("slow drag expected scroll ~{expected}, got {}", y(rt)));
            }
            if coasting(rt) {
                return Err("slow positioning drag (~120 pt/s < 250 pt/s) should not launch coast".into());
            }
        }
        Action::Flick { down, step } => {
            ensure_pdf_a(rt);
            let max = bottom(rt);
            scroll_to_y(rt, if down { 0.0 } else { max.min(1800.0) });
            let (sx, sy) = pane_center(rt, None)?;
            let s = f32::from(step).max(14.0);
            let dy = if down { -s } else { s };
            touch(rt, 1, TouchPhase::Started, sx, sy);
            for i in 1..=8 {
                touch(rt, 1, TouchPhase::Moved, sx, sy + dy * i as f32);
            }
            touch(rt, 1, TouchPhase::Ended, sx, sy + dy * 8.0);
            if track.reduced {
                if coasting(rt) {
                    return Err("fast flick started coasting under Reduce Motion".into());
                }
                let at = y(rt);
                rt.frame(FRAME);
                if (y(rt) - at).abs() > 0.5 {
                    return Err(format!("view drifted under Reduce Motion from {at} to {}", y(rt)));
                }
            } else {
                if !coasting(rt) {
                    return Err(format!("fast flick (step={s}, down={down}) did not start coasting"));
                }
                let (frames, travel) = drain_coast(rt, down)?;
                if frames == 0 || travel.abs() < 20.0 {
                    return Err(format!("fast flick coasted too little: frames={frames}, travel={travel}"));
                }
            }
        }
        Action::TapJitter { kind } => {
            ensure_pdf_a(rt);
            match kind {
                TapKind::ClearSelection => {
                    mouse_select_page0_line(rt)?;
                    let before_y = y(rt);
                    let (sx, sy) = pane_center(rt, None)?;
                    // 5.0 pt total jitter <= TOUCH_SLOP (8.0 pt): still a tap.
                    touch(rt, 1, TouchPhase::Started, sx, sy);
                    touch(rt, 1, TouchPhase::Moved, sx + 4.0, sy + 3.0);
                    touch(rt, 1, TouchPhase::Ended, sx + 4.0, sy + 3.0);
                    if rt.state.tab().and_then(|t| t.view.selection).is_some() {
                        return Err("tap with <= 8 pt jitter did not clear existing selection".into());
                    }
                    if (y(rt) - before_y).abs() > 0.5 {
                        return Err(format!("tap jitter scrolled from {before_y} to {}", y(rt)));
                    }
                }
                TapKind::FollowLink => {
                    scroll_to_y(rt, 0.0);
                    let (lx, ly) = link_window_point(rt)?;
                    touch(rt, 1, TouchPhase::Started, lx, ly);
                    touch(rt, 1, TouchPhase::Moved, lx + 3.0, ly - 4.0);
                    touch(rt, 1, TouchPhase::Ended, lx + 3.0, ly - 4.0);
                    settle(rt);
                    let cur = rt.state.tab().map(|t| t.view.current_page(rt.state.viewport));
                    if cur != Some(3) {
                        return Err(format!("tap jitter on page 0 /GoTo link expected page 3, got {cur:?}"));
                    }
                }
                TapKind::PickGridPage => {
                    scroll_to_y(rt, 0.0);
                    arrange::toggle_grid(&mut rt.state);
                    settle(rt);
                    if !arrange::grid(&rt.state) {
                        return Err("failed to enter grid mode".into());
                    }
                    if let Some(t) = rt.state.tab_mut() {
                        t.edit.selected.clear();
                    }
                    let (px, py) = page_to_window(rt, None, false, 1, Point::new(300.0, 400.0))?;
                    touch(rt, 1, TouchPhase::Started, px, py);
                    if rt.state.tab().is_some_and(|t| t.edit.selected.contains(&1)) {
                        arrange::leave_grid(&mut rt.state);
                        return Err("grid page was picked on touch down instead of tap lift".into());
                    }
                    touch(rt, 1, TouchPhase::Moved, px + 3.0, py + 3.0);
                    touch(rt, 1, TouchPhase::Ended, px + 3.0, py + 3.0);
                    let picked = rt.state.tab().is_some_and(|t| t.edit.selected.contains(&1));
                    arrange::leave_grid(&mut rt.state);
                    settle(rt);
                    if !picked {
                        return Err("tap with <= 8 pt jitter did not pick grid page on lift".into());
                    }
                }
            }
            // Advance past the double-tap window after an intentional tap so an unrelated
            // subsequent action touching the same point is not fused into a double-tap.
            rt.frame(0.6);
        }
        Action::TapToCatch { with_selection, on_link } => {
            ensure_pdf_a(rt);
            // Tap-to-catch requires active coasting; temporarily enable motion if reduced.
            let was_reduced = track.reduced;
            if was_reduced {
                rt.set_system_reduced_motion(false);
                rt.invalidate();
                rt.frame(FRAME);
            }
            if with_selection {
                mouse_select_page0_line(rt)?;
            } else if let Some(t) = rt.state.tab_mut() {
                t.view.selection = None;
            }
            scroll_to_y(rt, 0.0);
            let before_sel = rt.state.tab().and_then(|t| t.view.selection);
            let (sx, sy) = pane_center(rt, None)?;
            // Moderate flick downward so page 0's link stays inside viewport during early coast.
            touch(rt, 1, TouchPhase::Started, sx, sy);
            for i in 1..=6 {
                touch(rt, 1, TouchPhase::Moved, sx, sy - 16.0 * i as f32);
            }
            touch(rt, 1, TouchPhase::Ended, sx, sy - 96.0);
            if !coasting(rt) {
                if was_reduced {
                    rt.set_system_reduced_motion(true);
                    rt.invalidate();
                    rt.frame(FRAME);
                }
                return Err("flick before tap-to-catch did not start coasting".into());
            }
            // Step one coast frame so coast is actively moving, then catch with a tap.
            rt.frame(FRAME);
            let (cx, cy) = if on_link { link_window_point(rt)? } else { pane_center(rt, None)? };
            touch(rt, 1, TouchPhase::Started, cx, cy);
            touch(rt, 1, TouchPhase::Moved, cx + 2.0, cy + 2.0);
            touch(rt, 1, TouchPhase::Ended, cx + 2.0, cy + 2.0);
            let stopped_y = y(rt);
            let still_coasting = coasting(rt);
            rt.frame(FRAME);
            let next_y = y(rt);
            let after_sel = rt.state.tab().and_then(|t| t.view.selection);
            let cur_page = rt.state.tab().map(|t| t.view.current_page(rt.state.viewport));
            if was_reduced {
                rt.set_system_reduced_motion(true);
                rt.invalidate();
                rt.frame(FRAME);
            }
            if still_coasting || (next_y - stopped_y).abs() > 0.5 {
                return Err(format!("tap-to-catch did not halt coast: coasting={still_coasting}, y={stopped_y}->{next_y}"));
            }
            if with_selection && after_sel != before_sel {
                return Err(format!("tap-to-catch cleared selection from {before_sel:?} to {after_sel:?}"));
            }
            if on_link && cur_page != Some(0) {
                return Err(format!("tap-to-catch accidentally followed link to page {cur_page:?}"));
            }
        }
        Action::LongPressText { on_epub } => {
            ensure_pdf_a(rt);
            if on_epub {
                rt.state.activate(2);
                settle(rt);
            }
            scroll_to_y(rt, 0.0);
            let before_y = y(rt);
            let [(x1, y1), (x2, y2)] = line_word_points(rt, None, false, 0)?;
            touch(rt, 1, TouchPhase::Started, x1, y1);
            // Hold still > 0.5 s (LONG_PRESS) at 60 Hz.
            for _ in 0..40 {
                rt.frame(FRAME);
            }
            let word = selected_text(rt);
            if word.is_empty() || word.contains(char::is_whitespace) {
                touch(rt, 1, TouchPhase::Ended, x1, y1);
                own_menu::close(&mut rt.state);
                return Err(format!("long-press on text (on_epub={on_epub}) expected single word, got {word:?}"));
            }
            touch(rt, 1, TouchPhase::Moved, x2, y2);
            let extended = selected_text(rt);
            touch(rt, 1, TouchPhase::Ended, x2, y2);
            let has_menu = rt.state.own_menu.is_some();
            let has_copy = rt.state.own_menu.as_ref().is_some_and(|m| m.has_item("copy"));
            let has_highlight = rt.state.own_menu.as_ref().is_some_and(|m| m.has_item("highlight"));
            let moved = (y(rt) - before_y).abs();
            own_menu::close(&mut rt.state);
            if on_epub {
                rt.state.activate(0);
                settle(rt);
            }
            if extended.len() <= word.len() {
                return Err(format!("long-press drag did not extend selection (on_epub={on_epub}): {word:?} -> {extended:?}"));
            }
            if !has_menu || !has_copy {
                return Err(format!("long-press lift did not open selection menu with Copy (on_epub={on_epub}, menu={has_menu}, copy={has_copy})"));
            }
            if on_epub && has_highlight {
                return Err("read-only EPUB long-press selection menu must hide Highlight".into());
            }
            if !on_epub && !has_highlight {
                return Err("PDF long-press selection menu must include Highlight".into());
            }
            if moved > 0.5 {
                return Err(format!("long-press word selection unexpectedly scrolled by {moved}"));
            }
        }
        Action::LongPressOffText => {
            ensure_pdf_a(rt);
            scroll_to_y(rt, 0.0);
            if let Some(t) = rt.state.tab_mut() {
                t.view.selection = None;
            }
            // Blank lower-half margin of page 0 in top-down page points (text is at y <= 220, link at y in 380..440).
            let (bx, by) = page_to_window(rt, None, false, 0, Point::new(300.0, 620.0))?;
            touch(rt, 1, TouchPhase::Started, bx, by);
            for _ in 0..40 {
                rt.frame(FRAME);
            }
            let menu_on_hold = rt.state.own_menu.is_some();
            let sel_on_hold = rt.state.tab().and_then(|t| t.view.selection);
            touch(rt, 1, TouchPhase::Ended, bx, by);
            let menu_after_lift = rt.state.own_menu.is_some();
            own_menu::close(&mut rt.state);
            if !menu_on_hold || !menu_after_lift || sel_on_hold.is_some() {
                return Err(format!("long-press off text expected context menu without selection (hold={menu_on_hold}, lift={menu_after_lift}, sel={sel_on_hold:?})"));
            }
        }
        Action::HighlightToolDrag => {
            ensure_pdf_a(rt);
            scroll_to_y(rt, 0.0);
            let before_y = y(rt);
            let annots_before = rt.state.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.annots(0).len());
            rt.state.edit.mk.tool = Tool::Highlight;
            let [(x1, y1), (x2, y2)] = line_word_points(rt, None, false, 0)?;
            touch(rt, 1, TouchPhase::Started, x1, y1);
            touch(rt, 1, TouchPhase::Moved, x2, y2);
            let mid_sel = selected_text(rt);
            touch(rt, 1, TouchPhase::Ended, x2, y2);
            settle(rt);
            let after_y = y(rt);
            let annots_after = rt.state.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.annots(0).len());
            if annots_after > annots_before {
                edit::undo(&mut rt.state);
                settle(rt);
            }
            rt.state.edit.mk.tool = Tool::Select;
            if (after_y - before_y).abs() > 0.5 {
                return Err(format!("Highlight tool 1-finger drag scrolled from {before_y} to {after_y}"));
            }
            if mid_sel.is_empty() || annots_after <= annots_before {
                return Err(format!("Highlight tool 1-finger drag failed to mark text (mid_sel={mid_sel:?}, annots {annots_before}->{annots_after})"));
            }
        }
        Action::SecondFingerPinchCancels => {
            ensure_pdf_a(rt);
            scroll_to_y(rt, 200.0);
            let (cx, cy) = pane_center(rt, None)?;
            let before_y = y(rt);
            // Begin single-finger scroll past TOUCH_SLOP (8 pt).
            touch(rt, 1, TouchPhase::Started, cx, cy);
            for i in 1..=4 {
                touch(rt, 1, TouchPhase::Moved, cx, cy - 12.0 * i as f32);
            }
            let scrolled_y = y(rt);
            if scrolled_y <= before_y + 10.0 {
                touch(rt, 1, TouchPhase::Ended, cx, cy - 48.0);
                return Err(format!("initial 1-finger scroll before pinch did not move ({before_y} -> {scrolled_y})"));
            }
            // Second finger lands and spreads outward -> pinch cancels scroll without fling.
            let y1 = cy - 48.0;
            let y2 = cy + 32.0;
            touch(rt, 2, TouchPhase::Started, cx, y2);
            for i in 1..=4 {
                let d = 12.0 * i as f32;
                touch(rt, 1, TouchPhase::Moved, cx, y1 - d);
                touch(rt, 2, TouchPhase::Moved, cx, y2 + d);
            }
            touch(rt, 2, TouchPhase::Ended, cx, y2 + 48.0);
            touch(rt, 1, TouchPhase::Ended, cx, y1 - 48.0);
            let coast_after = coasting(rt);
            let post_pinch_y = y(rt);
            rt.frame(FRAME);
            let drifted = (y(rt) - post_pinch_y).abs() > 0.5;
            // Reset zoom to 100% cleanly for subsequent steps.
            rt.state.set_zoom(1.0, None);
            rt.invalidate();
            settle(rt);
            if coast_after || drifted {
                return Err(format!("second-finger pinch left active scroll coasting (coasting={coast_after}, drifted={drifted})"));
            }
        }
        Action::SplitSecondaryPane => {
            ensure_pdf_a(rt);
            scroll_to_y(rt, 0.0);
            split::toggle(&mut rt.state);
            split::pick_this(&mut rt.state);
            if split::synced(&rt.state) {
                split::toggle_sync(&mut rt.state);
            }
            split::focus(&mut rt.state, 0);
            settle(rt);
            if !split::two(&rt.state) {
                split::separate(&mut rt.state);
                return Err("Split View did not open two panes".into());
            }
            let p0_before = y(rt);
            let p1_before = split::other_view(&rt.state).ok_or("no pane 1")?.1.scroll[1];
            let (sx, sy) = pane_center(rt, Some(1))?;
            // 1-finger drag on secondary pane (side: Some(1)).
            touch(rt, 1, TouchPhase::Started, sx, sy);
            for i in 1..=8 {
                touch(rt, 1, TouchPhase::Moved, sx, sy - 10.0 * i as f32);
            }
            for _ in 0..18 {
                rt.frame(FRAME);
            }
            touch(rt, 1, TouchPhase::Ended, sx, sy - 80.0);
            let focused_after_drag = rt.state.split.as_ref().map(|sp| sp.focus);
            let p1_after = y(rt);
            let p0_after = split::other_view(&rt.state).ok_or("no pane 0")?.1.scroll[1];
            if focused_after_drag != Some(1) {
                split::separate(&mut rt.state);
                return Err(format!("dragging secondary pane did not focus side 1: {focused_after_drag:?}"));
            }
            if (p1_after - p1_before - 80.0).abs() > 2.0 {
                split::separate(&mut rt.state);
                return Err(format!("secondary pane scroll expected ~{}, got {p1_after}", p1_before + 80.0));
            }
            if (p0_after - p0_before).abs() > 0.5 {
                split::separate(&mut rt.state);
                return Err(format!("unsynced primary pane moved from {p0_before} to {p0_after} during secondary drag"));
            }
            // Reset pane 1 to top and refocus pane 0, then long-press on text in secondary pane 1.
            scroll_to_y(rt, 0.0);
            split::focus(&mut rt.state, 0);
            settle(rt);
            let [(w1x, w1y), (w2x, w2y)] = line_word_points(rt, Some(1), true, 0)?;
            touch(rt, 1, TouchPhase::Started, w1x, w1y);
            for _ in 0..40 {
                rt.frame(FRAME);
            }
            let focused_after_hold = rt.state.split.as_ref().map(|sp| sp.focus);
            let word = selected_text(rt);
            touch(rt, 1, TouchPhase::Moved, w2x, w2y);
            let extended = selected_text(rt);
            touch(rt, 1, TouchPhase::Ended, w2x, w2y);
            let menu_open = rt.state.own_menu.as_ref().is_some_and(|m| m.has_item("copy"));
            own_menu::close(&mut rt.state);
            split::separate(&mut rt.state);
            settle(rt);
            if focused_after_hold != Some(1) || word.is_empty() || extended.len() <= word.len() || !menu_open {
                return Err(format!(
                    "secondary pane hold failed (focus={focused_after_hold:?}, word={word:?}, extended={extended:?}, menu={menu_open})"
                ));
            }
        }
        Action::InterruptMidDrag { blur } => {
            ensure_pdf_a(rt);
            scroll_to_y(rt, 100.0);
            let (sx, sy) = pane_center(rt, None)?;
            // Start dragging Tab 0 past TOUCH_SLOP so Tab 0 is actively scrolling.
            touch(rt, 1, TouchPhase::Started, sx, sy);
            for i in 1..=3 {
                touch(rt, 1, TouchPhase::Moved, sx, sy - 10.0 * i as f32);
            }
            if blur {
                let before_sel = rt.state.tab().and_then(|t| t.view.selection);
                rt.window_focus(false);
                rt.frame(FRAME);
                let after_blur_y = y(rt);
                // Subsequent moves and lift while blurred must not scroll, coast, or mutate selection.
                touch(rt, 1, TouchPhase::Moved, sx, sy - 90.0);
                touch(rt, 1, TouchPhase::Ended, sx, sy - 90.0);
                let final_y = y(rt);
                let coast_after_blur = coasting(rt);
                let sel = rt.state.tab().and_then(|t| t.view.selection);
                rt.window_focus(true);
                rt.frame(FRAME);
                if (final_y - after_blur_y).abs() > 0.5 || coast_after_blur || sel != before_sel {
                    return Err(format!(
                        "post-blur touch leaked into scroll/selection: y={after_blur_y}->{final_y}, coast={coast_after_blur}, sel={before_sel:?}->{sel:?}"
                    ));
                }
            } else {
                // Switch to Tab 1 mid-drag and keep moving/lifting the same finger.
                rt.state.activate(1);
                settle(rt);
                let tab1_before_y = y(rt);
                let tab1_before_sel = rt.state.tab().and_then(|t| t.view.selection);
                touch(rt, 1, TouchPhase::Moved, sx, sy - 70.0);
                touch(rt, 1, TouchPhase::Moved, sx, sy - 110.0);
                touch(rt, 1, TouchPhase::Ended, sx, sy - 110.0);
                let tab1_after_y = y(rt);
                let tab1_after_sel = rt.state.tab().and_then(|t| t.view.selection);
                let tab1_coasting = coasting(rt);
                rt.state.activate(0);
                settle(rt);
                if (tab1_after_y - tab1_before_y).abs() > 0.5 || tab1_coasting {
                    return Err(format!("tab switch mid-drag scrolled new tab from {tab1_before_y} to {tab1_after_y} (coasting={tab1_coasting})"));
                }
                if tab1_after_sel != tab1_before_sel {
                    return Err(format!("tab switch mid-drag mutated new tab selection: {tab1_before_sel:?} -> {tab1_after_sel:?}"));
                }
            }
        }
        Action::ReduceMotion { on } => {
            if on && !track.reduced {
                // Start an active flick coast first so enabling Reduce Motion is verified to halt
                // in-flight touch momentum before advancing another pixel.
                ensure_pdf_a(rt);
                scroll_to_y(rt, 0.0);
                let (sx, sy) = pane_center(rt, None)?;
                touch(rt, 1, TouchPhase::Started, sx, sy);
                for i in 1..=6 {
                    touch(rt, 1, TouchPhase::Moved, sx, sy - 20.0 * i as f32);
                }
                touch(rt, 1, TouchPhase::Ended, sx, sy - 120.0);
                if !coasting(rt) {
                    return Err("flick before Reduce Motion toggle did not start coasting".into());
                }
            }
            rt.set_system_reduced_motion(on);
            rt.invalidate();
            rt.frame(FRAME);
            if rt.state.reduced_motion.get() != on {
                return Err(format!("app did not observe Reduce Motion = {on}"));
            }
            track.reduced = on;
            if on {
                let at = y(rt);
                rt.frame(FRAME);
                if coasting(rt) || (y(rt) - at).abs() > 0.5 {
                    return Err(format!("coast continued under Reduce Motion ({at} -> {})", y(rt)));
                }
            }
        }
    }
    Ok(())
}

impl Host for TouchScroll {
    type App = Harness;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Harness, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        write_touch_fixtures(&dir)?;
        let app = Desktop::start(dir.clone())?;
        app.run(move |rt| {
            for file in [PDF_A, PDF_B, EPUB_RO] {
                rt.state.open_path(dir.join(file));
                settle(rt);
                finish_tiles(&mut rt.state)?;
                settle(rt);
            }
            rt.state.activate(0);
            settle(rt);
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(Harness { app, track: Arc::default() })
    }

    fn act(&self, app: &mut Harness, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let track = app.track.clone();
        app.app
            .run(move |rt| {
                let mut t = track.lock().map_err(|_| "track poisoned".to_string())?;
                apply(rt, &mut t, action, bug.as_deref())?;
                Ok(snap(rt))
            })
            .map(drop)
            .map_err(|e| Failure::assert(HOST, e))
    }
}

impl Test for TouchScroll {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Touchscreen one-finger scroll, flick coasting, Reduce Motion, tap jitter, tap-to-catch, long-press word selection (PDF and read-only EPUB), Highlight tool, two-finger pinch cancel, Split View secondary pane, and mid-drag tab/blur interruption"
                    .into(),
            ),
            max_steps: Some(16),
            bug: Some(BUG_SELECTS.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, TouchScroll)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, _: &World<'_, usize>) -> Vec<Choice<Action>> {
        use Action::*;
        vec![
            Choice::exact(DragScroll { down: true, dist: 90, keep_selection: false }).weight(6),
            Choice::exact(DragScroll { down: true, dist: 70, keep_selection: true }).weight(5),
            Choice::exact(DragScroll { down: false, dist: 80, keep_selection: false }).weight(4),
            Choice::exact(SlowReleaseNoCoast { down: true }).weight(3),
            Choice::exact(SlowReleaseNoCoast { down: false }).weight(2),
            Choice::exact(Flick { down: true, step: 20 }).weight(5),
            Choice::exact(Flick { down: false, step: 18 }).weight(4),
            Choice::exact(TapJitter { kind: TapKind::ClearSelection }).weight(3),
            Choice::exact(TapJitter { kind: TapKind::FollowLink }).weight(3),
            Choice::exact(TapJitter { kind: TapKind::PickGridPage }).weight(3),
            Choice::exact(TapToCatch { with_selection: true, on_link: false }).weight(4),
            Choice::exact(TapToCatch { with_selection: false, on_link: true }).weight(4),
            Choice::exact(LongPressText { on_epub: false }).weight(4),
            Choice::exact(LongPressText { on_epub: true }).weight(4),
            Choice::exact(LongPressOffText).weight(3),
            Choice::exact(HighlightToolDrag).weight(3),
            Choice::exact(SecondFingerPinchCancels).weight(3),
            Choice::exact(SplitSecondaryPane).weight(3),
            Choice::exact(InterruptMidDrag { blur: true }).weight(3),
            Choice::exact(InterruptMidDrag { blur: false }).weight(3),
            Choice::exact(ReduceMotion { on: true }).weight(2),
            Choice::exact(ReduceMotion { on: false }).weight(2),
        ]
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}