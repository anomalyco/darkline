//! Marking up by hand, through the real app on Rune's headless Runtime: text boxes drawn with
//! the Text box tool (a click grows with its words; a drag across and down is a box of that size
//! whose words get smaller to fit it, its outline following the drag), copied and pasted into the
//! same document or another while the system's clipboard holds their words (and not once
//! something else is copied); a stamp picked from the library and put down with Return, repeated
//! on every page as one edit, and Edit ▸ Stamp… reached from the library and applied with Return,
//! or made a watermark from an image chosen with its file picker (a file that isn't an image
//! first, said under the picker, and OK doing nothing without one), behind the page's content or
//! over it, on every page as one edit;
//! and the pages scrolling while a text selection or a redaction is dragged near or past their
//! edge: still inside, gentle then smoothly faster past it, never past its cap, and still again
//! the frame the pointer comes back or lets go. Text boxes are set in Helvetica, Times or Courier,
//! picked from Add text's ▾ for the boxes to come or from a picked box's menu for it, and keep
//! their font when pasted. Double-clicking a word in an open text box selects that word,
//! right-clicking over it opens the box's typing menu without losing the selection, and dropped
//! text is declined; the box is then cleared and closed without an edit. Undo and Redo also go
//! through the toolbar's buttons, which show only while there's a step to take, and pressed
//! while a box is typed in: Undo keeps the words as one edit and takes it back, Redo keeps them
//! as a new edit (nothing left to redo), never drops them.
//! After every step each document's text boxes, their fonts, stamps and edits are checked against
//! the model, the picked box's font, the toolbar's Undo and Redo, and every box that fits its
//! rectangle against what saving writes, in its font.
//!
//! --plant-bug lets the edge scroll run on after the release, as a repeat that was never stopped
//! would: the checks that pass clean runs must fail. By --bug-name, `toolbar-redo-drops-typing`:
//! Redo pressed while a box is typed in drops the words and redoes; `watermark-image-dialog-cancelled`:
//! the Watermark dialog is closed with Esc once its image is chosen, not OK;
//! `stamp-toolbar-pressed`: picking a stamp from the library's chevron leaves Draw on beside Stamp;
//! `markup-ux-stale-picked-on-close`: closing a duplicate tab leaves `mk.picked` pointing at the
//! shared annotation so Backspace or recolor mutates the surviving tab;
//! `annotation-pill-square-corners`: annotation mode pill buttons keep square corners instead of
//! concentric capsule corners; `text-box-double-click-dropped`: the planted fault advances 1.0 s
//! between the two clicks of a double-click in an open Add-text box, exceeding Rune's 0.5 s
//! multi-click interval, so the presses register as separate single clicks that only move the
//! caret instead of selecting the word.

use super::{FRAME, Pdf, Rt, Snap, primary_mod, settle, stream};
use crate::common;
use reader_desktop::edit::{self, markup::{self, Tool}, redact, text_box};
use reader_desktop::rune::{ClipboardContent, Key, KeyEvent, Mods, PointerButton, Tx, rune_json};
use reader_ops::edit::annots::{self, Shape};
use reader_ops::edit::{FontSpec, StandardFont};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const HOST: &str = "desktop-ui-markup-ux";
const BUG: &str = "edge-scroll-runs-on-after-release";
const BUG_REDO_TYPING: &str = "toolbar-redo-drops-typing";
const BUG_WATERMARK: &str = "watermark-image-dialog-cancelled";
const BUG_STAMP_PRESSED: &str = "stamp-toolbar-pressed";
const BUG_STALE_PICKED: &str = "markup-ux-stale-picked-on-close";
const BUG_PILL_CORNERS: &str = super::invariants::BUG_PILL_CORNERS;
const BUG_DOUBLE_CLICK: &str = "text-box-double-click-dropped";
/// What the Watermark dialog's file picker is answered with, in the trial's folder: an image, and
/// a file named like one that isn't.
const LOGO: &str = "logo.png";
const BROKEN: &str = "broken.png";
/// A saved one-page PDF carrying a single highlight annotation for duplicate-tab-close checks (#870).
const DUP_HL: &str = "dup_hl.pdf";
/// The fonts offered first in a box's Font menu on these pages (their own Helvetica, then the
/// standard Times and Courier): `own-menu-font-<i>`.
const FONTS: [Option<StandardFont>; 3] = [None, Some(StandardFont::TimesRoman), Some(StandardFont::Courier)];
const NAMES: [&str; 2] = ["long.pdf", "short.pdf"];
/// Each fixture's pages and their size in points.
const PAGES: [usize; 2] = [4, 2];
const SIZES: [[f64; 2]; 2] = [[600.0, 800.0], [500.0, 700.0]];
/// What's typed in a box: a few words, or more than fit a small box at its size.
const SHORT: &str = "Paid in full";
const LONG: &str = "Received with thanks, checked against the order and filed for the audit at the end of the quarter, with the copies sent on";
/// Someone else's words, copied in another app.
const FOREIGN: &str = "Someone else's words";
/// Frames a drag is held at the edge.
const HELD: usize = 24;

fn pdf(fixture: usize) -> Vec<u8> {
    let [w, h] = SIZES[fixture];
    let n = PAGES[fixture];
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 4 + i)).collect();
    p.str(2, format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")));
    p.str(3, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    for i in 0..n {
        p.str(4 + i, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>", 4 + n + i));
        // Lines of words down the page, to select across pages.
        let body: String = (0..((h - 60.0) / 28.0) as usize).map(|k| format!("BT /F1 14 Tf 40 {} Td (Page {} line {} of the words here) Tj ET\n", h - 50.0 - k as f64 * 28.0, i + 1, k + 1)).collect();
        p.str(4 + n + i, stream(&body, ""));
    }
    p.finish()
}

/// What the system's clipboard holds: nothing, a text box's words the app wrote, or another
/// app's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) enum Sys {
    #[default]
    Nothing,
    Ours,
    Foreign,
}

/// What's picked on the tab shown.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Picked {
    Nothing,
    Box,
    Stamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Action {
    Switch,
    /// The text box tool: a click (0, a box that grows), a drag across (1, a width), or across
    /// and down (2, a box of that size, its words fitting it); short or long words typed, then Esc.
    TextBox { drag: u8, long: bool },
    /// The latest text box in the document, brought into view and picked with a click.
    PickBox,
    /// ⌘C.
    Copy,
    /// Another app copies words.
    Foreign,
    /// ⌘V, answered with what the system's clipboard holds.
    Paste,
    /// The document's Undo and Redo: the toolbar's button, or the command.
    Undo { button: bool },
    Redo { button: bool },
    /// Add text's ▾, Font, one of `FONTS`: the font of the boxes to come.
    ToolFont { font: u8 },
    /// The picked box's menu, Font, one of `FONTS`.
    Refont { font: u8 },
    /// A box placed with a click and typed in, then the toolbar's Undo (or Redo) pressed while
    /// it's still open.
    TypeThen { redo: bool },
    /// The library open, a standard stamp picked (a click, or the keys), then Return.
    Stamp { keys: bool },
    /// The picked stamp's menu: Repeat on all pages.
    Repeat,
    /// The library's Apply to all pages…, then Return: in the words it opens with, or (`slider`) on
    /// its opacity, moved there with the keys.
    StampAll { slider: bool },
    /// Apply to all pages… made a watermark from an image: Image, its file chosen (a broken one
    /// first when `bad`), Behind the page's content when `behind`, then OK.
    WatermarkImage { bad: bool, behind: bool },
    /// A text selection dragged from the middle of the view to `depth` past its bottom or top
    /// edge (negative: inside), held, then back inside before letting go (`back`) or let go there.
    EdgeSelect { down: bool, depth: i8, back: bool, fast: bool },
    /// The Redact tool dragged from the middle to `depth` past the bottom edge, held, let go.
    EdgeRedact { depth: i8, fast: bool },
    /// Open a saved highlighted PDF, duplicate its tab, pick the highlight in the copy, close the
    /// copy, and verify `mk.picked` is cleared and Backspace / recolor does not mutate the
    /// surviving tab (#870).
    DuplicateClosePick { recolor: bool },
    /// Arm Draw (Pen or Rectangle), verify concentric capsule corners on every button in the
    /// floating annotation pill, then close with Done (#1087).
    AnnotationPillCorners { rect: bool },
    /// Open an Add-text box on page 0, double-click words in it, right-click over the selected
    /// word, drop external text on it, then clear and close it without an edit (#1133).
    DoubleClickTextBoxWord,
}

/// One document as a person sees it: its text boxes and stamps, and the edits made (what undo
/// walks back).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Doc {
    boxes: usize,
    /// The text boxes in each of `FONTS`.
    fonts: [usize; 3],
    stamps: usize,
    /// Images the pages draw: the watermarks made from one.
    #[serde(default)]
    images: usize,
    edits: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    active: usize,
    docs: [Doc; 2],
    undo: [Vec<Doc>; 2],
    redo: [Vec<Doc>; 2],
    /// What's picked; none once it can't be told (another tab, undo and redo keep the app's
    /// pick by its object, which may or may not be there).
    picked: Option<Picked>,
    /// A text box copied (kept for a paste).
    clip: bool,
    sys: Sys,
    /// The font the next box is set in (`FONTS`), the picked box's, and the copied box's.
    tool_font: u8,
    picked_font: Option<u8>,
    clip_font: Option<u8>,
    /// Edit ▸ Stamp… last made a watermark from an image: it opens so again, with that image.
    #[serde(default)]
    image_mode: bool,
}

impl Model {
    fn edit(&mut self, f: impl FnOnce(&mut Doc)) {
        let a = self.active;
        self.undo[a].push(self.docs[a].clone());
        self.redo[a].clear();
        f(&mut self.docs[a]);
        self.docs[a].edits += 1;
    }

