//! Filling forms: the document's AcroForm fields, washed in the accent, take clicks and keys
//! where they sit on the page. A text field is typed in place; a check box or radio button
//! changes on a click or Space; a combo or list box opens its options in a `Menu`. Tab and ⇧Tab go
//! through the fields in the form's order, as Next form field and Previous form field do from the
//! palette. Each change is one `Op::SetFields` (one undo), whose appearances reader-ops draws, so
//! the preview, other readers and printing show the same.

use crate::app::App;
use reader_ops::edit::forms::{self, FormField, Kind, Value};
use reader_ops::edit::Op;
use rune::{Color, Cursor, El, TextEdit, Tx, el, text_input};
use rune_kit::{Kit, Menu, MenuItem};

#[derive(Default)]
pub struct State {
    /// The field being filled: tab id, index into the tab's fields, widget.
    pub focus: Option<(u64, usize, usize)>,
    /// The field filled last, which the palette's Next and Previous form field go on from (the
    /// palette took focus from it).
    last: Option<(u64, usize, usize)>,
    /// A text field's value as it's typed.
    pub text: TextEdit,
    /// The focused combo or list box shows its options.
    pub choosing: bool,
    /// The tab whose certification was read, and its level (`forms::certification`).
    certified: Option<(u64, Option<u8>)>,
}

/// While a field of a certified document is being filled: that filling may invalidate the
/// certification (at level 1, it does).
pub fn pill(s: &App) -> Option<String> {
    let tab = s.tab()?;
    s.edit.fm.focus.filter(|f| f.0 == tab.id)?;
    match s.edit.fm.certified.filter(|c| c.0 == tab.id)?.1? {
        1 => Some(reader_i18n::t::form_certified_locked().to_string()),
        _ => Some(reader_i18n::t::form_certified().to_string()),
    }
}

/// The fields of the file at `path` (none without a form), read on the opening worker.
pub fn load(path: &std::path::Path) -> Vec<FormField> {
    let Ok(b) = crate::files::bytes(path) else { return vec![] };
    reader_ops::edit::open(std::sync::Arc::new(b), super::document::password(path).as_deref(), None).map(|d| forms::fields(&d)).unwrap_or_default()
}

fn fillable(f: &FormField) -> bool {
    !f.read_only && f.kind != Kind::Other
}

/// Widget `wi` of field `fi` takes input: its field is filled here, and the widget itself isn't
/// locked (a widget's own `/Ff` bit 1 leaves its field's other widgets editable).
fn editable(s: &App, fi: usize, wi: usize) -> bool {
    field(s, fi).is_some_and(|f| fillable(f) && f.widgets.get(wi).is_some_and(|w| !w.read_only))
}

fn focused(s: &App) -> Option<(usize, usize)> {
    in_view(s, s.edit.fm.focus)
}

/// Field `f`'s field and widget, if it's one of the document in view's.
fn in_view(s: &App, f: Option<(u64, usize, usize)>) -> Option<(usize, usize)> {
    let tab = s.tab()?;
    f.filter(|f| f.0 == tab.id).map(|f| (f.1, f.2)).filter(|&(fi, wi)| tab.edit.fields.get(fi).is_some_and(|f| wi < f.widgets.len()))
}

/// A field to fill in the document in view, drawn where it takes the keyboard (not under a tool
/// putting something on the page, nor while reading): Next form field and Previous form field.
pub fn has_fillable(s: &App) -> bool {
    s.tab().is_some_and(|t| t.edit.fields.iter().any(fillable)) && !super::markup::busy(s) && !crate::reading::active(s)
}

/// The keyboard is on the field being filled, its editor or its widget: the form's keys come
/// before the field's and Rune's Tab (`keymap.rs`).
pub fn keyboard_on(s: &App, tx: &Tx) -> bool {
    let Some((fi, wi)) = focused(s) else { return false };
    tx.focused().is_some_and(|k| field(s, fi).is_some_and(|f| k == key(f, fi, wi)))
}

