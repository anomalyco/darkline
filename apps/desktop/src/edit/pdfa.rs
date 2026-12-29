//! Save as PDF/A: preflight what the archival copy changes or lacks, then write a PDF/A-2b copy
//! where the save sheet says. The preflight runs on the document as edited; the copy is built off
//! the UI thread and written through `files` (memory in the browser), with a hint pill when it
//! lands and an error pill with Try again when it doesn't.

use crate::chrome::DialogActions;
use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_i18n::t;
use reader_ops::edit::pdfa::{self, PdfAPreflight};
use rune::time::Instant;
use rune::{El, FileDialogOptions, ScrollSpec, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Kit};
use rune_theme_opencode::icons as ic;
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long the done hint pill stays, unless the pointer rests on it.
const SHOWN: Duration = Duration::from_secs(4);

thread_local! {
    /// The running countdown of the done hint. Kept outside `State` so its `Tween` survives
    /// frames and hover can pause it.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

type SaveResult = Result<(Vec<u8>, Vec<String>), String>;

enum Running {
    /// Building the PDF/A bytes off the UI thread, for the chosen target.
    Generate { rx: Receiver<SaveResult>, target: crate::files::Target },
    /// The bytes are with `files::write_target` and its callback will report the outcome.
    Write,
}

#[derive(Default)]
pub struct State {
    pub open: bool,
    preflight: Option<PdfAPreflight>,
    running: Option<Running>,
    error: Option<String>,
    done: Option<(String, Instant)>,
    failed: Option<String>,
}

/// Open the PDF/A dialog for the active document, preflighting the document as edited.
pub fn open(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    super::forms::commit(s);
    let Some(pre) = super::editor(s).map(|ed| pdfa::preflight(&ed.doc)) else { return };
    close(s);
    s.popup = None;
    let st = &mut s.edit.pa;
    st.preflight = Some(pre);
    st.open = true;
}

pub fn close(s: &mut App) {
    let st = &mut s.edit.pa;
    st.open = false;
    st.preflight = None;
    st.running = None;
    st.error = None;
    st.done = None;
    st.failed = None;
    HINT.with(|h| *h.borrow_mut() = None);
}

fn dismiss_failed(s: &mut App) {
    s.edit.pa.failed = None;
    s.edit.pa.error = None;
}

/// Run the preflight again after the person installed a missing font.
fn check_again(s: &mut App) {
    let Some(pre) = super::editor(s).map(|ed| pdfa::preflight(&ed.doc)) else { return };
    let st = &mut s.edit.pa;
    st.preflight = Some(pre);
    st.error = None;
}

fn submit(s: &mut App, tx: &mut Tx) {
    if s.edit.pa.running.is_some() {
        return;
    }
    let Some(pre) = &s.edit.pa.preflight else { return };
    if !pre.unembedded_fonts.is_empty() {
        return;
    }
    let stem = s.tab().and_then(|t| t.path.file_stem().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
    let options = FileDialogOptions {
        title: t::save_as_pdfa().into(),
        file_name: Some(format!("{stem} (PDF-A).pdf")),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, |s: &mut App, target, _tx| start(s, target));
}

fn start(s: &mut App, target: crate::files::Target) {
    super::forms::commit(s);
    let Some(ed) = super::editor(s) else { return };
    let doc = ed.doc.clone();
    let (tx, rx) = channel();
    let spawned = crate::background::spawn("pdfa", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        let r = pdfa::save_pdfa_2b_bytes(&doc).map_err(|e| e.to_string());
        let _ = tx.send(r);
        crate::boot::wake();
    });
    let st = &mut s.edit.pa;
    st.error = None;
    st.failed = None;
    st.done = None;
    match spawned {
        Ok(()) => st.running = Some(Running::Generate { rx, target }),
        Err(e) => {
            st.failed = Some(t::pdfa_failed().to_string());
            st.error = Some(e.to_string());
        }
    }
}

fn finish(s: &mut App, name: String, result: Result<(), String>) {
    match result {
        Ok(()) => {
            close(s);
            let st = &mut s.edit.pa;
            st.done = Some((t::pdfa_saved(name), Instant::now()));
            s.mark_dirty();
        }
        Err(e) => {
            close(s);
            let st = &mut s.edit.pa;
            st.failed = Some(t::pdfa_failed().to_string());
            st.error = Some(e);
            s.mark_dirty();
        }
    }
}

/// The worker's outcome, the write it starts, and expired hints. True when anything changed.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    let ready = match s.edit.pa.running.as_ref() {
        Some(Running::Generate { rx, .. }) => rx.try_recv().ok(),
        _ => None,
    };
    if let Some(result) = ready
        && let Some(Running::Generate { target, .. }) = s.edit.pa.running.take()
    {
        match result {
            Ok((bytes, _warnings)) => {
                let name = crate::files::file_name(&target);
                s.edit.pa.running = Some(Running::Write);
                crate::files::write_target(&target, bytes, move |s, result| finish(s, name, result));
            }
            Err(e) => {
                s.edit.pa.running = None;
                s.edit.pa.open = false;
                s.edit.pa.preflight = None;
                s.edit.pa.failed = Some(t::pdfa_failed().to_string());
                s.edit.pa.error = Some(e);
            }
        }
        changed = true;
    }
    let Some(started) = s.edit.pa.done.as_ref().map(|(_, at)| *at) else {
        HINT.with(|h| *h.borrow_mut() = None);
        return changed;
    };
    let now = Instant::now();
    let expired = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(SHOWN, started)));
        }
        h.as_ref().and_then(|(_, c)| c.until).is_some_and(|until| now >= until)
    });
    if expired {
        s.edit.pa.done = None;
        HINT.with(|h| *h.borrow_mut() = None);
        changed = true;
    }
    changed
}