    /// A new box in `font`, picked.
    fn new_box(&mut self, font: u8) {
        self.edit(|d| {
            d.boxes += 1;
            d.fonts[font as usize] += 1;
        });
        self.picked = Some(Picked::Box);
        self.picked_font = Some(font);
    }

    /// Undo (or Redo) in the tab shown; what's picked can't be told after it.
    fn step(&mut self, back: bool) -> Result<(), Failure> {
        let a = self.active;
        let (from, to) = if back { (&mut self.undo[a], &mut self.redo[a]) } else { (&mut self.redo[a], &mut self.undo[a]) };
        let Some(d) = from.pop() else { return Err(Failure::assert("undo-offered", "nothing to take back")) };
        let now = std::mem::replace(&mut self.docs[a], d);
        to.push(now);
        self.picked = None;
        Ok(())
    }
}

/// A text box's font as `FONTS` lists it (9: none of them).
fn font_index(m: Option<&annots::Markup>) -> u8 {
    let Some(Shape::FreeText { font, .. }) = m.map(|m| &m.shape) else { return 9 };
    let standard = match font {
        None => None,
        Some(FontSpec::Standard(f)) => Some(*f),
        Some(_) => return 9,
    };
    FONTS.iter().position(|f| *f == standard).map_or(9, |i| i as u8)
}

/// What the app shows, read after each step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Shown {
    active: usize,
    docs: [Doc; 2],
    picked: Option<Picked>,
    clip: bool,
    /// The picked text box's font (`FONTS`).
    picked_font: Option<u8>,
    /// The toolbar's Undo, Redo and Undo's place kept when only Redo remains, shown.
    history: [bool; 3],
}

thread_local! {
    /// The words the system's clipboard holds, as the app's copy left them (the app's thread).
    static SYSTEM: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn count(s: &reader_desktop::app::App, i: usize) -> Result<Doc, String> {
    let n = PAGES[fixture_of(s, i)?];
    let Some(ed) = s.tabs[i].edit.editor.as_ref() else { return Ok(Doc::default()) };
    let mut d = Doc { edits: ed.doc.history().len(), ..Doc::default() };
    for p in 0..n {
        for a in annots::list(&ed.doc, p).map_err(|e| e.to_string())? {
            match a.subtype.as_str() {
                "FreeText" => {
                    d.boxes += 1;
                    let f = font_index(a.markup.as_ref());
                    *d.fonts.get_mut(f as usize).ok_or_else(|| format!("page {p}: a text box in a font not offered: {:?}", a.markup.map(|m| m.shape)))? += 1;
                }
                "Stamp" => d.stamps += 1,
                _ => {}
            }
        }
        d.images += reader_ops::edit::page_images::list(&ed.doc, p).map_err(|e| e.to_string())?.len();
    }
    Ok(d)
}

fn fixture_of(s: &reader_desktop::app::App, i: usize) -> Result<usize, String> {
    let t = s.tabs.get(i).ok_or("no such tab")?;
    NAMES.iter().position(|n| t.path.ends_with(n)).ok_or_else(|| format!("tab {i} isn't a fixture"))
}

fn shown(rt: &Rt) -> Result<Shown, String> {
    let s = &rt.state;
    let picked = s.edit.mk.picked.and_then(|(p, r)| s.tab()?.edit.editor.as_ref().and_then(|ed| annots::list(&ed.doc, p).ok()).and_then(|l| l.into_iter().find(|a| a.annot == r)));
    let picked_font = picked.as_ref().filter(|a| a.subtype == "FreeText").map(|a| font_index(a.markup.as_ref()));
    let picked = match picked.as_ref().map(|a| a.subtype.as_str()) {
        Some("FreeText") => Picked::Box,
        Some("Stamp") => Picked::Stamp,
        _ => Picked::Nothing,
    };
    if rt.find("redo-room").is_some() {
        return Err("redo-room placeholder should not be mounted".into());
    }
    let history = ["undo", "redo", "undo-room"].map(|k| rt.find(k).is_some());
    Ok(Shown { active: s.active, docs: [count(s, 0)?, count(s, 1)?], picked: Some(picked), clip: s.edit.tb.clip.is_some(), picked_font, history })
}

fn view_page(rt: &Rt) -> usize {
    let s = &rt.state;
    s.tab().map_or(0, |t| t.view.current_page(s.viewport))
}

/// The viewport's window rectangle.
fn viewport(rt: &Rt) -> Result<[f32; 4], String> {
    rt.presented("viewport").map(|r| r.0).ok_or_else(|| "the pages aren't shown".to_string())
}

/// The window point of page point \`pt\` of page \`page\` in the tab shown.
fn window_at(rt: &Rt, page: usize, pt: [f64; 2]) -> Result<(f32, f32), String> {
    let vp = viewport(rt)?;
    let t = rt.state.tab().ok_or("no tab")?;
    let p = t.view.layout.to_view(page, reader_core::Point::new(pt[0] as f32, pt[1] as f32));
    Ok((vp[0] + p.x - t.view.scroll[0], vp[1] + p.y - t.view.scroll[1]))
}

fn scroll(rt: &Rt) -> [f32; 2] {
    rt.state.tab().map_or([0.0; 2], |t| t.view.scroll)
}

fn command(rt: &mut Rt, id: &str) -> Result<(), String> {
    let c = reader_desktop::commands::by_id(id).ok_or_else(|| format!("no command {id}"))?;
    if !c.is_enabled(&rt.state) {
        return Err(format!("{id} isn't offered"));
    }
    rt.update(|s, tx: &mut Tx| c.run(s, tx));
    settle(rt);
    Ok(())
}

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| {
        let near: Vec<String> = rt.elements().iter().filter_map(|x| x.key.clone()).filter(|k| k.contains("tool") || k.contains("stamp") || k.contains("more")).collect();
        format!("{key}: {e} (shown: {near:?})")
    })?;
    settle(rt);
    Ok(())
}

fn press(rt: &mut Rt, k: Key, mods: Mods) {
    rt.key(KeyEvent { key: k, mods });
    rt.frame(FRAME);
}

/// The accessibility node keyed `key`, as Rune's headless tree nests it.
fn a11y_node<'a>(v: &'a rune_json::Value, key: &str) -> Option<&'a rune_json::Value> {
    if v.get("key").and_then(|k| k.as_str()) == Some(key) {
        return Some(v);
    }
    v.get("children")?.as_array()?.iter().find_map(|c| a11y_node(c, key))
}

/// Whether the accessibility button keyed `key` reports pressed (`aria-checked` true), false when
/// it reports unpressed, and none when it isn't in the tree.
fn a11y_pressed(rt: &Rt, key: &str) -> Option<bool> {
    let tree = rt.accessibility_json();
    let node = a11y_node(&tree, key)?;
    let states = node.get("states")?.as_array()?;
    Some(states.iter().any(|s| s.as_str() == Some("checked")))
}

fn type_text(rt: &mut Rt, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    settle(rt);
}

/// Every text box set to fit its rectangle, on every page of tab \`i\`: its words at the size given
/// or smaller, never under the least; fitting the box unless at the least; and \`/DA\` naming the
/// size they're drawn at, the size given kept, so saving and reading back gives the same box.
fn check_fits(rt: &Rt, i: usize) -> Result<(), String> {
    let Some(ed) = rt.state.tabs[i].edit.editor.as_ref() else { return Ok(()) };
    let bytes = ed.doc.to_bytes(&reader_ops::edit::SaveOptions { new_file: true, ..Default::default() }).map_err(|e| e.to_string())?;
    let again = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).map_err(|e| e.to_string())?;
    for p in 0..ed.doc.page_count() {
        let mine = annots::list(&ed.doc, p).map_err(|e| e.to_string())?;
        let back = annots::list(&again, p).map_err(|e| e.to_string())?;
        let boxes = |l: &[annots::PageAnnot]| l.iter().filter(|a| a.subtype == "FreeText").cloned().collect::<Vec<_>>();
        let (mine, back) = (boxes(&mine), boxes(&back));
        if mine.len() != back.len() {
            return Err(format!("page {p}: {} text boxes, {} read back", mine.len(), back.len()));
        }
        for (a, b) in mine.iter().zip(&back) {
            let (Some(m), Some(n)) = (&a.markup, &b.markup) else { return Err("a text box reads as no markup".into()) };
            if m.shape != n.shape || m.contents != n.contents {
                return Err(format!("page {p}: a text box read back as {:?}, was {:?}", n.shape, m.shape));
            }
            let Shape::FreeText { rect, size, fit: true, ref font, .. } = m.shape else { continue };
            let text = m.contents.as_deref().unwrap_or("");
            let set = annots::text_box_fit_with_font(text, rect, size, font.as_ref()).map_err(|e| e.to_string())?;
            if set > size || set < annots::FIT_MIN.min(size) {
                return Err(format!("words set at {set} in a box given {size}"));
            }
            let lines = annots::text_box_preview_with_font(text, rect, set, font.as_ref()).map_err(|e| e.to_string())?;
            if set > annots::FIT_MIN && lines.height > rect[3] - rect[1] + 1e-6 {
                return Err(format!("words at {set} are {} tall in a box {} tall", lines.height, rect[3] - rect[1]));
            }
            let da = match ed.doc.get_dict(a.annot).and_then(|d| d.get(b"DA").cloned()) {
                Some(reader_ops::pdf::Obj::Str(s)) => String::from_utf8_lossy(&s).into_owned(),
                _ => return Err("a text box has no /DA".into()),
            };
            if !da.contains(&format!(" {set:.2} Tf")) {
                return Err(format!("/DA {da:?} doesn't name the size {set} its words are drawn at"));
            }
        }
    }
    Ok(())
}

