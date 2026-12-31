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
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

/// How long "No blanks found" stays, unless the pointer rests on it.
const NOTE_LIFE: Duration = Duration::from_secs(4);
/// Below this page width the pill leaves out how to leave one out.
const NARROW: f32 = 560.0;

thread_local! {
    /// The note's time left, kept outside `State` so its `Tween` survives frames.
    static NOTE: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

struct Review {
    /// The document as it was read (`Document::id`): another edit, or another tab, ends the review.
    doc: u64,
    cancel: CancelToken,
    /// Until the worker answers.
    finding: Option<Receiver<Result<Vec<FieldSpec>, String>>>,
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
    /// Nothing found, since when.
    none: Option<Instant>,
    /// What failed, and the engine's words.
    failed: Option<(&'static str, String)>,
    why_shown: bool,
    /// The document the fields were just added to (`Document::id`).
    added: Option<u64>,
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

pub fn close(s: &mut App) {
    s.edit.ff.review = None;
}

pub fn open(s: &mut App, _tx: &mut Tx) {
    // A field being filled keeps what's typed, and is one of the form's as it's read.
    if active(s) || !super::forms::leave_focused(s) {
        return;
    }
    if crate::snapshot::active(s) {
        crate::snapshot::close(s);
    }
    if s.edit.cr.on {
        super::crop::close(s);
    }
    super::tool_palette::cancel_placing(s);
    super::measure::close(s);
    super::markup::set_tool(s, super::markup::Tool::Select);
    let Some((fields, rotate)) = super::editor(s).map(|ed| (reader_ops::edit::forms::fields(&ed.doc), reader_ops::edit::page_rotations(&ed.doc))) else { return };
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return };
    s.popup = None;
    let (tx, rx) = channel();
    let cancel = CancelToken::new();
    s.edit.ff = State { review: Some(Review { doc: doc.id(), cancel: cancel.clone(), finding: Some(rx), found: Vec::new() }), ..Default::default() };
    let _ = crate::background::spawn("form-blanks", move || {
        let found = (0..doc.page_count()).map(|p| reader_export::blanks(&doc, p, &cancel)).collect::<reader_core::Result<Vec<_>>>();
        let _ = tx.send(found.map(|b| reader_export::blank_fields(&b.concat(), &fields, &rotate)).map_err(|e| e.to_string()));
        crate::boot::wake();
    });
}

/// The worker's answer, and the note's end. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    // Typed in: undo is the field's from here.
    if s.edit.ff.added.is_some() && !s.edit.fm.text.text.is_empty() {
        s.edit.ff.added = None;
    }
    // Another document in view, or this one edited.
    if s.edit.ff.review.is_some() && !active(s) {
        close(s);
        return true;
    }
    if let Some(at) = s.edit.ff.none
        && note_time(at, |c| c.until.is_some_and(|until| Instant::now() >= until))
    {
        s.edit.ff.none = None;
        return true;
    }
    let Some(r) = s.edit.ff.review.as_mut() else { return false };
    let Some(answer) = r.finding.as_ref().map(Receiver::try_recv) else { return false };
    match answer {
        Err(TryRecvError::Empty) => return false,
        Ok(Ok(found)) if found.is_empty() => {
            close(s);
            s.edit.ff.none = Some(Instant::now());
        }
        Ok(Ok(found)) => {
            r.finding = None;
            r.found = found.into_iter().map(|f| (f, true)).collect();
            let page = r.found[0].0.page;
            // Where the first are, when none is in view.
            let (view, top) = (s.viewport[1], s.tab().map(|t| t.view.scroll[1]).unwrap_or_default());
            let seen = s.tab().is_some_and(|t| {
                let pages = t.view.layout.range(top, top + view);
                s.edit.ff.review.as_ref().is_some_and(|r| r.found.iter().any(|f| pages.contains(&f.0.page)))
            });
            if !seen {
                crate::nav::jump(s, |s| s.go_to_page(page, None));
            }
        }
        Ok(Err(why)) => {
            close(s);
            s.edit.ff.failed = Some((t::fields_failed(), why));
        }
        Err(TryRecvError::Disconnected) => {
            close(s);
            s.edit.ff.failed = Some((t::fields_failed(), String::new()));
        }
    }
    true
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

/// Add the kept ones, and type in the first.
pub fn add(s: &mut App, tx: &mut Tx) {
    if !ready(s) {
        return;
    }
    let Some(mut r) = s.edit.ff.review.take() else { return };
    let specs: Vec<FieldSpec> = std::mem::take(&mut r.found).into_iter().filter(|f| f.1).map(|f| f.0).collect();
    let first = specs[0].name.clone();
    if super::apply(s, Op::AddFields { specs }).is_none() {
        s.edit.ff.failed = Some((t::fields_add_failed(), s.edit.error.take().unwrap_or_default()));
        return;
    }
    s.edit.ff.added = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id());
    super::forms::focus_named(s, &first, tx);
}

/// The fields were just added and nothing typed yet: undo takes them back, though the first field
/// has the keys.
pub fn fresh(s: &App, tx: &Tx) -> bool {
    s.edit.ff.added.is_some_and(|added| s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| d.id() == added)) && s.edit.fm.text.text.is_empty() && super::forms::keyboard_on(s, tx)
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
    let ck = chrome::capsule_kit(k.dark);
    let kept = r.found.iter().filter(|f| f.1).count() as u64;
    let words = if r.finding.is_some() {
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
    let at = s.edit.ff.none?;
    let line = note_time(at, |c| c.line("fields-note-time", 200.0, 14.0, k));
    let p = row()
        .key("fields-note")
        .role("status")
        .w(200.0)
        .min_h(28.0)
        .px(12.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .center()
        .fill(k.c.bg_base)
        .child(text(t::fields_none()).font(k.ty.small_medium).color(k.c.text_muted))
        .child(line)
        .on_hover_change(move |_: &mut App, over: bool, tx: &mut Tx| note_time(at, |c| c.hover(over, tx)));
    Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let (title, why) = s.edit.ff.failed.clone()?;
    let details = (!why.is_empty()).then_some(chrome::Details { why, shown: s.edit.ff.why_shown, toggle: |s: &mut App| s.edit.ff.why_shown = !s.edit.ff.why_shown });
    Some(chrome::error_pill(chrome::Failed { key: "fields-error", title: title.into(), about: None, fix: None, details, close: |s| s.edit.ff.failed = None }, k))
}