fn row32(key: &str, ok: bool, words: String, k: &Kit) -> El {
    row()
        .key(key)
        .w_full()
        .min_h(32.0)
        .gap(8.0)
        .items_center()
        .child(rune::icon(if ok { &ic::CHECK } else { &ic::CIRCLE_EXCLAMATION }, 16.0).color(if ok { k.c.success.fg } else if k.dark { k.c.warning.fg } else { rune::Color::srgb(0x92400e) }))
        .child(text(words).font(k.ty.small).color(k.c.text_base).wrap_anywhere().grow(1.0).min_w(0.0))
}

/// The PDF/A dialog, while open.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.pa;
    if !st.open {
        return;
    }
    let Some(pre) = &st.preflight else { return };
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let body_h = chrome::dialog_body_h(s, 216.0, 300.0);

    let fact = row()
        .key("pdfa-standard")
        .w_full()
        .min_h(32.0)
        .gap(8.0)
        .items_center()
        .child(text(t::pdfa_standard()).font(k.ty.small).color(k.c.text_muted).w(96.0).wrap_anywhere())
        .child(text(t::pdfa_standard_value()).font(k.ty.small.features(chrome::TNUM)).color(k.c.text_base).wrap_anywhere().grow(1.0).min_w(0.0));

    let missing = !pre.unembedded_fonts.is_empty();
    let fonts = if missing {
        t::pdfa_fonts_missing(pre.unembedded_fonts.len() as u64, pre.unembedded_fonts.join(", "))
    } else if pre.total_fonts == 0 {
        t::pdfa_fonts_none().to_string()
    } else {
        t::pdfa_fonts_ok(pre.total_fonts as u64)
    };
    let mut rows = col().key("pdfa-checklist").w_full().gap(0.0);
    rows = rows.child(row32("pdfa-row-fonts", !missing, fonts, k));
    rows = rows.child(row32(
        "pdfa-row-colour",
        true,
        if pre.has_output_intent { t::pdfa_colour_kept() } else { t::pdfa_colour() }.to_string(),
        k,
    ));
    rows = rows.child(row32("pdfa-row-transparency", true, t::pdfa_transparency().to_string(), k));
    rows = rows.child(row32(
        "pdfa-row-scripts",
        pre.scripts_count == 0,
        if pre.scripts_count > 0 { t::pdfa_scripts_remove(pre.scripts_count as u64) } else { t::pdfa_scripts_none().to_string() },
        k,
    ));
    rows = rows.child(row32(
        "pdfa-row-attachments",
        pre.attachments_count == 0,
        if pre.attachments_count > 0 { t::pdfa_attachments_remove(pre.attachments_count as u64) } else { t::pdfa_attachments_none().to_string() },
        k,
    ));
    if pre.encrypted {
        rows = rows.child(row32("pdfa-row-password", false, t::pdfa_password().to_string(), k));
    }
    rows = rows.child(row32("pdfa-row-metadata", true, t::pdfa_metadata().to_string(), k));

    let mut inner = col().key("pdfa-inner").w_full().gap(8.0).child(fact).child(rows);
    if pre.signed {
        inner = inner.child(
            row()
                .key("pdfa-signed-warn")
                .w_full()
                .gap(8.0)
                .items_start()
                .child(rune::icon(&ic::CIRCLE_EXCLAMATION, 14.0).color(k.c.warning.fg).mt(1.0))
                .child(text(t::pdfa_signed_warn()).font(k.ty.small).color(k.c.warning.fg).wrap().grow(1.0).min_w(0.0)),
        );
    }
    if let Some(e) = &st.error {
        inner = inner.child(chrome::inline_error("pdfa-error", e.clone(), k).w_full());
    }

    let body = col()
        .key("pdfa-body")
        .w_full()
        .px(16.0)
        .gap(10.0)
        .child(col().w_full().h(body_h).min_h(0.0).scroll(ScrollSpec::default()).scroll_edge_fade(16.0).child(inner));

    let busy = st.running.is_some();
    let actions = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .justify_end()
        .flex_wrap()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("pdfa-cancel"))
        .children((!missing).then(|| {
            chrome::busy_button(t::pdfa_btn(), busy, ButtonVariant::Submit, k)
                .on_press(submit)
                .build(k)
                .key("pdfa-ok")
        }))
        .children(missing.then(|| {
            Button::new(t::pdfa_check_again())
                .variant(ButtonVariant::Outline)
                .on_press(check_again)
                .build(k)
                .key("pdfa-check-again")
        }));

    crate::chrome::dialog("pdfa", t::pdfa_title(), Some(t::pdfa_about(name)), k)
        .width(520.0)
        .fit()
        .open(true)
        .on_close(close)
        .child(body)
        .actions(actions)
        .build(k, layer);
}