/// The latest text box of the tab shown: its page and itself.
fn latest_box(rt: &Rt) -> Option<(usize, annots::PageAnnot)> {
    let ed = rt.state.tab()?.edit.editor.as_ref()?;
    (0..ed.doc.page_count()).rev().find_map(|p| annots::list(&ed.doc, p).ok()?.into_iter().rev().find(|a| a.subtype == "FreeText").map(|a| (p, a)))
}

/// The page in view scrolled to show page point `pt` of `page` a third of the way down.
fn reveal(rt: &mut Rt, page: usize, pt: [f64; 2]) {
    let (viewport, scale) = (rt.state.viewport, rt.state.scale);
    if let Some(t) = rt.state.tab_mut() {
        let l = &t.view.layout;
        t.view.scroll[1] = l.tops[page] + pt[1] as f32 * l.zoom - viewport[1] / 3.0;
        t.view.apply_scroll(viewport, scale);
    }
    settle(rt);
}

fn drag_box(rt: &mut Rt, drag: u8, long: bool) -> Result<(), String> {
    // The top of the page in view a third of the way down: room below for the box.
    let page = view_page(rt);
    reveal(rt, page, [0.0, 0.0]);
    command(rt, "text-box")?;
    let z = rt.state.tab().map_or(1.0, |t| t.view.layout.zoom) as f64;
    let from = [80.0, 40.0];
    // A click; across (a width); across and down (a small box: long words shrink in it).
    let to = match drag {
        0 => from,
        1 => [from[0] + 220.0, from[1] + 2.0 / z],
        _ => [from[0] + 160.0, from[1] + 48.0],
    };
    let (x0, y0) = window_at(rt, page, from)?;
    rt.pointer_down(x0, y0);
    rt.frame(FRAME);
    for k in 1..=4 {
        let f = k as f64 / 4.0;
        let (x, y) = window_at(rt, page, [from[0] + (to[0] - from[0]) * f, from[1] + (to[1] - from[1]) * f])?;
        rt.pointer_move(x, y);
        rt.frame(FRAME);
    }
    // The outline follows the drag: the box letting go makes.
    let outline = rt.presented("text-box-drawing");
    let made = text_box::dragged(from, to, rt.state.edit.mk.size, z as f32);
    match (made, outline) {
        (None, None) => {}
        (Some((r, _)), Some((o, _))) => {
            let (wx, wy) = window_at(rt, page, [r[0], r[1]])?;
            if (o[0] - (wx - 2.0)).abs() > 1.0 || (o[1] - (wy - 2.0)).abs() > 1.0 || (o[2] - ((r[2] - r[0]) * z) as f32 - 4.0).abs() > 1.0 || (o[3] - ((r[3] - r[1]) * z) as f32 - 4.0).abs() > 1.0 {
                return Err(format!("the drag's outline {o:?} isn't the box {r:?} it makes"));
            }
        }
        (made, outline) => return Err(format!("the drag makes {made:?} but its outline is {outline:?}")),
    }
    let (x1, y1) = window_at(rt, page, to)?;
    rt.pointer_up(x1, y1);
    settle(rt);
    let open = rt.state.edit.tb.open.as_ref().ok_or("letting go opened no box to type in")?;
    if open.fit != (drag == 2) {
        return Err(format!("a drag {drag} opened a box that fits its rectangle: {}", open.fit));
    }
    type_text(rt, if long { LONG } else { SHORT });
    press(rt, Key::Escape, Mods::default());
    settle(rt);
    let on_page = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).and_then(|ed| annots::list(&ed.doc, page).ok()).unwrap_or_default();
    let b = on_page.into_iter().rev().find(|a| a.subtype == "FreeText").ok_or("Esc kept no text box")?;
    let m = b.markup.ok_or("the text box reads as no markup")?;
    let Shape::FreeText { rect, fit, size, ref font, .. } = m.shape else { return Err("not a text box".into()) };
    if m.contents.as_deref() != Some(if long { LONG } else { SHORT }) || fit != (drag == 2) {
        return Err(format!("kept {:?} (fits: {fit}), typed {:?}", m.contents, if long { LONG } else { SHORT }));
    }
    if drag == 2 {
        let want = made.ok_or("no box")?.0;
        if (0..4).any(|i| (rect[i] - want[i]).abs() > 0.01) {
            return Err(format!("the box is {rect:?}, drawn {want:?}"));
        }
        let set = annots::text_box_fit_with_font(LONG, rect, size, font.as_ref()).map_err(|e| e.to_string())?;
        if long && set >= size {
            return Err(format!("long words fit a 160 × 48 box at {size} points without getting smaller"));
        }
    }
    Ok(())
}

fn content(sys: Sys) -> ClipboardContent {
    match sys {
        Sys::Nothing => ClipboardContent::default(),
        Sys::Ours => ClipboardContent::new(SYSTEM.with(|s| s.borrow().clone()).unwrap_or_default()),
        Sys::Foreign => ClipboardContent::new(FOREIGN),
    }
}

/// A drag from the middle of the view (left on the page, clear of boxes and stamps when selecting
/// text) to `depth` past its bottom (or top) edge, held `HELD` frames: every frame scrolls as the
/// edge's curve says for where the pointer is (`viewer::edge_speed`), none inside it, never past
/// its cap; the selection's end follows the pointer. Then back inside (scrolling stops at once) or
/// not, and let go: nothing scrolls after. The page pressed and where the pointer let go (view,
/// unclamped). `avoid_annots` scans nearby lines for a selection start not under a box; Redact
/// ignores annotations, so it can start on the middle line.
fn edge_drag(rt: &mut Rt, down: bool, depth: i8, back: bool, fast: bool, planted: bool, avoid_annots: bool) -> Result<(usize, f32), String> {
    // Held on a 60 Hz display, or a 240 Hz one (a slow step under half a device pixel a frame).
    let frame = if fast { 1.0 / 240.0 } else { FRAME };
    let vp = viewport(rt)?;
    let (page, at) = {
        let t = rt.state.tab().ok_or("no tab")?;
        let (p, pt) = t.view.layout.to_page(reader_core::Point::new(t.view.scroll[0] + vp[2] / 2.0, t.view.scroll[1] + vp[3] / 2.0));
        // A wide box pasted from the other tab can cover the middle of the narrower page.
        // Start on a nearby line of the fixture so the drag selects text instead of moving it.
        let doc = avoid_annots.then(|| t.doc.as_ref().ok_or("no document")).transpose()?;
        let h = t.view.layout.sizes[p].h;
        let steps = (h / 28.0).ceil() as i32 + 1;
        let offsets = std::iter::once(0.0).chain((1..=steps).flat_map(|k| [-28.0 * k as f32, 28.0 * k as f32]));
        let y = offsets.map(|dy| pt.y + dy)
            .find(|&y| {
                y >= 0.0 && y <= h
                    && doc.is_none_or(|d| d.annot_at(p, [45.0, y]).is_none())
                    && window_at(rt, p, [45.0, y as f64]).is_ok_and(|(_, cy)| cy >= vp[1] + 20.0 && cy <= vp[1] + vp[3] - 20.0)
            })
            .ok_or("no clear line for the edge drag")?;
        (p, [45.0, y as f64])
    };
    let (cx, cy) = window_at(rt, page, at)?;
    let edge = if down { vp[1] + vp[3] } else { vp[1] };
    let y = if down { edge + depth as f32 } else { edge - depth as f32 };
    rt.pointer_down(cx, cy);
    rt.frame(FRAME);
    rt.pointer_move(cx, (cy + y) / 2.0);
    rt.frame(FRAME);
    rt.pointer_move(cx, y);
    rt.frame(FRAME);
    let local = y - vp[1];
    let speed = reader_desktop::viewer::edge_speed(local, vp[3]);
    let max = rt.state.tab().map_or(0.0, |t| (t.view.layout.height - t.view.origin_y - vp[3]).max(0.0));
    // The first held frame may only start the clock; from the next, the pages move as the curve
    // says (to the device pixel the view snaps to), frame by frame never past the cap, unless they
    // reach their end.
    rt.frame(frame);
    let from = scroll(rt);
    let mut was = from;
    let mut ended = false;
    for f in 1..HELD {
        rt.frame(frame);
        let now = scroll(rt);
        let moved = now[1] - was[1];
        if moved.abs() > reader_desktop::viewer::MOST * frame as f32 + 1.0 {
            return Err(format!("frame {f} scrolled {moved}, past the cap"));
        }
        ended |= if speed > 0.0 { now[1] >= max - 0.5 } else { now[1] <= 0.5 };
        was = now;
    }
    let (moved, want) = (was[1] - from[1], speed * frame as f32 * (HELD - 1) as f32);
    if !ended && (moved - want).abs() > 1.5 {
        return Err(format!("held {depth} past the {} edge, the pages moved {moved} in {} frames, the curve says {want}", if down { "bottom" } else { "top" }, HELD - 1));
    }
    // The selection's end is where the pointer is, the pages scrolled under it.
    let t = rt.state.tab().ok_or("no tab")?;
    let under = t.view.layout.to_page(reader_core::Point::new(t.view.scroll[0] + cx - vp[0], t.view.scroll[1] + local)).0;
    if let Some(sel) = t.view.selection.filter(|s| !s.is_empty()) {
        let (a, b) = sel.range();
        let end = if down { b.page } else { a.page };
        if end != under {
            return Err(format!("the selection ends on page {end}, the pointer is over page {under}"));
        }
    }
    if back {
        rt.pointer_move(cx, cy);
        rt.frame(FRAME);
        let at = scroll(rt);
        for _ in 0..5 {
            rt.frame(FRAME);
        }
        if scroll(rt) != at {
            return Err("back inside the pages, they went on scrolling".into());
        }
    }
    let up = if back { cy } else { y };
    rt.pointer_up(cx, up);
    rt.frame(FRAME);
    let at = scroll(rt);
    for _ in 0..8 {
        if planted {
            let _ = rt.state.pan(0.0, if down { 4.0 } else { -4.0 });
        }
        rt.frame(FRAME);
    }
    if scroll(rt) != at {
        return Err(format!("let go, the pages went on scrolling from {at:?} to {:?}", scroll(rt)));
    }
    Ok((page, up - vp[1]))
}

