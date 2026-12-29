//! Flatten forms and markup into the page. The chosen fields and annotations become page content
//! (one `Op::Flatten`, undone with the other edits and saved with the file). The dialog asks which
//! to flatten, warns when scripts or signatures would stop working, and a short hint pill says
//! what was flattened.

use crate::chrome::DialogActions;
use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_i18n::t;
use reader_ops::edit::{Op, form_author, forms};
use rune::time::Instant;
use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Kit};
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

/// Cached `can_flatten` answer for one tab state so per-poll menu-bar sync stays O(1).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FlattenCache {
    doc_id: u64,
    /// `Some((state_mark, revision))` while the editor is open, `None` before it opens. Including
    /// `revision` also catches `EditDoc::apply_unrecorded`, which leaves `state_mark` unchanged.
    editor_mark: Option<(u64, u64)>,
    /// Distinguishes a freshly replaced editor (whose counters restart at 0) on the same tab.
    revs: u64,
    /// Layer generation when reading `doc.annots(p)` (before the editor opens), since OCG changes
    /// clear `Document`'s annotation cache; 0 when reading `ed.doc` directly.
    layer_gen: u64,
    has_form: bool,
    value: bool,
}

#[cfg(test)]
thread_local! {
    static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether the active tab has anything flattenable: a form, form fields, or an opened editor /
/// the document itself with form widgets or markup annotations.
pub fn can_flatten(s: &App) -> bool {
    let Some(tab) = s.tab() else { return false };
    let Some(doc) = tab.doc.as_ref() else { return false };
    if !tab.edit.fields.is_empty() {
        return true;
    }
    let doc_id = doc.id();
    let editor_mark = tab.edit.editor.as_ref().map(|ed| (ed.doc.state_mark(), ed.doc.revision()));
    let revs = tab.edit.revs;
    let layer_gen = if editor_mark.is_some() { 0 } else { doc.layer_generation() };
    // `DocInfo::has_form` is immutable for a given `Document` id, so reuse it on a matching doc
    // instead of cloning `DocInfo`'s strings on every macOS menu-bar poll.
    let has_form = match tab.edit.flatten_cache.get() {
        Some(c) if c.doc_id == doc_id => {
            if c.editor_mark == editor_mark && c.revs == revs && c.layer_gen == layer_gen {
                return c.value;
            }
            c.has_form
        }
        _ => doc.info().has_form,
    };
    #[cfg(test)]
    SCANS.with(|n| n.set(n.get() + 1));
    let value = if has_form {
        true
    } else if let Some(ed) = tab.edit.editor.as_ref() {
        form_author::has_form_widgets(&ed.doc) || form_author::has_flattenable_annotations(&ed.doc)
    } else {
        // Before the editor is opened: the document's annotations are already cached per page by
        // the core, so a page with a flattenable annotation makes the command available.
        (0..doc.page_count()).any(|p| doc.annots(p).iter().any(|a| !matches!(a.subtype.as_str(), "Widget" | "Link" | "Popup")))
    };
    tab.edit.flatten_cache.set(Some(FlattenCache { doc_id, editor_mark, revs, layer_gen, has_form, value }));
    value
}

/// A clean editor was just released from `tab`: keep cached `can_flatten` answers valid for the
/// document shown without an editor so the next poll doesn't re-scan every page's annotations.
pub(super) fn on_clean_editor_released(tab: &crate::tab::Tab) {
    let Some(doc) = tab.doc.as_ref() else { return };
    let Some(mut cache) = tab.edit.flatten_cache.get() else { return };
    if cache.doc_id == doc.id() && cache.editor_mark == Some((0, 0)) {
        cache.editor_mark = None;
        cache.layer_gen = doc.layer_generation();
        tab.edit.flatten_cache.set(Some(cache));
    }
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
    crate::chrome::dialog("flatten", title, Some(t::flatten_about().into()), k)
        .width(480.0)
        .fit()
        .open(true)
        .on_close(close)
        .child(body)
        .actions(actions)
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

#[cfg(test)]
mod tests {
    use super::*;
    use reader_ops::Bytes;
    use reader_ops::edit::annots::{self, Markup, Shape};
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A multi-page PDF with `/Link` annotations on every page and no markup or form widgets.
    fn link_heavy_pdf(pages: usize, links_per_page: usize) -> Vec<u8> {
        let mut objs = Vec::with_capacity(2 + pages * (1 + links_per_page));
        objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
        objs.push(String::new());
        let mut kids = String::new();
        for _ in 0..pages {
            let page_num = objs.len() + 1;
            let _ = write!(kids, "{page_num} 0 R ");
            let mut annots = String::new();
            for l in 0..links_per_page {
                let _ = write!(annots, "{} 0 R ", page_num + 1 + l);
            }
            objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Annots [{annots}] >>"));
            for l in 0..links_per_page {
                let y = 10 + l * 20;
                objs.push(format!("<< /Type /Annot /Subtype /Link /Rect [10 {y} 100 {}] /A << /S /URI /URI (https://example.com/{l}) >> >>", y + 12));
            }
        }
        objs[1] = format!("<< /Type /Pages /Count {pages} /Kids [{kids}] >>");
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::with_capacity(objs.len());
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            let _ = writeln!(out, "{} 0 obj\n{o}\nendobj", i + 1);
        }
        let xref = out.len();
        let _ = writeln!(out, "xref\n0 {}\n0000000000 65535 f ", objs.len() + 1);
        for off in offsets {
            let _ = writeln!(out, "{off:010} 00000 n ");
        }
        let _ = writeln!(out, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objs.len() + 1);
        out.into_bytes()
    }

    #[test]
    fn can_flatten_caches_and_invalidates_on_edit_undo_redo_and_flatten() {
        let bytes = link_heavy_pdf(320, 4);
        let ed_doc = reader_ops::edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
        let base = ed_doc.engine_document(0).unwrap();
        let (keys, ckeys) = (ed_doc.page_keys(), ed_doc.content_keys());

        let mut s = crate::app::init_headless();
        s.tabs.clear();
        let mut tab = crate::tab::Tab::new(1, PathBuf::from("/links.pdf"));
        tab.doc = Some(base.clone());
        s.tabs.push(tab);
        s.active = 0;

        // Before the editor opens: scans once, then hits cache.
        SCANS.with(|n| n.set(0));
        assert!(!can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 1);
        for _ in 0..50 {
            assert!(!can_flatten(&s));
        }
        assert_eq!(SCANS.with(|n| n.get()), 1, "pre-editor polls must hit cache");

        // Open the editor: misses once, then 200 consecutive calls perform zero re-scans.
        s.tabs[0].edit.editor = Some(crate::edit::Editor::new(ed_doc, base, keys, ckeys));
        let t_cold = std::time::Instant::now();
        assert!(!can_flatten(&s));
        let cold = t_cold.elapsed();
        assert_eq!(SCANS.with(|n| n.get()), 2);

        let t_hot = std::time::Instant::now();
        for _ in 0..200 {
            assert!(!can_flatten(&s));
        }
        let hot = t_hot.elapsed();
        assert_eq!(SCANS.with(|n| n.get()), 2, "200 repeated calls must not re-scan");
        eprintln!("can_flatten 320pp/1280 links: cold={cold:?}, 200x cached={hot:?}");

        // Adding a markup invalidates immediately -> true.
        let (id, date) = annots::stamp();
        let markup = Markup { shape: Shape::Square([20.0, 20.0, 80.0, 80.0]), color: [1.0, 0.0, 0.0], width: 1.0, ..Markup::default() };
        s.tabs[0].edit.editor.as_mut().unwrap().doc.apply(Op::AddMarkup { page: 319, markup, id, date }).unwrap();
        assert!(can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 3);

        // Undo -> false; redo -> true.
        s.tabs[0].edit.editor.as_mut().unwrap().doc.undo().unwrap();
        assert!(!can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 4);
        s.tabs[0].edit.editor.as_mut().unwrap().doc.redo().unwrap();
        assert!(can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 5);

        // Flatten -> false; undo flatten -> true.
        s.tabs[0].edit.editor.as_mut().unwrap().doc.apply(Op::Flatten { forms: true, annotations: true, pages: None }).unwrap();
        assert!(!can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 6);
        s.tabs[0].edit.editor.as_mut().unwrap().doc.undo().unwrap();
        assert!(can_flatten(&s));
        assert_eq!(SCANS.with(|n| n.get()), 7);
    }
}