/// The neutral hint pill after saving, with its time left along the foot; hover pauses it.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let (words, started) = s.edit.pa.done.as_ref()?;
    let started = *started;
    let avail = if s.viewport[0] > 0.0 { (s.viewport[0] - 32.0).max(48.0) } else { f32::INFINITY };
    let width = (rune::text::measure(words, &[], k.ty.small_medium, None).0.ceil() + 20.0).min(avail);
    let line = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(SHOWN, started)));
        }
        h.as_ref().expect("hint timer just set").1.line("pdfa-pill-time", width, 12.0, k)
    });
    let note = chrome::note("pdfa-pill".into(), words, k)
        .role("status")
        .child(line)
        .on_hover_change(|s: &mut App, over: bool, tx: &mut Tx| {
            let Some(started) = s.edit.pa.done.as_ref().map(|(_, at)| *at) else { return };
            HINT.with(|h| {
                let mut h = h.borrow_mut();
                if h.as_ref().is_none_or(|(at, _)| *at != started) {
                    *h = Some((started, Countdown::new(SHOWN, started)));
                }
                if let Some((_, c)) = h.as_mut() {
                    c.hover(over, tx);
                }
            });
        });
    Some(chrome::lifted(note, k).key("pdfa-pill-row").pin(Some(chrome::INSET), None, Some(chrome::INSET), Some(20.0)))
}

fn retry(s: &mut App, tx: &mut Tx) {
    s.edit.pa.failed = None;
    s.edit.pa.error = None;
    open(s, tx);
}

/// A PDF/A save that failed: an error pill with Try again and Close.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.pa.failed.clone()?;
    let fix = chrome::fix("pdfa-retry", t::img_export_try_again(), retry, k);
    Some(chrome::error_pill(
        chrome::Failed {
            key: "pdfa-error-pill",
            title,
            about: None,
            fix: Some(fix),
            details: None,
            close: dismiss_failed,
        },
        k,
    ))
}