/// The picked box's menu (a right-click on it), Font, then the font `i`.
fn pick_font_in_menu(rt: &mut Rt, i: u8) -> Result<(), String> {
    click(rt, "own-menu-fonts")?;
    click(rt, &format!("own-menu-font-{i}"))
}

/// The picked text box's font, read after `PickBox` (the model can't tell which box is latest).
static PICKED_FONT: std::sync::Mutex<Option<u8>> = std::sync::Mutex::new(None);

/// The Watermark dialog's ▸ Choose file…, answered with `name` from the trial's folder.
fn choose_image(rt: &mut Rt, name: &str) -> Result<(), String> {
    let dir = rt.state.tabs.first().and_then(|t| t.path.parent()).ok_or("no document open")?.to_path_buf();
    click(rt, "stamp-choose")?;
    rt.file_dialog().ok_or("Choose file… opened no file picker")?;
    rt.resolve_file_dialog(Some(dir.join(name))).map_err(|e| e.to_string())?;
    settle(rt);
    Ok(())
}

fn dup_hl_pdf() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R] >>");
    p.str(4, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(5, stream("BT /F1 14 Tf 100 584 Td (Highlighted passage) Tj ET", ""));
    // PDF [100, 576, 260, 600] on 600x800 corresponds to top-left [100, 200, 260, 224].
    p.str(6, "<< /Type /Annot /Subtype /Highlight /Rect [100 576 260 600] /QuadPoints [100 600 260 600 100 576 260 576] /C [1 0.85 0.2] /CA 1 /F 4 >>");
    p.finish()
}

fn wait_tab_doc(rt: &mut Rt, idx: usize) -> Result<(), String> {
    for _ in 0..600 {
        if rt.state.tabs.get(idx).is_some_and(|t| t.doc.is_some()) {
            settle(rt);
            return Ok(());
        }
        rt.frame(FRAME);
        std::thread::yield_now();
    }
    Err(format!("timed out opening tab {idx}"))
}

type AnnotColor = (String, Option<[u8; 3]>);

fn highlight_snapshot(s: &reader_desktop::app::App, idx: usize) -> Result<Vec<AnnotColor>, String> {
    let tab = s.tabs.get(idx).ok_or("missing surviving tab")?;
    let list = if let Some(ed) = tab.edit.editor.as_ref() {
        annots::list(&ed.doc, 0).map_err(|e| e.to_string())?
    } else {
        let bytes = std::fs::read(&tab.path).map_err(|e| e.to_string())?;
        let ed = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, Some(&tab.path))
            .map_err(|e| e.to_string())?;
        annots::list(&ed, 0).map_err(|e| e.to_string())?
    };
    Ok(list
        .into_iter()
        .map(|a| {
            let rgb = a.markup.map(|m| {
                let c = m.color;
                [(c[0] * 255.0).round() as u8, (c[1] * 255.0).round() as u8, (c[2] * 255.0).round() as u8]
            });
            (a.subtype, rgb)
        })
        .collect())
}

/// Arm three different colours, then apply them in another order through the main buttons.
/// Check the actual PDF annotations before closing this disposable copy.
fn independent_marks(rt: &mut Rt, dir: &std::path::Path) -> Result<(), String> {
    use reader_core::{Granularity, Selection};
    let idx = rt.state.tabs.len();
    rt.state.open_path(dir.join("marks.pdf"));
    wait_tab_doc(rt, idx)?;
    let marks = [
        ("highlight", "Highlight", 1, Tool::Highlight),
        ("underline", "Underline", 4, Tool::Underline),
        ("strike-through", "StrikeOut", 2, Tool::StrikeOut),
    ];
    for (id, _, i, tool) in marks {
        let tree = rt.accessibility_json();
        for key in [format!("tool-{id}"), format!("{id}-arrow")] {
            if a11y_node(&tree, &key).is_none() {
                return Err(format!("missing accessibility target {key}"));
            }
        }
        click(rt, &format!("{id}-arrow"))?;
        click(rt, &format!("{id}-options-item{}", i + 1))?;
        if rt.state.edit.mk.tool != tool {
            return Err(format!("{id} colour armed {:?}", rt.state.edit.mk.tool));
        }
    }
    markup::set_tool(&mut rt.state, Tool::Select);
    for (line, n) in [1, 2, 0, 1].into_iter().enumerate() {
        let (id, kind, i, tool) = marks[n];
        let tp = rt.state.tabs[idx].doc.as_ref().unwrap().text_page(0).map_err(|e| e.to_string())?;
        let start = tp.lines.get(line).ok_or("missing line")?.chars.start;
        let mut sel = Selection::start(&tp, start, Granularity::Char);
        sel.extend(&tp, start + 3);
        rt.update(|s, _| s.tabs[idx].view.selection = Some(sel));
        settle(rt);
        click(rt, &format!("tool-{id}"))?;
        let c = markup::color(i, tool == Tool::Highlight);
        let ed = rt.state.tabs[idx].edit.editor.as_ref().ok_or("missing editor")?;
        let annotations = annots::list(&ed.doc, 0).map_err(|e| e.to_string())?;
        let a = annotations.get(line).ok_or_else(|| format!("missing {kind}"))?;
        let rgb = a.markup.as_ref().ok_or("missing markup")?.color;
        // Same tolerance as the editor for PDF colour components rounded on write.
        if annotations.len() != line + 1 || a.subtype != kind || rgb.into_iter().zip([c.r, c.g, c.b]).any(|(v, want)| (v - f64::from(want)).abs() >= 0.002) {
            return Err(format!("after {id}: {} {rgb:?}, expected {kind} in colour {i}", a.subtype));
        }
    }
    rt.state.tabs[idx].edit.editor = None;
    rt.state.close_tab(idx);
    settle(rt);
    Ok(())
}

fn duplicate_close_pick(rt: &mut Rt, dir: &std::path::Path, recolor: bool, stale_picked: bool) -> Result<(), String> {
    let prev_active = rt.state.active;
    let prev_color = rt.state.edit.mk.color;
    let prev_tool = rt.state.edit.mk.tool;
    let base_len = rt.state.tabs.len();
    let path = dir.join(DUP_HL);

    rt.state.open_path(path);
    let orig_idx = base_len;
    let res = (|| -> Result<(), String> {
        wait_tab_doc(rt, orig_idx)?;
        let orig_id = rt.state.tabs[orig_idx].id;
        let before = highlight_snapshot(&rt.state, orig_idx)?;
        if before.len() != 1 || before[0].0 != "Highlight" {
            return Err(format!("expected 1 Highlight in {DUP_HL}, got {before:?}"));
        }
        markup::set_tool(&mut rt.state, Tool::Select);
        rt.state.duplicate_tab(orig_id);
        let copy_idx = rt.state.active;
        if rt.state.tabs.len() != base_len + 2 || copy_idx == orig_idx {
            return Err(format!("duplicate_tab did not open and activate copy (len={}, active={copy_idx})", rt.state.tabs.len()));
        }
        wait_tab_doc(rt, copy_idx)?;
        reveal(rt, 0, [180.0, 212.0]);
        // Advance past Rune's double-click window so back-to-back runs at the same point are a
        // fresh single click rather than a word-selecting double click.
        rt.pointer_move(0.0, 0.0);
        rt.frame(0.6);
        let (cx, cy) = window_at(rt, 0, [180.0, 212.0])?;
        rt.pointer_move(cx, cy);
        rt.frame(FRAME);
        rt.pointer_down(cx, cy);
        rt.frame(FRAME);
        rt.pointer_up(cx, cy);
        settle(rt);
        let picked = rt.state.edit.mk.picked.ok_or("highlight was not picked in duplicate tab")?;

        rt.state.close_tab(copy_idx);
        settle(rt);
        if rt.state.tabs.len() != base_len + 1 {
            return Err(format!("closing duplicate tab left {} tabs (expected {})", rt.state.tabs.len(), base_len + 1));
        }
        if rt.state.active != orig_idx {
            rt.state.activate(orig_idx);
            settle(rt);
        }
        if stale_picked {
            // Planted fault (pre-#870): close_tab left mk.picked pointing at the shared object ref.
            rt.state.edit.mk.picked = Some(picked);
            settle(rt);
        }
        let leaked = rt.state.edit.mk.picked;
        if recolor {
            markup::pick_mark_color(&mut rt.state, Tool::Highlight, 2);
            settle(rt);
        } else {
            rt.update(|_, tx| tx.blur());
            press(rt, Key::Backspace, Mods::default());
            settle(rt);
        }
        let after = highlight_snapshot(&rt.state, orig_idx)?;
        let dirty = rt.state.tabs[orig_idx].edit.editor.as_ref().is_some_and(|e| !e.doc.history().is_empty());
        if after != before || dirty {
            return Err(format!(
                "surviving tab mutated after closing duplicate (recolor={recolor}, leaked={leaked:?}, dirty={dirty}): {before:?} -> {after:?}"
            ));
        }
        if leaked.is_some() {
            return Err(format!("closing duplicate tab left mk.picked={leaked:?}"));
        }
        Ok(())
    })();

    // Remove any scratch tabs cleanly (including if a planted fault dirtied the surviving tab).
    for _ in 0..8 {
        if rt.state.tabs.len() <= base_len {
            break;
        }
        let last = rt.state.tabs.len() - 1;
        rt.state.tabs[last].edit.editor = None;
        rt.state.close_tab(last);
        rt.state.edit.closing = None;
    }
    if rt.state.tabs.len() > base_len {
        rt.state.tabs.truncate(base_len);
    }
    rt.state.edit.mk.picked = None;
    rt.state.edit.mk.color = prev_color;
    markup::set_tool(&mut rt.state, prev_tool);
    rt.state.activate(prev_active.min(rt.state.tabs.len().saturating_sub(1)));
    settle(rt);
    res
}

