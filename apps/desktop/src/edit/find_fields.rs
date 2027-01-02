//! Find form fields: a form that has no fields gets them. Its blanks (`reader_export::blanks`:
//! empty cells, lines to write on, boxes to tick) are found on a worker and shown on the pages to
//! look over, a click leaving one out; the pill at the foot adds the rest as fields, one edit, and
//! the first is ready to type in.

use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_core::CancelToken;
use reader_i18n::t;
use reader_ops::edit::Op;
use reader_ops::edit::form_author::{FieldKindSpec, FieldSpec};
use rune::time::Instant;
use rune::{Color, Cursor, El, Tx, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use std::cell::RefCell;
#[cfg(feature = "threads")]
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

/// How long "No blanks found" stays, unless the pointer rests on it.
const NOTE_LIFE: Duration = Duration::from_secs(4);
/// Below this page width the pill leaves out how to leave one out.
const NARROW: f32 = 560.0;
/// How long "Looking for blanks" waits before showing, so a fast scan doesn't flash it.
const PILL_DELAY: Duration = Duration::from_millis(150);
/// How long a browser scan runs between frames before yielding.
#[cfg(not(feature = "threads"))]
const CHUNK: Duration = Duration::from_millis(8);

thread_local! {
    /// The note's time left, kept outside `State` so its `Tween` survives frames.
    static NOTE: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

/// A scan without threads (the browser): the document and its edits, where the pages are up to,
/// and the blanks found so far.
#[cfg(not(feature = "threads"))]
struct Scan {
    doc: reader_core::Document,
    edit: reader_ops::edit::EditDoc,
    next: usize,
    blanks: Vec<reader_export::Blank>,
}

struct Review {
    /// The document as it was read (`Document::id`): another edit, or another tab, ends the review.
    doc: u64,
    cancel: CancelToken,
    /// When the search started: the waiting pill appears only after `PILL_DELAY`.
    started: Instant,
    /// Whether the waiting pill has appeared.
    pill_shown: bool,
    /// Until the worker answers.
    #[cfg(feature = "threads")]
    finding: Option<Receiver<Result<Vec<FieldSpec>, String>>>,
    /// On the browser, the scan's place; advanced a chunk a frame in `poll`.
    #[cfg(not(feature = "threads"))]
    scan: Option<Scan>,
    /// The fields the blanks would be, each with whether it's kept.
    found: Vec<(FieldSpec, bool)>,
}

impl Drop for Review {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Default)]
pub struct State {
    review: Option<Review>,
    /// Nothing found, on which document, since when.
    none: Option<(u64, Instant)>,
    /// What failed, on which document, and the engine's words.
    failed: Option<(u64, &'static str, String)>,
    why_shown: bool,
    /// The document the fields were just added to (`Document::id`), and whether the first field has
    /// taken the keyboard since focus lands a frame after the add.
    added: Option<(u64, bool)>,
}

fn review(s: &App) -> Option<&Review> {
    let doc = s.tab()?.doc.as_ref()?.id();
    s.edit.ff.review.as_ref().filter(|r| r.doc == doc)
}

/// The blanks are being looked for or looked over: the pages take clicks for nothing else.
pub fn active(s: &App) -> bool {
    review(s).is_some()
}

/// There are fields to add (Enter adds them).
pub fn ready(s: &App) -> bool {
    review(s).is_some_and(|r| r.found.iter().any(|f| f.1))
}

/// Whether the review is still scanning.
fn still_finding(r: &Review) -> bool {
    #[cfg(feature = "threads")]
    {
        r.finding.is_some()
    }
    #[cfg(not(feature = "threads"))]
    {
        r.scan.is_some()
    }
}

pub fn close(s: &mut App) {
    s.edit.ff.review = None;
}

pub fn open(s: &mut App, tx: &mut Tx) {
    // A field being filled keeps what's typed, and is one of the form's as it's read.
    if active(s) || !super::forms::leave_focused(s) {
        return;
    }
    crate::reading::leave(s);
    crate::arrange::leave_grid(s);
    if crate::snapshot::active(s) {
        crate::snapshot::close(s);
    }
    if s.edit.cr.on {
        super::crop::close(s);
    }
    super::tool_palette::cancel_placing(s);
    super::measure::close(s);
    super::markup::set_tool(s, super::markup::Tool::Select);
    let Some(doc_id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) else { return };
    let Some(edit_doc) = super::editor(s).map(|ed| ed.doc.clone()) else {
        let why = s.edit.error.take().unwrap_or_default();
        s.edit.ff.failed = Some((doc_id, t::fields_failed(), why));
        return;
    };
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    s.popup = None;
    let cancel = CancelToken::new();
    let started = Instant::now();
    #[cfg(feature = "threads")]
    {
        let (worked_tx, worked_rx) = channel();
        s.edit.ff = State {
            review: Some(Review { doc: doc_id, cancel: cancel.clone(), started, pill_shown: false, finding: Some(worked_rx), found: Vec::new() }),
            ..Default::default()
        };
        let spawned = crate::background::spawn("form-blanks", move || {
            let found = (0..doc.page_count()).map(|p| reader_export::blanks(&doc, p, &cancel)).collect::<reader_core::Result<Vec<_>>>();
            let answer = found
                .map(|b| {
                    let blanks = b.concat();
                    let fields = reader_ops::edit::forms::fields(&edit_doc);
                    let rotate = reader_ops::edit::page_rotations(&edit_doc, blanks.iter().map(|b| b.page));
                    reader_export::blank_fields(&blanks, &fields, &rotate)
                })
                .map_err(|e| e.to_string());
            let _ = worked_tx.send(answer);
            crate::boot::wake();
        });
        if let Err(e) = spawned {
            close(s);
            s.edit.ff.failed = Some((doc_id, t::fields_failed(), e.to_string()));
            crate::boot::wake();
            return;
        }
    }
    #[cfg(not(feature = "threads"))]
    {
        s.edit.ff = State {
            review: Some(Review {
                doc: doc_id,
                cancel,
                started,
                pill_shown: false,
                scan: Some(Scan { doc, edit: edit_doc, next: 0, blanks: Vec::new() }),
                found: Vec::new(),
            }),
            ..Default::default()
        };
        tx.wake_after(Duration::from_millis(1));
    }
    tx.wake_after(PILL_DELAY);
}

/// The scan's next chunk on a build without threads (the browser), yielding between frames so
/// the page keeps painting and Cancel works. `Some` when the scan finished, failed or was
/// cancelled.
#[cfg(not(feature = "threads"))]
fn advance_scan(s: &mut App, tx: &mut Tx) -> Option<Result<Vec<FieldSpec>, String>> {
    let r = s.edit.ff.review.as_mut()?;
    let cancel = r.cancel.clone();
    let done = {
        let scan = r.scan.as_mut()?;
        let total = scan.doc.page_count();
        let start = Instant::now();
        let mut failed = None;
        // Always at least one page a tick; more while the time fits, so a page's work never
        // holds a frame long.
        while scan.next < total {
            if cancel.is_cancelled() {
                failed = Some(String::new());
                break;
            }
            match reader_export::blanks(&scan.doc, scan.next, &cancel) {
                Ok(b) => scan.blanks.extend(b),
                Err(e) => {
                    failed = Some(e.to_string());
                    break;
                }
            }
            scan.next += 1;
            if start.elapsed() >= CHUNK {
                break;
            }
        }
        if let Some(why) = failed {
            Some(Err(why))
        } else if scan.next >= total {
            let fields = reader_ops::edit::forms::fields(&scan.edit);
            let rotate = reader_ops::edit::page_rotations(&scan.edit, scan.blanks.iter().map(|b| b.page));
            Some(Ok(reader_export::blank_fields(&scan.blanks, &fields, &rotate)))
        } else {
            None
        }
    };
    match done {
        Some(result) => {
            r.scan = None;
            Some(result)
        }
        None => {
            tx.wake_after(Duration::from_millis(1));
            None
        }
    }
}

/// Take the worker's answer (or the finished browser scan): show the blanks, or say none were
/// found, or say why it failed. True when the view changed.
fn finish(s: &mut App, tx: &mut Tx, result: Result<Vec<FieldSpec>, String>) -> bool {
    let Some(doc) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) else {
        close(s);
        return true;
    };
    if !s.edit.ff.review.as_ref().is_some_and(|r| r.doc == doc) {
        return false;
    }
    match result {
        Ok(found) if found.is_empty() => {
            close(s);
            s.edit.ff.none = Some((doc, Instant::now()));
            tx.wake_after(NOTE_LIFE);
        }
        Ok(found) => {
            let page = found[0].page;
            // Where the first are, when none is in view.
            let (view, top) = (s.viewport[1], s.tab().map(|t| t.view.scroll[1]).unwrap_or_default());
            let seen = s.tab().is_some_and(|t| {
                let pages = t.view.layout.range(top, top + view);
                found.iter().any(|f| pages.contains(&f.page))
            });
            if let Some(r) = s.edit.ff.review.as_mut() {
                #[cfg(feature = "threads")]
                {
                    r.finding = None;
                }
                #[cfg(not(feature = "threads"))]
                {
                    r.scan = None;
                }
                r.found = found.into_iter().map(|f| (f, true)).collect();
            }
            if !seen {
                crate::nav::jump(s, |s| s.go_to_page(page, None));
            }
        }
        Err(why) => {
            close(s);
            s.edit.ff.failed = Some((doc, t::fields_failed(), why));
        }
    }
    true
}

/// The worker's answer (or the browser's next chunk), the note's end and the waiting pill's
/// timer. True when the view changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    // The fields were just added: focus lands a frame after the add, so wait for it once, then
    // end this when focus leaves, the text changes or the document does.
    if let Some((added, focused)) = s.edit.ff.added {
        let same = s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.id() == added);
        if !same || !s.edit.fm.text.text.is_empty() {
            s.edit.ff.added = None;
        } else {
            let on = super::forms::keyboard_on(s, tx);
            if on && !focused {
                s.edit.ff.added = Some((added, true));
            } else if !on && focused {
                s.edit.ff.added = None;
            }
        }
    }
    // Another document in view, or this one edited.
    if s.edit.ff.review.is_some() && !active(s) {
        close(s);
        return true;
    }
    #[cfg(feature = "threads")]
    {
        let received = s.edit.ff.review.as_ref().and_then(|r| r.finding.as_ref().map(Receiver::try_recv));
        match received {
            Some(Ok(result)) => changed |= finish(s, tx, result),
            Some(Err(TryRecvError::Disconnected)) => changed |= finish(s, tx, Err(String::new())),
            Some(Err(TryRecvError::Empty)) | None => {}
        }
    }
    #[cfg(not(feature = "threads"))]
    {
        if let Some(result) = advance_scan(s, tx) {
            changed |= finish(s, tx, result);
        }
    }
    // The note's end, and its wake while it has time left.
    if let Some((_, at)) = s.edit.ff.none {
        let now = Instant::now();
        let (until, expired) = note_time(at, |c| (c.until, c.until.is_some_and(|u| now >= u)));
        if expired {
            s.edit.ff.none = None;
            changed = true;
        } else if let Some(until) = until {
            tx.wake_after(until.saturating_duration_since(now));
        }
    }
    // Waiting for blanks shows the pill only once the search has taken a moment.
    if let Some(r) = s.edit.ff.review.as_mut()
        && still_finding(r)
        && !r.pill_shown
    {
        let elapsed = r.started.elapsed();
        if elapsed >= PILL_DELAY {
            r.pill_shown = true;
            changed = true;
        } else {
            tx.wake_after(PILL_DELAY - elapsed);
        }
    }
    changed
}

