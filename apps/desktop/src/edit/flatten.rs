//! Flatten forms and markup into the page. The chosen fields and annotations become page content
//! (one `Op::Flatten`, undone with the other edits and saved with the file). The dialog asks which
//! to flatten, warns when scripts or signatures would stop working, and a short hint pill says
//! what was flattened.

use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_i18n::t;
use reader_ops::edit::{Op, form_author, forms};
use rune::time::Instant;
use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit};
use std::cell::RefCell;
use std::time::Duration;

/// How long the done hint pill stays, unless the pointer rests on it.
const SHOWN: Duration = Duration::from_secs(4);

thread_local! {
    /// The running countdown of the done hint. Kept outside `State` so its `Tween` survives
    /// frames and hover can pause it.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct State {
    pub open: bool,
    pub forms: bool,
    pub markup: bool,
    pub form_count: usize,
    pub markup_count: usize,
    pub has_scripts: bool,
    pub signed: bool,
    pub error: Option<String>,
    pub done: Option<(String, Instant)>,
}

/// Whether the active tab has anything flattenable: a form, form fields, or an opened editor /
/// the document itself with form widgets or markup annotations.
pub fn can_flatten(s: &App) -> bool {
    let Some(tab) = s.tab() else { return false };
    let Some(doc) = tab.doc.as_ref() else { return false };
    if doc.info().has_form || !tab.edit.fields.is_empty() {
        return true;
    }
    if let Some(ed) = tab.edit.editor.as_ref() {
        return form_author::count_form_widgets(&ed.doc) > 0 || form_author::count_flattenable_annotations(&ed.doc) > 0;
    }
    // Before the editor is opened: the document's annotations are already cached per page by the
    // core, so a page with a flattenable annotation makes the command available.
    (0..doc.page_count()).any(|p| doc.annots(p).iter().any(|a| !matches!(a.subtype.as_str(), "Widget" | "Link" | "Popup")))
}

/// Open the flatten dialog for the active document, if it has any form widgets or annotations.
pub fn open(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    let Some(ed) = super::editor(s) else { return };
    let form_count = form_author::count_form_widgets(&ed.doc);
    let markup_count = form_author::count_flattenable_annotations(&ed.doc);
    if form_count == 0 && markup_count == 0 {
        return;
    }
    let signed = forms::certification(&ed.doc).is_some() || ed.doc.signatures() > 0;
    let has_scripts = s.tab().is_some_and(|t| t.js.present);
    close(s);
    s.popup = None;
    let st = &mut s.edit.fl;
    st.forms = form_count > 0;
    st.markup = markup_count > 0;
    st.form_count = form_count;
    st.markup_count = markup_count;
    st.has_scripts = has_scripts;
    st.signed = signed;
    st.error = None;
    st.open = true;
}

pub fn close(s: &mut App) {
    let st = &mut s.edit.fl;
    st.open = false;
    st.error = None;
    st.done = None;
    HINT.with(|h| *h.borrow_mut() = None);
}

/// Flatten what's checked. Commits any active form input first, then applies one undoable edit.
pub fn apply(s: &mut App) {
    let (forms_sel, markup_sel, form_count, markup_count) = {
        let st = &s.edit.fl;
        (st.forms, st.markup, st.form_count, st.markup_count)
    };
    if !forms_sel && !markup_sel {
        s.edit.fl.error = Some(t::flatten_choose_one().to_string());
        return;
    }
    super::forms::commit(s);
    let op = Op::Flatten { forms: forms_sel, annotations: markup_sel, pages: None };
    if super::apply(s, op).is_some() {
        let msg = match (forms_sel, markup_sel) {
            (true, true) => t::flatten_done_both(form_count as u64, markup_count as u64),
            (true, false) => t::flatten_done_forms(form_count as u64),
            (false, true) => t::flatten_done_markup(markup_count as u64),
            (false, false) => unreachable!(),
        };
        close(s);
        s.edit.fl.done = Some((msg, Instant::now()));
    } else {
        s.edit.fl.error = s.edit.error.clone();
    }
}