fn check_markup_pill_concentric(rt: &Rt, keys: &[&str], edge_keys: Option<(&str, &str)>) -> Result<(), String> {
    let els = rt.elements();
    let pill = els
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("markup-pill"))
        .ok_or("markup-pill is not presented")?;
    if (pill.radius - pill.rect[3] * 0.5).abs() > 0.5 {
        return Err(format!("markup-pill outer radius {} != height/2 ({})", pill.radius, pill.rect[3] * 0.5));
    }
    for &key in keys {
        let btn = els
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .ok_or_else(|| format!("missing button {key:?} inside markup-pill"))?;
        let top_inset = btn.rect[1] - pill.rect[1];
        let bottom_inset = (pill.rect[1] + pill.rect[3]) - (btn.rect[1] + btn.rect[3]);
        let want_inset = pill.radius - btn.radius;
        let expected_r = btn.rect[3] * 0.5;
        if btn.radius < expected_r - 0.5 || (top_inset - want_inset).abs() > 0.5 || (bottom_inset - want_inset).abs() > 0.5 {
            return Err(format!(
                "markup-pill button {key:?} has non-concentric corner radius {} (h={}, pill r={}, T={top_inset}, B={bottom_inset}, want={want_inset})",
                btn.radius, btn.rect[3], pill.radius
            ));
        }
    }
    if let Some((first_key, last_key)) = edge_keys {
        let first = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(first_key)).ok_or("missing first pill button")?;
        let last = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(last_key)).ok_or("missing last pill button")?;
        let left_inset = first.rect[0] - pill.rect[0];
        let right_inset = (pill.rect[0] + pill.rect[2]) - (last.rect[0] + last.rect[2]);
        let want_left = pill.radius - first.radius;
        let want_right = pill.radius - last.radius;
        if (left_inset - want_left).abs() > 0.5 || (right_inset - want_right).abs() > 0.5 {
            return Err(format!(
                "markup-pill edge insets (L={left_inset}, R={right_inset}) do not match R_outer - R_inner (want L={want_left}, R={want_right})"
            ));
        }
    }
    Ok(())
}

