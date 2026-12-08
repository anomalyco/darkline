//! Filling forms: the document's AcroForm fields, washed in the accent, take clicks and keys
//! where they sit on the page. A text field is typed in place; a check box or radio button
//! changes on a click or Space; a combo or list box opens its options in a `Menu`. Tab and ⇧Tab go
//! through the fields in the form's order, as Next form field and Previous form field do from the
//! palette. Each change is one `Op::SetFields` (one undo), whose appearances reader-ops draws, so
//! the preview, other readers and printing show the same.
//!
//! A form with scripts runs them (src/js.rs) as it's filled: focus and blur, each keystroke, the
//! commit (keystroke, validation, the form's calculations, formatting) as one `Op::UpdateForm`,
//! check boxes, choices and push buttons. A value its scripts refuse stays in the editor as typed,
//! with the field outlined and the reason under it in the danger colour, until it's changed or
//! Esc goes back (DESIGN.md: errors). Hidden fields and those not shown take no clicks or keys.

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
    /// The text as its keystroke script last let it be (what a refused keystroke goes back to).
    typed: String,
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

/// The fields of the file at `path` (none without a form), read on the opening worker, and
/// whether the document has scripts anywhere (its form, pages, catalog): only then does a session
/// start for it.
pub fn load(path: &std::path::Path) -> (Vec<FormField>, bool) {
    let Ok(b) = crate::files::bytes(path) else { return (vec![], false) };
    let Ok(d) = reader_ops::edit::open(std::sync::Arc::new(b), super::document::password(path).as_deref(), None) else { return (vec![], false) };
    let t0 = rune::time::now();
    let actions = reader_ops::action::document_actions(&d);
    let scripts = !actions.names.is_empty() || !actions.scripts.is_empty();
    if std::env::var_os(crate::brand::env_var("TRACE")).is_some() {
        eprintln!("trace: form: scripts {} ({} found) in {:.1} ms", if scripts { "present" } else { "none" }, actions.names.len() + actions.scripts.len(), t0.elapsed().as_secs_f32() * 1000.0);
    }
    (forms::fields(&d), scripts)
}

fn fillable(f: &FormField) -> bool {
    !f.read_only && f.kind.is_fillable() && !f.widgets.is_empty()
}