/// The note's countdown, started at `at`.
fn note_time<R>(at: Instant, f: impl FnOnce(&mut Countdown) -> R) -> R {
    NOTE.with(|n| {
        let mut n = n.borrow_mut();
        if n.as_ref().is_none_or(|(since, _)| *since != at) {
            *n = Some((at, Countdown::new(NOTE_LIFE, at)));
        }
        f(&mut n.as_mut().expect("just set").1)
    })
}

/// Add the kept ones, and type in the first. If adding fails the review stays as it was.
pub fn add(s: &mut App, tx: &mut Tx) {
    if !ready(s) {
        return;
    }
    let Some(doc_id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) else { return };
    let Some(specs) = s.edit.ff.review.as_ref().filter(|r| r.doc == doc_id).map(|r| {
        r.found.iter().filter(|f| f.1).map(|f| f.0.clone()).collect::<Vec<FieldSpec>>()
    }) else {
        return;
    };
    if specs.is_empty() {
        return;
    }
    let first = specs[0].name.clone();
    if super::apply(s, Op::AddFields { specs }).is_none() {
        s.edit.ff.failed = Some((doc_id, t::fields_add_failed(), s.edit.error.take().unwrap_or_default()));
        return;
    }
    s.edit.ff.review = None;
    // The edit replaced the shown document with its preview: its id is the one the new field's
    // focus lives under.
    s.edit.ff.added = s.tab().and_then(|t| t.doc.as_ref()).map(|d| (d.id(), false));
    super::forms::focus_named(s, &first, tx);
}