/// The flatten dialog, while open.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.fl;
    if !st.open {
        return;
    }
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let mut body = col().w_full().px(16.0).gap(12.0);
    let both = st.form_count > 0 && st.markup_count > 0;
    if both {
        let label = t::flatten_forms_check(st.form_count as u64);
        let shown = label.clone();
        body = body.child(
            Checkbox::new(st.forms)
                .label(label)
                .label_with(move |font, ink| text(shown).font(font.features(chrome::TNUM)).color(ink))
                .on_toggle(|s: &mut App| {
                    let st = &mut s.edit.fl;
                    st.forms = !st.forms;
                    st.error = None;
                })
                .build(k)
                .key("flatten-forms"),
        );
        let label = t::flatten_markup_check(st.markup_count as u64);
        let shown = label.clone();
        body = body.child(
            Checkbox::new(st.markup)
                .label(label)
                .label_with(move |font, ink| text(shown).font(font.features(chrome::TNUM)).color(ink))
                .on_toggle(|s: &mut App| {
                    let st = &mut s.edit.fl;
                    st.markup = !st.markup;
                    st.error = None;
                })
                .build(k)
                .key("flatten-markup"),
        );
    } else if st.form_count > 0 {
        body = body.child(
            text(t::flatten_forms_check(st.form_count as u64))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .key("flatten-forms-summary"),
        );
    } else if st.markup_count > 0 {
        body = body.child(
            text(t::flatten_markup_check(st.markup_count as u64))
                .font(k.ty.small)
                .color(k.c.text_muted)
                .key("flatten-markup-summary"),
        );
    }
    if st.has_scripts {
        body = body.child(text(t::flatten_scripts_warn()).font(k.ty.small).color(k.c.warning.fg).wrap().w_full().key("flatten-scripts-warn"));
    }
    if st.signed {
        body = body.child(text(t::flatten_signed_warn()).font(k.ty.small).color(k.c.warning.fg).wrap().w_full().key("flatten-signed-warn"));
    }
    if let Some(e) = &st.error {
        body = body.child(chrome::inline_error("flatten-error", e.clone(), k).w_full());
    }
    let label = match (st.forms, st.markup) {
        (true, true) => t::flatten_btn_both(),
        (true, false) => t::flatten_btn_forms(),
        (false, true) => t::flatten_btn_markup(),
        (false, false) if st.form_count > 0 && st.markup_count > 0 => t::flatten_btn_both(),
        (false, false) if st.form_count > 0 => t::flatten_btn_forms(),
        (false, false) => t::flatten_btn_markup(),
    };
    let actions = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .justify_end()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("flatten-cancel"))
        .child(Button::new(label).variant(ButtonVariant::Submit).on_press(apply).build(k).key("flatten-ok"));
    let title = if st.form_count > 0 && st.markup_count > 0 {
        t::flatten_title(name)
    } else if st.form_count > 0 {
        t::flatten_title_forms(name)
    } else {
        t::flatten_title_markup(name)
    };
    Dialog::new("flatten", title)
        .close_button(false)
        .description(t::flatten_about())
        .width(480.0)
        .fit()
        .open(true)
        .on_close(close)
        .child(body)
        .child(actions)
        .build(k, layer);
}

/// The neutral hint pill after flattening, with its time left along the foot; hover pauses it.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let (words, started) = s.edit.fl.done.as_ref()?;
    let started = *started;
    let width = rune::text::measure(words, &[], k.ty.small_medium, None).0.ceil() + 20.0;
    let line = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(SHOWN, started)));
        }
        h.as_ref().expect("hint timer just set").1.line("flatten-pill-time", width, 12.0, k)
    });
    let note = chrome::note("flatten-pill".into(), words, k)
        .role("status")
        .child(line)
        .on_hover_change(|s: &mut App, over: bool, tx: &mut Tx| {
            let Some(started) = s.edit.fl.done.as_ref().map(|(_, at)| *at) else { return };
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
    Some(chrome::lifted(note, k).key("flatten-pill-row").pin(Some(chrome::INSET), None, Some(chrome::INSET), Some(20.0)))
}

/// Drop the done hint once its 4 seconds are up (or paused by hover); true when it changed.
pub fn poll(s: &mut App) -> bool {
    let Some(started) = s.edit.fl.done.as_ref().map(|(_, at)| *at) else {
        HINT.with(|h| *h.borrow_mut() = None);
        return false;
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
        s.edit.fl.done = None;
        HINT.with(|h| *h.borrow_mut() = None);
        true
    } else {
        false
    }
}