/// What widget `wi` of field `f` (`fi`) is keyed as on the page: a text field's editor
/// while it's being filled.
fn key(f: &FormField, fi: usize, wi: usize) -> String {
    if matches!(f.kind, Kind::Text { .. }) { format!("form-text-{fi}-{wi}") } else { format!("form-{fi}-{wi}") }
}

fn field(s: &App, fi: usize) -> Option<&FormField> {
    s.tab()?.edit.fields.get(fi)
}

/// The fields on page `i` at zoom `z`: an accent wash, the focused one ringed; a text field being
/// filled is typed in where it is.
pub fn overlay(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    let Some(tab) = s.tab() else { return e };
    // Always fillable, but while a tool puts something on the page (Drawing, a note to place).
    if tab.edit.fields.is_empty() || super::markup::busy(s) {
        return e;
    }
    let wash = Color { a: 0.10, ..k.c.bg_accent };
    let focus = focused(s);
    // Fields sit on paper: the light theme's text.
    let paper = crate::chrome::kit(false);
    for (fi, f) in tab.edit.fields.iter().enumerate() {
        if !fillable(f) {
            continue;
        }
        for (wi, w) in f.widgets.iter().enumerate() {
            if w.page != Some(i) || w.read_only {
                continue;
            }
            let r = w.rect;
            let (x, y, ww, hh) = (r[0] as f32 * z, r[1] as f32 * z, (r[2] - r[0]) as f32 * z, (r[3] - r[1]) as f32 * z);
            let label = f.label.clone().unwrap_or_else(|| f.name.clone());
            if focus == Some((fi, wi)) && matches!(f.kind, Kind::Text { .. }) {
                let multiline = matches!(f.kind, Kind::Text { multiline: true, .. });
                // The core's size, as the field's appearance sets what's typed (its /DA size, else fitted).
                let pt = tab.edit.editor.as_ref().map_or(12.0, |ed| forms::text_size(&ed.doc, f, w, &s.edit.fm.text.text) as f32);
                let style = rune::TextStyle { size: pt * z, line_height: 0.0, ..k.ty.ui };
                let mut input = text_input(&s.edit.fm.text, style)
                    .key(format!("form-text-{fi}-{wi}"))
                    .label(label)
                    .absolute(x, y)
                    .size(ww, hh)
                    .px(2.0 * z)
                    .fill(paper.c.bg_base)
                    .border(1.5, k.c.border_focus)
                    .color(paper.c.text_base)
                    .caret(paper.c.text_base, paper.selection())
                    .on_edit(|s: &mut App| &mut s.edit.fm.text)
                    .on_focus_change(move |s: &mut App, on, _tx: &mut Tx| {
                        if !on && s.edit.fm.focus.is_some_and(|f| (f.1, f.2) == (fi, wi)) {
                            commit(s);
                            s.edit.fm.focus = None;
                        }
                    });
                // No more characters than the field's MaxLen: the field keeps it, typing, pastes
                // and an input method's commit alike.
                if let Kind::Text { max_len: Some(n), .. } = f.kind
                    && n > 0
                {
                    input = input.max_len(n);
                }
                if multiline {
                    input = input.on_submit(|s: &mut App, _tx: &mut Tx| s.edit.fm.text.insert("\n"));
                } else {
                    input = input.single_line().on_submit(|s: &mut App, _tx: &mut Tx| {
                        commit(s);
                        s.edit.fm.focus = None;
                    });
                }
                e = e.child(input);
                continue;
            }
            let (role, cursor) = match f.kind {
                Kind::Text { .. } => ("textbox", Cursor::Text),
                Kind::Check => ("checkbox", Cursor::Pointer),
                Kind::Radio => ("radio", Cursor::Pointer),
                _ => ("combobox", Cursor::Pointer),
            };
            let mut b = el()
                .key(format!("form-{fi}-{wi}"))
                .role(role)
                .label(label)
                .absolute(x, y)
                .size(ww, hh)
                .fill(wash)
                .cursor(cursor)
                .on_press_tx(move |s: &mut App, tx: &mut Tx| press(s, fi, wi, tx));
            // A text field's focus is its editor's, which takes this one's place.
            if role != "textbox" {
                b = b
                    .focusable(true)
                    .tab_index(-1)
                    .focus_ring(2.0, 1.0, k.c.border_focus)
                    .on_focus_change(move |s: &mut App, on, _tx: &mut Tx| {
                        if !on && !s.edit.fm.choosing && s.edit.fm.focus.is_some_and(|f| (f.1, f.2) == (fi, wi)) {
                            s.edit.fm.focus = None;
                        }
                    });
            }
            if focus == Some((fi, wi)) {
                b = b.border(1.5, k.c.border_focus);
                if s.edit.fm.choosing {
                    // The options' anchor (rune-kit keys a menu's trigger so).
                    b = b.child(el().key("form-choice-trigger").w_full().h_full());
                }
            }
            e = e.child(b);
        }
    }
    e
}