/// #1133: an open text box selects the word under a double-click, keeps it through the
/// right-click typing menu, and declines external text drops; the temporary box is then cleared
/// and closed without committing an annotation.
fn double_click_text_box(rt: &mut Rt, double_click_bug: bool) -> Result<(), String> {
    let annot_count = |rt: &Rt| -> Result<usize, String> {
        let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) else { return Ok(0) };
        let mut n = 0;
        for p in 0..ed.doc.page_count() {
            n += annots::list(&ed.doc, p).map_err(|e| e.to_string())?.len();
        }
        Ok(n)
    };
    let annots_before = annot_count(rt)?;
    // On page 0 with Add text: a click opens a growing box on an empty area of the page.
    reveal(rt, 0, [0.0, 0.0]);
    command(rt, "text-box")?;
    let (x, y) = window_at(rt, 0, [80.0, 40.0])?;
    rt.pointer_down(x, y);
    rt.frame(FRAME);
    rt.pointer_up(x, y);
    settle(rt);
    if rt.state.edit.tb.open.is_none() {
        return Err("a click with Add text opened no box to type in".into());
    }
    type_text(rt, "Hello wide world");
    press(rt, Key::Enter, Mods::default());
    type_text(rt, "second line");
    let typed = "Hello wide world\nsecond line";
    if rt.state.edit.tb.text.text != typed {
        return Err(format!("typed {typed:?}, the box holds {:?}", rt.state.edit.tb.text.text));
    }
    // Where a character is drawn in the window, from the box's glyph preview on page 0. Its lines
    // are in page points, so `window_at` maps the point as the page is drawn, without touching the
    // preview cache.
    let at = |rt: &Rt, c: usize| -> Result<(f32, f32), String> {
        let s = &rt.state;
        let o = s.edit.tb.open.as_ref().ok_or("the typed box closed")?;
        let page_w = s.tab().and_then(|t| t.view.layout.sizes.get(o.page)).map_or(612.0, |z| z.w as f64);
        let r = o.rect;
        let rect = [r[0], r[1], (page_w - 8.0).max(r[0] + o.size * 2.0), r[3]];
        let text = &s.edit.tb.text.text;
        let size = text_box::set_size(text, rect, o.size, o.fit, o.font.as_ref());
        let preview = annots::text_box_preview_with_font(text, rect, size, o.font.as_ref()).map_err(|e| e.to_string())?;
        let l = preview.lines.iter().find(|l| c < l.end).ok_or("no line for the character")?;
        let (gx, gy) = ((l.carets[c - l.start] + l.carets[c - l.start + 1]) / 2.0, (l.top + l.bottom) / 2.0);
        window_at(rt, 0, [gx, gy])
    };
    let mut last = (0.0, 0.0);
    for (c, word) in [(7, "wide"), (13, "world"), (19, "second")] {
        let (x, y) = at(rt, c)?;
        // Two presses with no frame between them are one double-click; the planted fault advances
        // 1.0 s between them, past Rune's 0.5 s multi-click interval, so they register as separate
        // single clicks that only move the caret instead of selecting the word.
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        if double_click_bug {
            rt.frame(1.0);
        }
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
        if !(text_box::typing(&rt.state) && rt.state.edit.tb.text.focused) {
            return Err(format!("double-clicking {word:?} left the box unfocused or closed"));
        }
        let got = rt.state.edit.tb.text.selected().trim_end().to_string();
        if got != word {
            return Err(format!("double-clicking {word:?} selected {got:?}"));
        }
        last = (x, y);
    }
    // Right-clicking over the selected word opens the box's typing menu without collapsing its
    // selection.
    let (rx, ry) = last;
    rt.secondary_down(rx, ry);
    rt.secondary_up(rx, ry);
    settle(rt);
    if !text_box::typing(&rt.state) {
        return Err("right-clicking the selected word closed the text box".into());
    }
    if rt.state.own_menu.is_none() {
        return Err("right-clicking the selected word opened no typing menu".into());
    }
    if rt.state.edit.tb.text.selected().trim_end() != "second" {
        return Err(format!("right-clicking the selected word changed selection to {:?}", rt.state.edit.tb.text.selected()));
    }
    rt.update(|s, _| reader_desktop::own_menu::close(s));
    settle(rt);
    // External text drops are declined so dropped text never lands at the hidden layout's offset.
    let text_before = rt.state.edit.tb.text.text.clone();
    let (dx, dy) = at(rt, 7)?;
    rt.drag_text(Some((dx, dy)));
    rt.drop_text("X", Some((dx, dy)));
    settle(rt);
    if rt.state.edit.tb.text.text != text_before {
        return Err(format!("dropping text into the open box changed it from {text_before:?} to {:?}", rt.state.edit.tb.text.text));
    }
    // Select all and clear the temporary box with real keys, then press Esc: an empty new box is
    // not kept, so no annotation or edit is committed.
    press(rt, Key::Text("a".into()), primary_mod());
    settle(rt);
    press(rt, Key::Backspace, Mods::default());
    settle(rt);
    if !text_box::typing(&rt.state) || !rt.state.edit.tb.text.text.is_empty() {
        return Err(format!("Select all and Backspace left the box open: {}, holding {:?}", text_box::typing(&rt.state), rt.state.edit.tb.text.text));
    }
    press(rt, Key::Escape, Mods::default());
    settle(rt);
    if text_box::typing(&rt.state) {
        return Err("Esc on the emptied box left it open".into());
    }
    let annots_after = annot_count(rt)?;
    if annots_after != annots_before {
        return Err(format!("closing the emptied box added annotations: {annots_before} -> {annots_after}"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn perform(rt: &mut Rt, a: Action, m: &Model, dir: &std::path::Path, planted: bool, drops_typing: bool, cancels: bool, planted_stamp: bool, stale_picked: bool, double_click_bug: bool) -> Result<(), String> {
    match a {
        Action::Switch => {
            let to = 1 - rt.state.active;
            rt.state.activate(to);
            settle(rt);
        }
        Action::TextBox { drag, long } => drag_box(rt, drag, long)?,
        Action::PickBox => {
            let (page, b) = latest_box(rt).ok_or("no text box in the document")?;
            reveal(rt, page, [b.rect[0], b.rect[1]]);
            let (x, y) = window_at(rt, page, [(b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0])?;
            // A click of its own, not the second of a double-click (which types in the box).
            for _ in 0..60 {
                rt.frame(FRAME);
            }
            rt.pointer_down(x, y);
            rt.frame(FRAME);
            rt.pointer_up(x, y);
            settle(rt);
            *PICKED_FONT.lock().unwrap_or_else(|e| e.into_inner()) = shown(rt)?.picked_font;
        }
        Action::Copy => {
            // The words the system's clipboard takes: the picked box's, as the document has them.
            let words = rt.state.edit.mk.picked.and_then(|(p, r)| {
                let ed = rt.state.tab()?.edit.editor.as_ref()?;
                annots::list(&ed.doc, p).ok()?.into_iter().find(|a| a.annot == r)?.markup?.contents
            });
            press(rt, Key::Text("c".into()), primary_mod());
            settle(rt);
            let kept = rt.state.edit.tb.clip.as_ref().and_then(|c| c.markup.contents.clone());
            if kept.is_none() || kept != words {
                return Err(format!("⌘C kept {kept:?}, the picked box has {words:?}"));
            }
            SYSTEM.with(|s| *s.borrow_mut() = words);
        }
        Action::Foreign => SYSTEM.with(|s| *s.borrow_mut() = Some(FOREIGN.into())),
        Action::Paste => {
            let before = latest_box(rt).map(|b| b.1.annot);
            let clip = rt.state.edit.tb.clip.clone().ok_or("nothing kept to paste")?;
            let (page, same) = (view_page(rt), clip.tab == rt.state.tab().map_or(0, |t| t.id) && clip.page == view_page(rt));
            press(rt, Key::Text("v".into()), primary_mod());
            let reqs = rt.take_clipboard_read_requests();
            let [req] = reqs.as_slice() else { return Err(format!("⌘V read the clipboard {} times", reqs.len())) };
            rt.complete_clipboard_read(req.id, content(m.sys));
            settle(rt);
            if m.sys == Sys::Ours {
                let (p, b) = latest_box(rt).filter(|b| Some(b.1.annot) != before).ok_or("⌘V pasted no text box")?;
                let n = b.markup.ok_or("the pasted box reads as no markup")?;
                let (Shape::FreeText { rect: r, size, fit, .. }, Shape::FreeText { rect: c, size: cs, fit: cf, .. }) = (n.shape, clip.markup.shape) else { return Err("not text boxes".into()) };
                if p != page || n.contents != clip.markup.contents || size != cs || fit != cf || n.color != clip.markup.color {
                    return Err(format!("pasted {:?} on page {p} ({size}, fits {fit}), copied {:?} ({cs}, fits {cf}), page in view {page}", n.contents, clip.markup.contents));
                }
                if ((r[2] - r[0]) - (c[2] - c[0])).abs() > 0.01 || ((r[3] - r[1]) - (c[3] - c[1])).abs() > 0.01 {
                    return Err(format!("pasted {r:?}, copied {c:?}: not the same size"));
                }
                // On its own page, beside the one copied (as far as the page goes).
                if same && ((r[0] - c[0]).abs() > 12.01 || (r[1] - c[1]).abs() > 12.01 || r == c) {
                    return Err(format!("pasted on its own page at {r:?}, not beside {c:?}"));
                }
            }
        }
        Action::Undo { button } | Action::Redo { button } => {
            let back = matches!(a, Action::Undo { .. });
            if button {
                click(rt, if back { "undo" } else { "redo" })?;
            } else if back {
                edit::undo(&mut rt.state);
            } else {
                edit::redo(&mut rt.state);
            }
            settle(rt);
        }
        Action::ToolFont { font } => {
            click(rt, "text-box-arrow")?;
            pick_font_in_menu(rt, font)?;
            if rt.state.edit.mk.font != FONTS[font as usize].map(FontSpec::Standard) {
                return Err(format!("Add text's Font {font} left the next box's font {:?}", rt.state.edit.mk.font));
            }
            // A font picked arms the tool; put it down, as Esc would, for the steps after.
            markup::set_tool(&mut rt.state, Tool::Select);
            settle(rt);
        }
        Action::Refont { font } => {
            let (page, r) = rt.state.edit.mk.picked.ok_or("nothing picked")?;
            let b = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).and_then(|ed| annots::list(&ed.doc, page).ok()).and_then(|l| l.into_iter().find(|a| a.annot == r)).ok_or("the picked box is gone")?;
            reveal(rt, page, [b.rect[0], b.rect[1]]);
            let (x, y) = window_at(rt, page, [(b.rect[0] + b.rect[2]) / 2.0, (b.rect[1] + b.rect[3]) / 2.0])?;
            rt.button_down(x, y, PointerButton::Secondary);
            rt.frame(FRAME);
            rt.button_up(x, y, PointerButton::Secondary);
            settle(rt);
            pick_font_in_menu(rt, font)?;
        }
        Action::TypeThen { redo } => {
            let page = view_page(rt);
            reveal(rt, page, [0.0, 0.0]);
            command(rt, "text-box")?;
            let (x, y) = window_at(rt, page, [80.0, 40.0])?;
            rt.pointer_down(x, y);
            rt.frame(FRAME);
            rt.pointer_up(x, y);
            settle(rt);
            if rt.state.edit.tb.open.is_none() {
                return Err("a click with Add text opened no box to type in".into());
            }
            type_text(rt, SHORT);
            if redo && drops_typing {
                // The planted fault: Redo closes the box being typed in, its words dropped.
                text_box::close(&mut rt.state);
            }
            // The press keeps the keys in the box (`preserve_focus_on_press`), as a click does.
            click(rt, if redo { "redo" } else { "undo" })?;
            if rt.state.edit.tb.open.is_some() {
                return Err(format!("the box being typed in stayed open after {}", if redo { "Redo" } else { "Undo" }));
            }
        }
        Action::Stamp { keys } => {
            // Draw first so picking from the library's chevron has to put Draw down for Stamp.
            click(rt, "tool-draw")?;
            settle(rt);
            if !markup::pressed(&rt.state, "draw") || !rt.state.edit.mk.tool.draws() {
                return Err(format!("Draw tool pressed: {} (tool {:?})", markup::pressed(&rt.state, "draw"), rt.state.edit.mk.tool));
            }
            if a11y_pressed(rt, "tool-draw") != Some(true) {
                return Err(format!("the toolbar's Draw isn't pressed in the accessibility tree: {:?}", a11y_pressed(rt, "tool-draw")));
            }
            let pick = |rt: &mut Rt| -> Result<(), String> {
                click(rt, "stamps-arrow")?;
                if rt.find("stamps-cell-0").is_none() {
                    return Err("the library didn't open from Stamp's chevron".into());
                }
                if keys {
                    rt.update(|_, tx: &mut Tx| tx.focus("stamps-cell-4", true));
                    rt.frame(FRAME);
                    press(rt, Key::Enter, Mods::default());
                } else {
                    click(rt, "stamps-cell-4")?;
                }
                settle(rt);
                if planted_stamp {
                    // The planted fault: the tool stays on Draw beside the stamp waiting to be placed.
                    rt.state.edit.mk.tool = Tool::Ink;
                    settle(rt);
                }
                Ok(())
            };
            pick(rt)?;
            if !edit::stamping::placing(&rt.state) {
                return Err("picking a stamp left none waiting".into());
            }
            if !markup::pressed(&rt.state, "stamps") || markup::pressed(&rt.state, "draw") {
                return Err(format!("a stamp waits: Stamp pressed {}, Draw pressed {}", markup::pressed(&rt.state, "stamps"), markup::pressed(&rt.state, "draw")));
            }
            if a11y_pressed(rt, "tool-stamps") != Some(true) || a11y_pressed(rt, "tool-draw") != Some(false) {
                return Err(format!("the toolbar shows Stamp pressed {:?}, Draw pressed {:?}", a11y_pressed(rt, "tool-stamps"), a11y_pressed(rt, "tool-draw")));
            }
            // Esc lets go of the waiting stamp: neither tool stays pressed.
            press(rt, Key::Escape, Mods::default());
            settle(rt);
            if edit::stamping::placing(&rt.state) || markup::pressed(&rt.state, "stamps") || markup::pressed(&rt.state, "draw") {
                return Err(format!("Esc left a stamp waiting {} and Stamp/Draw pressed {}/{}", edit::stamping::placing(&rt.state), markup::pressed(&rt.state, "stamps"), markup::pressed(&rt.state, "draw")));
            }
            if a11y_pressed(rt, "tool-stamps") != Some(false) || a11y_pressed(rt, "tool-draw") != Some(false) {
                return Err(format!("after Esc the toolbar shows Stamp pressed {:?}, Draw pressed {:?}", a11y_pressed(rt, "tool-stamps"), a11y_pressed(rt, "tool-draw")));
            }
            pick(rt)?;
            if !edit::stamping::placing(&rt.state) || !markup::pressed(&rt.state, "stamps") || markup::pressed(&rt.state, "draw") {
                return Err(format!("picking a stamp again: waiting {}, Stamp pressed {}, Draw pressed {}", edit::stamping::placing(&rt.state), markup::pressed(&rt.state, "stamps"), markup::pressed(&rt.state, "draw")));
            }
            if a11y_pressed(rt, "tool-stamps") != Some(true) || a11y_pressed(rt, "tool-draw") != Some(false) {
                return Err(format!("picking a stamp again shows Stamp pressed {:?}, Draw pressed {:?}", a11y_pressed(rt, "tool-stamps"), a11y_pressed(rt, "tool-draw")));
            }
            press(rt, Key::Enter, Mods::default());
            settle(rt);
            if edit::stamping::placing(&rt.state) || rt.find("stamps-cell-0").is_some() {
                return Err("Return didn't put the stamp down: the library opened again, or it still waits".into());
            }
            if markup::pressed(&rt.state, "stamps") || a11y_pressed(rt, "tool-stamps") != Some(false) {
                return Err(format!("Return put the stamp down but Stamp still reads pressed ({}, {:?})", markup::pressed(&rt.state, "stamps"), a11y_pressed(rt, "tool-stamps")));
            }
        }
        Action::Repeat => {
            let (page, r) = rt.state.edit.mk.picked.ok_or("nothing picked")?;
            let a = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).and_then(|ed| annots::list(&ed.doc, page).ok()).and_then(|l| l.into_iter().find(|a| a.annot == r)).ok_or("the picked stamp is gone")?;
            reveal(rt, page, [a.rect[0], a.rect[1]]);
            let (x, y) = window_at(rt, page, [(a.rect[0] + a.rect[2]) / 2.0, (a.rect[1] + a.rect[3]) / 2.0])?;
            rt.button_down(x, y, PointerButton::Secondary);
            rt.frame(FRAME);
            rt.button_up(x, y, PointerButton::Secondary);
            settle(rt);
            click(rt, "own-menu-repeat")?;
            // Each other page has it at the same place, as a share of the page, the same size.
            let ed = rt.state.tab().and_then(|t| t.edit.editor.as_ref()).ok_or("no editor")?;
            let fx = fixture_of(&rt.state, rt.state.active)?;
            let [pw, ph] = SIZES[fx];
            let (w, h) = (a.rect[2] - a.rect[0], a.rect[3] - a.rect[1]);
            let share = [(a.rect[0] + a.rect[2]) / 2.0 / pw, (a.rect[1] + a.rect[3]) / 2.0 / ph];
            for q in (0..PAGES[fx]).filter(|q| *q != page) {
                let last = annots::list(&ed.doc, q).map_err(|e| e.to_string())?.into_iter().rev().find(|x| x.subtype == "Stamp").ok_or_else(|| format!("page {q} got no stamp"))?;
                let r = last.rect;
                let c = [(r[0] + r[2]) / 2.0 / pw, (r[1] + r[3]) / 2.0 / ph];
                if ((r[2] - r[0]) - w).abs() > 0.05 || ((r[3] - r[1]) - h).abs() > 0.05 || (c[0] - share[0]).abs() > 1e-3 || (c[1] - share[1]).abs() > 1e-3 {
                    return Err(format!("page {q}'s stamp is {r:?}; page {page}'s {:?}", a.rect));
                }
            }
        }
        Action::StampAll { slider } => {
            click(rt, "tool-stamps")?;
            click(rt, "stamps-apply-all")?;
            if rt.find("stamp-ok").is_none() {
                return Err("Apply to all pages… didn't open Edit ▸ Stamp…".into());
            }
            let within = |rt: &mut Rt, key: &'static str| {
                let on = std::cell::Cell::new(false);
                rt.update(|_, tx: &mut Tx| on.set(tx.focus_within(key)));
                on.get()
            };
            // It opens as it was last used: in its words, or on the image's size once an image made one.
            let first = if m.image_mode { "stamp-image-size" } else { "stamp-text" };
            if !within(rt, first) {
                return Err(format!("Edit ▸ Stamp… opened with focus on {:?}, not {first}", rt.presented_focus_key()));
            }
            if slider {
                rt.update(|_, tx: &mut Tx| tx.focus("stamp-opacity", true));
                rt.frame(FRAME);
                if !within(rt, "stamp-opacity") {
                    return Err(format!("focus went to {:?}, not the opacity", rt.presented_focus_key()));
                }
            }
            press(rt, Key::Enter, Mods::default());
            for _ in 0..300 {
                if rt.find("stamp-ok").is_none() {
                    break;
                }
                std::thread::yield_now();
                rt.frame(FRAME);
            }
            settle(rt);
            if rt.find("stamp-ok").is_some() {
                return Err(format!("Return didn't apply Edit ▸ Stamp… (focus {:?}, said {:?})", rt.presented_focus_key(), rt.elements().iter().filter(|e| e.key.as_deref() == Some("stamp-note")).filter_map(|e| e.text.clone()).collect::<Vec<_>>()));
            }
        }
        Action::WatermarkImage { bad, behind } => {
            click(rt, "tool-stamps")?;
            click(rt, "stamps-apply-all")?;
            if rt.find("stamp-ok").is_none() {
                return Err("Apply to all pages… didn't open Edit ▸ Stamp…".into());
            }
            click(rt, "stamp-source-image")?;
            if bad {
                // One chosen before stays chosen.
                let had = rt.find("stamp-image-name").is_some();
                choose_image(rt, BROKEN)?;
                if rt.find("stamp-image-error").is_none() || rt.find("stamp-image-name").is_some() != had {
                    return Err(format!("a file that isn't an image was taken, or nothing said why not (an image chosen before: {had})"));
                }
                if !had {
                    click(rt, "stamp-ok")?;
                    if rt.find("stamp-ok").is_none() {
                        return Err("OK closed the dialog with no image chosen".into());
                    }
                }
            }
            choose_image(rt, LOGO)?;
            if rt.find("stamp-image-error").is_some() || rt.find("stamp-image-name").is_none() {
                return Err("the image chosen isn't shown, or an error stayed".into());
            }
            if behind {
                click(rt, "stamp-behind")?;
            }
            if cancels {
                press(rt, Key::Escape, Mods::default());
            } else {
                click(rt, "stamp-ok")?;
            }
            for _ in 0..300 {
                if rt.find("stamp-ok").is_none() {
                    break;
                }
                std::thread::yield_now();
                rt.frame(FRAME);
            }
            settle(rt);
            if rt.find("stamp-ok").is_some() {
                return Err("OK didn't apply the image watermark".into());
            }
        }
        Action::EdgeSelect { down, depth, back, fast } => {
            edge_drag(rt, down, depth, back, fast, planted, true)?;
            if let Some(t) = rt.state.tab_mut() {
                t.view.selection = None;
            }
            settle(rt);
        }
        Action::EdgeRedact { depth, fast } => {
            let before = redact::marks(&rt.state).len();
            markup::set_tool(&mut rt.state, Tool::Redact);
            settle(rt);
            let (page, up) = edge_drag(rt, true, depth, false, fast, planted, false)?;
            let marks = redact::marks(&rt.state);
            if marks.len() != before + 1 {
                return Err(format!("{} marks after a drag, {before} before", marks.len()));
            }
            // The mark reaches where the pointer let go, the pages scrolled under it (on its page).
            let (on, r) = *marks.last().ok_or("no mark")?;
            let t = rt.state.tab().ok_or("no tab")?;
            let l = &t.view.layout;
            let want = ((t.view.scroll[1] + up - l.tops[page]) / l.zoom).clamp(0.0, l.sizes[page].h);
            if on != page || (r[3] as f32 - want).abs() > 1.5 {
                return Err(format!("the mark on page {on} ends at {}, the pointer let go over {want} of page {page}", r[3]));
            }
            check_markup_pill_concentric(rt, &["redact-clear", "redact-apply", "pill-done"], None)?;
            markup::set_tool(&mut rt.state, Tool::Select);
            settle(rt);
        }
        Action::DuplicateClosePick { recolor } => {
            duplicate_close_pick(rt, dir, recolor, stale_picked)?;
        }
        Action::AnnotationPillCorners { rect } => {
            markup::set_tool(&mut rt.state, if rect { Tool::Rect } else { Tool::Ink });
            settle(rt);
            let mut keys = vec![
                "pill-grip",
                "pill-Pen",
                "pill-Rectangle",
                "pill-Ellipse",
                "pill-Arrow",
                "pill-Line",
                "pill-colours-button",
                "pill-undo",
                "pill-done",
            ];
            if rect {
                keys.push("pill-fills-button");
            }
            check_markup_pill_concentric(rt, &keys, Some((keys[0], "pill-done")))?;
            crate::ui_geometry::require_clean(rt, "markup-ux-pill")?;
            click(rt, "pill-done")?;
            if rt.find("pill-Pen").is_some() {
                return Err("Done did not leave Draw mode".into());
            }
            if redact::marks(&rt.state).is_empty() {
                if rt.find("markup-pill").is_some() {
                    return Err("Done did not dismiss markup-pill".into());
                }
            } else {
                check_markup_pill_concentric(rt, &["redact-clear", "redact-apply"], None)?;
            }
        }
        Action::DoubleClickTextBoxWord => double_click_text_box(rt, double_click_bug)?,
    }
    Ok(())
}

fn check(rt: &Rt, m: &Model) -> Result<(), String> {
    let s = shown(rt)?;
    if s.active != m.active {
        return Err(format!("tab {} shown, expected {}", s.active, m.active));
    }
    for i in 0..2 {
        if s.docs[i] != m.docs[i] {
            return Err(format!("tab {i}: {:?}, expected {:?}", s.docs[i], m.docs[i]));
        }
        check_fits(rt, i)?;
    }
    if m.picked.is_some() && s.picked != m.picked {
        return Err(format!("{:?} picked, expected {:?}", s.picked, m.picked));
    }
    if s.clip != m.clip {
        return Err(format!("a text box kept: {}, expected {}", s.clip, m.clip));
    }
    if m.picked == Some(Picked::Box)
        && let Some(f) = m.picked_font
        && s.picked_font != Some(f)
    {
        return Err(format!("the picked box is in font {:?}, expected {f}", s.picked_font));
    }
    // Undo and Redo show inside the left spacer only while there's a step to take; Undo's place is
    // kept only while Redo remains so Redo never slides under the pointer.
    let a = m.active;
    let want = [!m.undo[a].is_empty(), !m.redo[a].is_empty(), m.undo[a].is_empty() && !m.redo[a].is_empty()];
    if s.history != want {
        return Err(format!("the toolbar shows Undo, Redo, Undo's place: {:?}, expected {want:?}", s.history));
    }
    if let Some(e) = &rt.state.edit.error {
        return Err(format!("an action failed: {e}"));
    }
    crate::ui_geometry::require_clean(rt, "markup-ux")?;
    Ok(())
}

/// A 3 x 2 PNG to make a watermark from.
fn logo() -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    {
        let mut e = png::Encoder::new(&mut bytes, 3, 2);
        e.set_color(png::ColorType::Rgb);
        let mut w = e.write_header().map_err(|e| Failure::assert("png", e.to_string()))?;
        w.write_image_data(&[200, 0, 0, 0, 120, 0, 0, 0, 200, 0, 0, 0, 90, 90, 90, 250, 250, 250]).map_err(|e| Failure::assert("png", e.to_string()))?;
    }
    Ok(bytes)
}