/// Undo took the fields back (or another edit did): the page's Undo is the page's again.
pub fn clear_added(s: &mut App) {
    s.edit.ff.added = None;
}

/// The fields were just added and nothing typed yet: undo takes them back, though the first field
/// has the keys.
pub fn fresh(s: &App, tx: &Tx) -> bool {
    s.edit.ff.added.is_some_and(|(added, _)| s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.id() == added)) && s.edit.fm.text.text.is_empty() && super::forms::keyboard_on(s, tx)
}

/// The blanks on page `i` at zoom `z`: those kept washed in the accent, those left out a faint
/// outline.
pub fn overlay(s: &App, i: usize, z: f32, paper: &Kit, e: El) -> El {
    let Some(r) = review(s) else { return e };
    let accent = paper.c.bg_accent;
    e.children(r.found.iter().enumerate().filter(|(_, (f, _))| f.page == i).map(|(n, (f, kept))| {
        let [x0, y0, x1, y1] = f.rect.map(|v| v as f32 * z);
        // A tick's box as it's printed; its own edge shows around it.
        let radius = if matches!(f.kind, FieldKindSpec::Check { .. }) { 1.0 } else { 2.0 };
        let b = el()
            .key(format!("blank-{n}"))
            .role("checkbox")
            .label(f.label.clone().unwrap_or_else(|| f.name.clone()))
            .checked(*kept)
            .absolute(x0, y0)
            .size(x1 - x0, y1 - y0)
            .radius(radius)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .focus_ring(2.0, 1.0, paper.c.border_focus)
            .focus_ring_radius(radius)
            .on_press(move |s: &mut App| {
                if let Some(f) = s.edit.ff.review.as_mut().and_then(|r| r.found.get_mut(n)) {
                    f.1 = !f.1;
                }
            });
        if *kept {
            b.fill(Color { a: 0.18, ..accent }).border(1.0, Color { a: 0.75, ..accent }).hover_fill(Color { a: 0.30, ..accent })
        } else {
            b.border(1.0, paper.c.border_base).hover_fill(Color { a: 0.10, ..accent })
        }
    }))
}