/// The focused combo or list box's options.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !s.edit.fm.choosing {
        return;
    }
    let Some((fi, _)) = focused(s) else { return };
    let Some(f) = field(s, fi) else { return };
    let chosen = match &f.value {
        Value::Choice(c) => c.clone(),
        _ => vec![],
    };
    let mut m = Menu::new("form-choice").label(f.label.clone().unwrap_or_else(|| f.name.clone())).open(true).on_close(|s: &mut App| s.edit.fm.choosing = false);
    for (n, (export, shown)) in f.options.iter().enumerate() {
        m = m.item(MenuItem::new(shown.clone()).key(format!("form-opt-{n}")).checked(chosen.contains(export)).on_select(move |s: &mut App| choose(s, fi, n)));
    }
    let _ = m.build(k, layer);
}

// ---- Acting ----

fn press(s: &mut App, fi: usize, wi: usize, tx: &mut Tx) {
    if !editable(s, fi, wi) {
        return;
    }
    if focused(s).is_some_and(|f| f != (fi, wi)) {
        commit(s);
    }
    focus(s, fi, wi, tx);
    act(s);
}

/// Focus widget `wi` of field `fi`: a text field takes its value to type over.
fn focus(s: &mut App, fi: usize, wi: usize, tx: &mut Tx) {
    if !editable(s, fi, wi) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let id = tab.id;
    let Some(f) = tab.edit.fields.get(fi) else { return };
    let text = matches!(f.kind, Kind::Text { .. });
    if s.trace {
        eprintln!("trace: form field {fi}/{wi} focused: {} {:?}", f.name, f.widgets.get(wi).map(|w| (w.page, w.rect)));
    }
    if let (true, Value::Text(t)) = (text, &f.value) {
        let n = t.len();
        s.edit.fm.text = TextEdit::new(t.clone());
        s.edit.fm.text.set_selection(0, n);
        s.edit.fm.text.focused = true;
    }
    // A text field is typed at the size the core sets it at, read from the document as edited: its
    // editor opened now (its first value would open it).
    if text {
        let _ = super::editor(s);
    }
    // Whether the document is certified, read once per tab when filling starts.
    if s.edit.fm.certified.is_none_or(|c| c.0 != id) {
        let level = match s.tab().and_then(|t| t.edit.editor.as_ref()) {
            Some(ed) => forms::certification(&ed.doc),
            None => s.tab().and_then(|t| crate::files::bytes(&t.path).ok().and_then(|b| reader_ops::edit::open(std::sync::Arc::new(b), super::document::password(&t.path).as_deref(), None).ok())).and_then(|d| forms::certification(&d)),
        };
        s.edit.fm.certified = Some((id, level));
    }
    s.edit.fm.focus = Some((id, fi, wi));
    s.edit.fm.last = s.edit.fm.focus;
    s.edit.fm.choosing = false;
    let Some(f) = field(s, fi) else { return };
    tx.focus_when_shown(key(f, fi, wi), true);
}

/// What a click or Space does to the focused field: a check box flips, a radio button is chosen,
/// a combo or list box opens.
pub fn act(s: &mut App) {
    let Some((fi, wi)) = focused(s) else { return };
    let Some(f) = field(s, fi) else { return };
    let on = f.widgets[wi].on.clone();
    let v = match (&f.kind, &f.value) {
        (Kind::Check, Value::On(Some(_))) => Value::On(None),
        (Kind::Check | Kind::Radio, _) => Value::On(on),
        (Kind::Combo { .. } | Kind::List { .. }, _) => {
            s.edit.fm.choosing = true;
            return;
        }
        _ => return,
    };
    set(s, fi, v);
}