pub(super) struct MarkupUxHost;

impl Host for MarkupUxHost {
    type App = super::Desktop;
    type Action = (Action, Model);
    /// The picked box's font after `PickBox`.
    type Reply = Option<u8>;
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<super::Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        for (i, n) in NAMES.iter().enumerate() {
            common::ok(HOST, std::fs::write(dir.join(n), pdf(i)))?;
        }
        common::ok(HOST, std::fs::write(dir.join(LOGO), logo()?))?;
        common::ok(HOST, std::fs::write(dir.join(BROKEN), b"not a picture"))?;
        common::ok(HOST, std::fs::write(dir.join(DUP_HL), dup_hl_pdf()))?;
        common::ok(HOST, std::fs::write(dir.join("marks.pdf"), pdf(1)))?;
        let view_bug = ctx.bug.as_deref().filter(|b| *b == BUG_PILL_CORNERS).map(str::to_string);
        let desktop = super::Desktop::start_with_bug(dir.clone(), view_bug)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                SYSTEM.with(|s| *s.borrow_mut() = None);
                // The toolbar without its words, as people set it: every tool fits, Stamp and its
                // library's ▾ among them, at the window's width.
                rt.state.hide_labels = true;
                for n in NAMES {
                    rt.state.open_path(dir.join(n));
                }
                rt.state.activate(0);
                settle(rt);
                independent_marks(rt, &dir)?;
                rt.state.activate(0);
                settle(rt);
                Ok(Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(&self, app: &mut super::Desktop, (action, m): Self::Action, ctx: &HostCtx) -> Result<Option<u8>, Failure> {
        let planted = ctx.bug.as_deref() == Some(BUG);
        let drops_typing = ctx.bug.as_deref() == Some(BUG_REDO_TYPING);
        let cancels = ctx.bug.as_deref() == Some(BUG_WATERMARK);
        let planted_stamp = ctx.bug.as_deref() == Some(BUG_STAMP_PRESSED);
        let stale_picked = ctx.bug.as_deref() == Some(BUG_STALE_PICKED);
        let double_click_bug = ctx.bug.as_deref() == Some(BUG_DOUBLE_CLICK);
        let dir = app.dir.clone();
        *PICKED_FONT.lock().unwrap_or_else(|e| e.into_inner()) = None;
        app.run(move |rt| {
            perform(rt, action, &m, &dir, planted, drops_typing, cancels, planted_stamp, stale_picked, double_click_bug)?;
            check(rt, &m)?;
            Ok(Snap::default())
        })
        .map_err(|e| Failure::assert(format!("{HOST}/{action:?}"), e))?;
        Ok(*PICKED_FONT.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub(super) struct MarkupUx;

impl Test for MarkupUx {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Text boxes drawn, fitted, in their fonts, copied and pasted across documents; double-click word selection in an open text box through the right-click typing menu and declined text drops; the toolbar's Undo and Redo, also while a box is typed in; stamps put down with Return and repeated on every page; image watermarks from the Watermark dialog's file picker; the pages scrolling at their edge while dragging".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MarkupUxHost)
    }

    fn state(&self) -> Model {
        Model { picked: Some(Picked::Nothing), ..Default::default() }
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m = &*w.state;
        let a = m.active;
        let mut c = vec![
            Choice::exact(Switch).weight(2),
            Choice::exact(Foreign),
            Choice::exact(Stamp { keys: false }).weight(2),
            Choice::exact(Stamp { keys: true }).weight(2),
            Choice::exact(StampAll { slider: false }),
            Choice::exact(StampAll { slider: true }),
            Choice::exact(WatermarkImage { bad: false, behind: false }),
            Choice::exact(WatermarkImage { bad: true, behind: true }),
            Choice::exact(EdgeRedact { depth: 30, fast: false }),
            Choice::exact(EdgeRedact { depth: -6, fast: true }),
            Choice::exact(DuplicateClosePick { recolor: false }).weight(2),
            Choice::exact(DuplicateClosePick { recolor: true }).weight(2),
            Choice::exact(AnnotationPillCorners { rect: false }).weight(2),
            Choice::exact(AnnotationPillCorners { rect: true }).weight(2),
            // No modal dialog is left open between steps, so the active page is ready for the
            // real Add-text double-click flow.
            Choice::exact(DoubleClickTextBoxWord).weight(10),
        ];
        for drag in 0..3 {
            c.push(Choice::exact(TextBox { drag, long: drag == 2 }).weight(2));
            c.push(Choice::exact(TextBox { drag, long: drag != 2 }));
        }
        for depth in [-30, -8, 0, 12, 40, 90, 120] {
            c.push(Choice::exact(EdgeSelect { down: true, depth, back: depth % 3 == 0, fast: depth < 20 }));
            c.push(Choice::exact(EdgeSelect { down: false, depth, back: depth > 0, fast: depth % 2 == 0 }));
        }
        if m.docs[a].boxes > 0 {
            c.push(Choice::exact(PickBox).weight(3));
        }
        if m.picked == Some(Picked::Box) {
            c.push(Choice::exact(Copy).weight(4));
        }
        if m.clip {
            c.push(Choice::exact(Paste).weight(4));
        }
        if m.picked == Some(Picked::Stamp) {
            c.push(Choice::exact(Repeat).weight(3));
        }
        // Add text's ▾ edits a picked box: only with none picked here.
        if matches!(m.picked, Some(Picked::Nothing | Picked::Stamp)) {
            for font in 0..FONTS.len() as u8 {
                c.push(Choice::exact(ToolFont { font }));
            }
        }
        if m.picked == Some(Picked::Box) && m.picked_font.is_some() {
            for font in 0..FONTS.len() as u8 {
                c.push(Choice::exact(Refont { font }).weight(2));
            }
        }
        if !m.undo[a].is_empty() {
            c.push(Choice::exact(Undo { button: true }).weight(2));
            c.push(Choice::exact(Undo { button: false }));
            c.push(Choice::exact(TypeThen { redo: false }));
        }
        if !m.redo[a].is_empty() {
            c.push(Choice::exact(Redo { button: true }));
            c.push(Choice::exact(Redo { button: false }));
            c.push(Choice::exact(TypeThen { redo: true }));
        }
        c
    }

    fn reply(&self, w: &mut World<'_, Model>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let (a, _): (Action, Value) = sent.decode()?;
        if a == Action::PickBox {
            w.state.picked_font = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        }
        Ok(())
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        use Action::*;
        let m = &mut *w.state;
        let a = m.active;
        let pages = PAGES[a];
        match action {
            Switch => {
                m.active = 1 - a;
                m.picked = None;
            }
            TextBox { .. } => m.new_box(m.tool_font),
            // Its font comes back in the reply.
            PickBox => {
                m.picked = Some(Picked::Box);
                m.picked_font = None;
            }
            Copy => {
                m.clip = true;
                m.sys = Sys::Ours;
                m.clip_font = m.picked_font;
            }
            Foreign => m.sys = Sys::Foreign,
            // Only while the system's clipboard holds the box's words; else it's let go of
            // (and nothing else is on the clipboard for an image to paste).
            // The pasted box keeps the copied one's font.
            Paste if m.sys == Sys::Ours => {
                let f = m.clip_font.ok_or_else(|| Failure::assert("paste-font", "the copied box's font isn't known"))?;
                m.new_box(f);
            }
            Paste => m.clip = false,
            Undo { .. } => m.step(true)?,
            Redo { .. } => m.step(false)?,
            // Add text's Font, then the tool put down: what it let go of can't be told.
            ToolFont { font } => {
                m.tool_font = font;
                m.picked = None;
            }
            // Another font is an edit; the same one isn't. Boxes to come take it too.
            Refont { font } => {
                let old = m.picked_font.ok_or_else(|| Failure::assert("refont-font", "the picked box's font isn't known"))?;
                if old != font {
                    m.edit(|d| {
                        d.fonts[old as usize] -= 1;
                        d.fonts[font as usize] += 1;
                    });
                }
                m.picked_font = Some(font);
                m.tool_font = font;
            }
            // Undo keeps the words as an edit and takes it back.
            TypeThen { redo: false } => {
                m.new_box(m.tool_font);
                m.step(true)?;
            }
            // Redo keeps them as a new edit, which leaves nothing to redo: the box stays picked.
            TypeThen { redo: true } => m.new_box(m.tool_font),
            Stamp { .. } => {
                m.edit(|d| d.stamps += 1);
                m.picked = Some(Picked::Stamp);
            }
            Repeat => m.edit(|d| d.stamps += pages - 1),
            // The library lets go of what's picked (another tool's start).
            StampAll { .. } => {
                let image = m.image_mode;
                m.edit(|d| {
                    if image {
                        d.images += pages;
                    }
                });
                m.picked = Some(Picked::Nothing);
            }
            WatermarkImage { .. } => {
                m.edit(|d| d.images += pages);
                m.image_mode = true;
                m.picked = Some(Picked::Nothing);
            }
            // Returning to the start window point after edge-scrolling can release over a placed box
            // with an empty text selection (picking it), so leave `picked` unconstrained there.
            EdgeSelect { back: true, .. } => m.picked = None,
            // The Add-text tool arms and opens a box on the page, clearing what was picked; the
            // temporary box is emptied and closed without an edit.
            DoubleClickTextBoxWord => {
                m.picked = Some(Picked::Nothing);
                m.picked_font = None;
            }
            // A press on the pages, off anything placed, lets go of what was picked.
            EdgeSelect { back: false, .. } | EdgeRedact { .. } | DuplicateClosePick { .. } | AnnotationPillCorners { .. } => m.picked = Some(Picked::Nothing),
        }
        let after = w.state.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