/// Widget `wi` of field `fi` takes input: its field is filled here, and the widget itself isn't
/// locked (a widget's own `/Ff` bit 1 leaves its field's other widgets editable), hidden or left
/// out of the view (a script can hide a field: then it's out of the way).
fn editable(s: &App, fi: usize, wi: usize) -> bool {
    field(s, fi).is_some_and(|f| fillable(f) && f.widgets.get(wi).is_some_and(|w| !w.read_only && w.is_visible()))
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
/// filled is typed in where it is. With the document's scripts running, its push buttons take
/// clicks too.
pub fn overlay(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    let Some(tab) = s.tab() else { return e };
    // Always fillable, but while a tool puts something on the page (Drawing, a note to place).
    if tab.edit.fields.is_empty() || super::markup::busy(s) {
        return e;
    }
    let wash = Color { a: 0.10, ..k.c.bg_accent };
    let focus = focused(s);
    let buttons = crate::js::active(s);
    // Fields sit on paper: the light theme's text.
    let paper = crate::chrome::kit(false);
    for (fi, f) in tab.edit.fields.iter().enumerate() {
        let button = buttons && f.kind == Kind::PushButton && !f.read_only;
        if !fillable(f) && !button {
            continue;
        }
        for (wi, w) in f.widgets.iter().enumerate() {
            if w.page != Some(i) || w.read_only || !w.is_visible() {
                continue;
            }
            let r = w.rect;
            let (x, y, ww, hh) = (r[0] as f32 * z, r[1] as f32 * z, (r[2] - r[0]) as f32 * z, (r[3] - r[1]) as f32 * z);
            let label = f.label.clone().unwrap_or_else(|| f.name.clone());
            if button {
                // A push button draws itself: it only takes the click, for its scripts.
                e = e.child(el().key(format!("form-{fi}-{wi}")).role("button").label(label).absolute(x, y).size(ww, hh).cursor(Cursor::Pointer).on_press(move |s: &mut App| crate::js::clicked(s, fi)));
                continue;
            }
            if focus == Some((fi, wi)) && matches!(f.kind, Kind::Text { .. }) {
                let multiline = matches!(f.kind, Kind::Text { multiline: true, .. });
                let refused = crate::js::error_for(s, &f.name);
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
                    .border(1.5, if refused.is_some() { paper.c.danger.border } else { k.c.border_focus })
                    .color(paper.c.text_base)
                    .caret(paper.c.text_base, paper.selection())
                    .on_edit(|s: &mut App| &mut s.edit.fm.text)
                    .on_input_change(|s: &mut App, _tx: &mut Tx| keystroke(s))
                    .on_focus_change(move |s: &mut App, on, _tx: &mut Tx| {
                        if !on && s.edit.fm.focus.is_some_and(|f| (f.1, f.2) == (fi, wi)) && leave(s, 1) {
                            s.edit.fm.focus = None;
                        }
                    });
                // A password field is typed masked, as it's drawn once committed.
                if matches!(f.kind, Kind::Text { password: true, .. }) {
                    input = input.secure();
                }
                // No more characters than the field's MaxLen: the field keeps it, typing, pastes
                // and an input method's commit alike.
                if let Some(n) = f.max_len.filter(|n| *n > 0) {
                    input = input.max_len(n);
                }
                if multiline {
                    input = input.on_submit(|s: &mut App, _tx: &mut Tx| s.edit.fm.text.insert("\n"));
                } else {
                    input = input.single_line().on_submit(|s: &mut App, _tx: &mut Tx| {
                        if leave(s, 2) {
                            s.edit.fm.focus = None;
                        }
                    });
                }
                e = e.child(input);
                // Why the value was refused, under the field (its words on the paper they sit on).
                if let Some(words) = refused {
                    let words = crate::chrome::inline_error(&format!("form-error-{fi}-{wi}"), words.to_string(), paper);
                    e = e.child(el().key(format!("form-error-box-{fi}-{wi}")).absolute(x, y + hh + 6.0).w(ww.max(240.0)).px(6.0).py(3.0).radius(6.0).fill(paper.c.bg_base).child(words.w_full()));
                }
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
                            blurred(s, fi);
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
    if focused(s).is_some_and(|f| f != (fi, wi)) && !leave(s, 1) {
        // The field left has a value its scripts refused: it keeps the keys until it's fixed.
        refocus(s, tx);
        return;
    }
    let name = field(s, fi).map(|f| f.name.clone()).unwrap_or_default();
    crate::js::pressed(s, &name, true);
    focus(s, fi, wi, tx);
    crate::js::pressed(s, &name, false);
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
    let refocused = s.edit.fm.focus == Some((id, fi, wi));
    if s.trace {
        eprintln!("trace: form field {fi}/{wi} focused: {} {:?}", f.name, f.widgets.get(wi).map(|w| (w.page, w.rect)));
    }
    if let (true, false, Value::Text(t)) = (text, refocused, &f.value) {
        let t = t.clone();
        let n = t.len();
        s.edit.fm.text = TextEdit::new(t.clone());
        s.edit.fm.text.set_selection(0, n);
        s.edit.fm.text.focused = true;
        s.edit.fm.typed = t;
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
    if !refocused {
        let name = f.name.clone();
        crate::js::focused(s, &name);
    }
}

/// A document script's `setFocus`: the field named `name`, at its first widget that takes input,
/// scrolled into view.
pub fn focus_named(s: &mut App, name: &str, tx: &mut Tx) {
    let Some(fi) = s.tab().and_then(|t| t.edit.fields.iter().position(|f| f.name == name)) else { return };
    let Some(wi) = field(s, fi).and_then(|f| (0..f.widgets.len()).find(|&wi| editable(s, fi, wi))) else { return };
    if focused(s).is_some_and(|f| f != (fi, wi)) && !leave(s, 0) {
        refocus(s, tx);
        return;
    }
    focus(s, fi, wi, tx);
    reveal(s, fi, wi);
}

/// The keys back to the field being filled (its value was refused and it stays).
fn refocus(s: &mut App, tx: &mut Tx) {
    if let Some((fi, wi)) = focused(s)
        && let Some(f) = field(s, fi)
    {
        tx.focus_when_shown(key(f, fi, wi), false);
    }
}

/// What a click or Space does to the focused field: a check box flips, a radio button is chosen,
/// a combo or list box opens.
pub fn act(s: &mut App) {
    let Some((fi, wi)) = focused(s) else { return };
    let Some(f) = field(s, fi) else { return };
    let on = f.widgets[wi].on.clone();
    let v = match (&f.kind, &f.value) {
        (Kind::Check, Value::On(Some(_))) => Value::On(None),
        (Kind::Check | Kind::Radio, _) => Value::On(on.clone()),
        (Kind::Combo { .. } | Kind::List { .. }, _) => {
            s.edit.fm.choosing = true;
            return;
        }
        _ => return,
    };
    let radio = (f.kind == Kind::Radio).then_some(on).flatten();
    if f.value == v || crate::js::toggled(s, fi, radio) {
        return;
    }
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
    let same = f.value == Value::Choice(c.clone());
    // A choice commits as it's made (the menu closes on it), as CommitOnSelChange asks.
    let picked: Vec<usize> = c.iter().filter_map(|x| f.options.iter().position(|(e, _)| e == x)).collect();
    s.edit.fm.choosing = false;
    if same || crate::js::chosen(s, fi, picked) {
        return;
    }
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

/// A text field's typing changed its text: its keystroke script, when it has one, takes the change
/// or puts the text back as it was.
fn keystroke(s: &mut App) {
    let Some((fi, _)) = focused(s) else { return };
    // An input method's composition is one keystroke, once it's committed.
    if s.edit.fm.text.is_composing() {
        return;
    }
    let now = s.edit.fm.text.text.clone();
    let before = std::mem::take(&mut s.edit.fm.typed);
    if now == before {
        s.edit.fm.typed = before;
        return;
    }
    s.edit.fm.typed = match crate::js::keystroke(s, fi, &before, &now) {
        Some((true, text)) => {
            if text != now {
                s.edit.fm.text.amend_text(text.clone());
            }
            text
        }
        Some((false, _)) => {
            s.edit.fm.text.amend_text(before.clone());
            before
        }
        None => now,
    };
}

/// Write the text being typed to its field (once it differs), through its scripts when they run.
/// False when they refused it: the editor stays, as typed, with the reason under it.
pub fn commit(s: &mut App) -> bool {
    commit_with(s, 0)
}

/// `commit`, `key` saying what committed it (1 a click away, 2 Return, 3 Tab).
fn commit_with(s: &mut App, key: i64) -> bool {
    let Some((fi, _)) = focused(s) else { return true };
    let Some(f) = field(s, fi) else { return true };
    if !matches!(f.kind, Kind::Text { .. }) {
        return true;
    }
    let mut t = s.edit.fm.text.text.clone();
    // A value the document came with can be longer than its MaxLen: written, it's cut.
    if let Some(n) = f.max_len.filter(|n| *n > 0) {
        t = t.chars().take(n).collect();
    }
    if let Some(taken) = crate::js::commit_text(s, fi, &t, key) {
        return taken;
    }
    set(s, fi, Value::Text(t));
    true
}

/// Leave the field being filled: its commit, then its blur. False when its scripts refused the
/// value (it stays, and isn't blurred).
fn leave(s: &mut App, key: i64) -> bool {
    let Some((fi, _)) = focused(s) else { return true };
    if !commit_with(s, key) {
        return false;
    }
    blurred(s, fi);
    true
}

fn blurred(s: &mut App, fi: usize) {
    if let Some(name) = field(s, fi).map(|f| f.name.clone()) {
        crate::js::blurred(s, &name);
    }
}

/// Esc: the typing is dropped (the field keeps its value), and with it a refusal said under it.
pub fn cancel(s: &mut App) {
    if let Some((fi, _)) = focused(s) {
        if let Some(t) = s.tab_mut() {
            t.js.error = None;
        }
        blurred(s, fi);
    }
    s.edit.fm.focus = None;
}

/// Tab or ⇧Tab: the next field in the form's order (wrapping), scrolled into view. From the
/// palette, the one after (or before) the field filled last, else the first (or last).
pub fn step(s: &mut App, forward: bool, tx: &mut Tx) {
    if !leave(s, 3) {
        refocus(s, tx);
        return;
    }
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