fn choose(s: &mut App, fi: usize, n: usize) {
    let Some(f) = field(s, fi) else { return };
    let Some((export, _)) = f.options.get(n) else { return };
    let mut c = match &f.value {
        Value::Choice(c) => c.clone(),
        _ => vec![],
    };
    if matches!(f.kind, Kind::List { multi: true }) {
        if let Some(at) = c.iter().position(|x| x == export) {
            c.remove(at);
        } else {
            c.push(export.clone());
            // In the options' order, as /I lists them.
            c.sort_by_key(|x| f.options.iter().position(|(e, _)| e == x));
        }
    } else {
        c = vec![export.clone()];
    }
    s.edit.fm.choosing = false;
    set(s, fi, Value::Choice(c));
}

fn set(s: &mut App, fi: usize, v: Value) {
    let Some(f) = field(s, fi) else { return };
    if f.value == v {
        return;
    }
    let r = f.field;
    super::apply(s, Op::SetFields { values: vec![(r, v)] });
}

/// Write the text being typed to its field (once it differs).
pub fn commit(s: &mut App) {
    let Some((fi, _)) = focused(s) else { return };
    let Some(f) = field(s, fi) else { return };
    let Kind::Text { max_len, .. } = f.kind else { return };
    let mut t = s.edit.fm.text.text.clone();
    // A value the document came with can be longer than its MaxLen: written, it's cut.
    if let Some(n) = max_len.filter(|n| *n > 0) {
        t = t.chars().take(n).collect();
    }
    set(s, fi, Value::Text(t));
}

/// Tab or ⇧Tab: the next field in the form's order (wrapping), scrolled into view. From the
/// palette, the one after (or before) the field filled last, else the first (or last).
pub fn step(s: &mut App, forward: bool, tx: &mut Tx) {
    commit(s);
    let Some(tab) = s.tab() else { return };
    let order = forms::tab_order(&tab.edit.fields);
    if order.is_empty() {
        return;
    }
    let at = focused(s).or_else(|| in_view(s, s.edit.fm.last)).and_then(|(fi, wi)| order.iter().position(|o| *o == (fi, wi)).or_else(|| order.iter().position(|o| o.0 == fi)));
    let n = order.len();
    let next = match at {
        Some(i) if forward => (i + 1) % n,
        Some(i) => (i + n - 1) % n,
        None if forward => 0,
        None => n - 1,
    };
    let (fi, wi) = order[next];
    focus(s, fi, wi, tx);
    reveal(s, fi, wi);
}

fn reveal(s: &mut App, fi: usize, wi: usize) {
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tab_mut() else { return };
    let Some(w) = tab.edit.fields.get(fi).and_then(|f| f.widgets.get(wi)) else { return };
    let (Some(p), r) = (w.page, w.rect) else { return };
    let l = &tab.view.layout;
    if p >= l.len() {
        return;
    }
    let z = l.zoom;
    let (top, bottom) = (l.tops[p] + r[1] as f32 * z, l.tops[p] + r[3] as f32 * z);
    if top < tab.view.scroll[1] || bottom > tab.view.scroll[1] + viewport[1] {
        tab.view.scroll[1] = top - viewport[1] * 0.35;
    }
    let (x0, x1) = (l.lefts[p] + r[0] as f32 * z, l.lefts[p] + r[2] as f32 * z);
    if x0 < tab.view.scroll[0] || x1 > tab.view.scroll[0] + viewport[0] {
        tab.view.scroll[0] = x0 - viewport[0] * 0.1;
    }
    tab.view.apply_scroll(viewport, scale);
    crate::tiles::sync(s);
}

/// The keyboard is on a check box, radio button or choice (not a text field): Return and Space
/// act on it.
pub fn on_widget(s: &App) -> bool {
    focused(s).and_then(|(fi, _)| field(s, fi)).is_some_and(|f| !matches!(f.kind, Kind::Text { .. }))
}