/// The pill at the foot of the pages: how many, Cancel, and the button that adds them.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let r = review(s)?;
    let searching = still_finding(r);
    if searching && r.started.elapsed() < PILL_DELAY {
        return None;
    }
    let ck = chrome::capsule_kit(k.dark);
    let kept = r.found.iter().filter(|f| f.1).count() as u64;
    let words = if searching {
        t::fields_finding().to_string()
    } else if s.canvas[0] < NARROW {
        t::fields_found(r.found.len() as u64)
    } else {
        format!("{} · {}", t::fields_found(r.found.len() as u64), t::fields_leave_out())
    };
    let cancel = Button::new(t::cancel())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .on_press(close)
        .build(ck)
        .key("fields-cancel")
        .preserve_focus_on_press(true);
    let add = (kept > 0).then(|| {
        Button::new(t::fields_add(kept))
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Large)
            .on_press(add)
            .build(ck)
            .key("fields-add")
            .preserve_focus_on_press(true)
    });
    let capsule = row()
        .key("fields-pill")
        .role("toolbar")
        .label(t::find_form_fields())
        .min_h(44.0)
        .padding(8.0)
        .gaps(4.0, 2.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(22.0)
        .fill(ck.c.bg_base)
        .border(1.0, ck.c.border_base)
        .hit()
        .child(
            text(words).key("fields-words").role("status").font(ck.ty.small_medium.features(chrome::TNUM)).color(ck.c.text_muted).px(8.0).shrink().min_w(0.0),
        )
        .child(cancel)
        .children(add);
    Some(
        row()
            .key("fields-pill-bar")
            .pin(Some(chrome::INSET), None, Some(chrome::INSET), Some(20.0))
            .justify_center()
            .child(k.elevate(capsule, &k.elevation.floating)),
    )
}

/// Nothing found: a note that leaves on its own.
pub fn note(s: &App, k: &Kit) -> Option<El> {
    let doc = s.tab()?.doc.as_ref()?.id();
    let (at_doc, at) = s.edit.ff.none?;
    if at_doc != doc {
        return None;
    }
    let words = t::fields_none();
    let widest = rune::text::measure(words, &[], k.ty.small_medium, None).0.ceil() + 24.0;
    let avail = if s.canvas[0] > 0.0 { (s.canvas[0] - 32.0).max(0.0) } else { f32::INFINITY };
    let w = widest.min(avail.max(48.0));
    let line = note_time(at, |c| c.line("fields-note-time", w, 14.0, k));
    let p = row()
        .key("fields-note")
        .role("status")
        .w(w)
        .min_h(28.0)
        .px(12.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .center()
        .fill(k.c.bg_base)
        .child(text(words).font(k.ty.small_medium).color(k.c.text_muted).wrap().shrink().min_w(0.0))
        .child(line)
        .on_hover_change(move |_: &mut App, over: bool, tx: &mut Tx| note_time(at, |c| c.hover(over, tx)));
    Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let doc = s.tab()?.doc.as_ref()?.id();
    let (failed_doc, title, why) = s.edit.ff.failed.clone()?;
    if failed_doc != doc {
        return None;
    }
    let details = (!why.is_empty()).then_some(chrome::Details { why, shown: s.edit.ff.why_shown, toggle: |s: &mut App| s.edit.ff.why_shown = !s.edit.ff.why_shown });
    Some(chrome::error_pill(chrome::Failed { key: "fields-error", title: title.into(), about: None, fix: None, details, close: |s| s.edit.ff.failed = None }, k))
}
