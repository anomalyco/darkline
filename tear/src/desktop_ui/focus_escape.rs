//! Focus and Esc hygiene in text-entry surfaces: a form text field, a form combo box, a
//! note row being edited inline, the notes search, and the markups list search. A two-page PDF
//! carries a text AcroForm field (name = Alice), a combo AcroForm field (color = Red) and a
//! sticky note (/Text, Contents = Initial note) so both the Notes sidebar and the Markups list
//! drawer have a real entry on open. Seeded, shrinkable sequences arm and disarm a markup tool,
//! open and close both drawers, enter every text-entry surface through the real controls, type
//! real keys, press bare Esc, and type a character again while idle. After every step the live
//! Rune focus, the keymap layer stack, the form values, note contents, undo/dirty state, search
//! queries, editor text and armed markup tool are checked against the model.
//!
//! --plant-bug (`focus-escape-form-stays-focused`) simulates the old `forms::cancel` bug when
//! Esc is pressed in a form field: it clears `fm.focus` without clearing `fm.choosing` and
//! without blurring Rune focus, so the field stays focused or the choice menu stays open. By
//! --bug-name, `focus-escape-note-commits` simulates the old note-row Esc bug (blurs without
//! cancelling so the focus-change handler commits the edited note text, or leaves `nt.editing`
//! active with a markup tool armed), and `focus-escape-search-trapped` simulates the old
//! notes/markups search Esc bug (leaves focus trapped in the search input and disarms the lower
//! markup tool instead).

use super::{Desktop, FRAME, Pdf, Rt, key, settle, stream};
use crate::common;
use reader_desktop::edit::{markups_list, markup, notes};
use reader_desktop::keymap::{self, Layer};
use reader_desktop::rune::{Key, Mods};
use reader_ops::edit::forms::Value;
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-focus-escape";
const BUG: &str = "focus-escape-form-stays-focused";
const BUG_NOTE_COMMITS: &str = "focus-escape-note-commits";
const BUG_SEARCH_TRAPPED: &str = "focus-escape-search-trapped";
const NAME: &str = "focus_escape.pdf";
const MAX_STEPS: usize = 12;
const INITIAL_NOTE: &str = "Initial note";

/// A text field and a combo box on page 1, plus a sticky note there; page 2 makes it a two-page
/// document.
fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> /NeedAppearances false >> >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 5 0 R >> >> /Contents 9 0 R /Annots [6 0 R 7 0 R 8 0 R] >>");
    p.str(4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 5 0 R >> >> /Contents 10 0 R >>");
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    p.str(6, "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Alice) /Rect [40 670 260 704] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>");
    p.str(7, "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (color) /Opt [(Red) (Green) (Blue)] /V (Red) /Rect [40 620 260 654] /P 3 0 R /F 4 /DA (/Helv 12 Tf 0 g) >>");
    p.str(8, "<< /Type /Annot /Subtype /Text /Contents (Initial note) /Rect [520 700 544 724] /P 3 0 R /F 4 /T (Reviewer) /Subj (Note) /Name /Comment >>");
    p.str(9, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Focus fixture page one) Tj ET\n", ""));
    p.str(10, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Focus fixture page two) Tj ET\n", ""));
    p.finish()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    ToggleMarkupTool,
    EnterFormText,
    EnterFormChoice,
    OpenNotes,
    CloseNotes,
    EnterNoteEdit,
    EnterNotesSearch,
    OpenMarkups,
    CloseMarkups,
    EnterMarkupsSearch,
    PressEscape,
    TypeAfterEscape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Active {
    FormText,
    FormChoice,
    NoteEdit,
    NotesSearch,
    MarkupsSearch,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Model {
    step: usize,
    active: Option<Active>,
    tool_armed: bool,
    notes_open: bool,
    markups_open: bool,
    fm_text: String,
    nt_text: String,
    notes_query: String,
    markups_query: String,
    note_contents: String,
    undo_len: usize,
    dirty: bool,
}

impl Model {
    fn initial() -> Model {
        Model {
            step: 0,
            active: None,
            tool_armed: false,
            notes_open: false,
            markups_open: false,
            fm_text: String::new(),
            nt_text: String::new(),
            notes_query: String::new(),
            markups_query: String::new(),
            note_contents: INITIAL_NOTE.into(),
            undo_len: 0,
            dirty: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Step {
    action: Action,
    before: Model,
    after: Model,
}

fn form_value(rt: &Rt, name: &str) -> Option<Value> {
    rt.state.tab()?.edit.fields.iter().find(|f| f.name == name).map(|f| f.value.clone())
}

fn note_contents(rt: &Rt) -> Option<String> {
    rt.state.tab()?.doc.as_ref()?.annots(0).iter().find(|a| a.note()).and_then(|a| a.contents.clone())
}

fn undo_len(rt: &Rt) -> usize {
    rt.state.tab().and_then(|t| t.edit.editor.as_ref()).map_or(0, |e| e.doc.history().len())
}

fn tab_dirty(rt: &Rt) -> bool {
    rt.state.tab().is_some_and(|t| t.edit.dirty())
}

fn layer_flags(rt: &mut Rt) -> (bool, bool, bool, bool) {
    let (mut notes_searching, mut markups_searching, mut text_edit_layer, mut form_field_layer) = (false, false, false, false);
    rt.update(|s, tx| {
        notes_searching = notes::searching(s, tx);
        markups_searching = markups_list::searching(s, tx);
        let stack = keymap::stack(s, tx);
        text_edit_layer = stack.contains(&Layer::TextEdit);
        form_field_layer = stack.contains(&Layer::FormField);
    });
    (notes_searching, markups_searching, text_edit_layer, form_field_layer)
}

fn note_matches(query: &str) -> bool {
    let q = query.trim().to_lowercase();
    q.is_empty() || INITIAL_NOTE.to_lowercase().contains(&q)
}

fn perform(rt: &mut Rt, step: &Step, bug: Option<&str>) -> Result<(), String> {
    let action = step.action;
    let before = &step.before;
    let after = &step.after;
    match action {
        Action::ToggleMarkupTool => {
            let arm = after.tool_armed;
            rt.update(|s, _| markup::set_tool(s, if arm { markup::Tool::Highlight } else { markup::Tool::Select }));
            settle(rt);
        }
        Action::EnterFormText => {
            rt.try_click("form-0-0").map_err(|e| format!("form-0-0 click: {e}"))?;
            settle(rt);
            if rt.state.edit.fm.focus.is_none() {
                return Err("clicking form-0-0 did not focus the text form field".into());
            }
            key(rt, Key::Text("ZZZ".into()), Mods::default());
            settle(rt);
        }
        Action::EnterFormChoice => {
            rt.try_click("form-1-0").map_err(|e| format!("form-1-0 click: {e}"))?;
            settle(rt);
            if rt.state.edit.fm.focus.is_none() || !rt.state.edit.fm.choosing {
                return Err(format!(
                    "clicking form-1-0 did not open the combo field (focus {:?}, choosing {})",
                    rt.state.edit.fm.focus, rt.state.edit.fm.choosing
                ));
            }
        }
        Action::OpenNotes => {
            if !rt.state.edit.nt.open {
                rt.update(|s, _| notes::toggle(s));
                settle(rt);
            }
        }
        Action::CloseNotes => {
            if rt.state.edit.nt.open {
                rt.update(|s, _| notes::toggle(s));
                settle(rt);
            }
        }
        Action::EnterNoteEdit => {
            if !rt.state.edit.nt.open {
                rt.update(|s, _| notes::toggle(s));
                settle(rt);
            }
            let row = rt
                .elements()
                .into_iter()
                .find_map(|e| (!e.exiting).then_some(e.key).flatten().filter(|k| k.starts_with("n-")))
                .ok_or_else(|| "no note row in the Notes sidebar".to_string())?;
            rt.update(move |_, tx| tx.focus(row, false));
            settle(rt);
            key(rt, Key::Enter, Mods::default());
            for _ in 0..4 {
                if rt.core().focused_key().as_deref() == Some("note-row-text") {
                    break;
                }
                settle(rt);
            }
            if rt.core().focused_key().as_deref() != Some("note-row-text") {
                return Err(format!("note-row-text did not take focus after Return on the row (focused {:?})", rt.core().focused_key()));
            }
            key(rt, Key::Text("draft".into()), Mods::default());
            settle(rt);
        }
        Action::EnterNotesSearch => {
            if !rt.state.edit.nt.open {
                rt.update(|s, _| notes::toggle(s));
                settle(rt);
            }
            rt.update(|_, tx| tx.focus("notes-search", false));
            settle(rt);
            if rt.core().focused_key().as_deref() != Some("notes-search") {
                return Err(format!("notes-search did not take focus (focused {:?})", rt.core().focused_key()));
            }
            key(rt, Key::Text("init".into()), Mods::default());
            settle(rt);
        }
        Action::OpenMarkups => {
            if !rt.state.edit.ml.open {
                rt.update(|s, _| markups_list::open(s));
                settle(rt);
            }
        }
        Action::CloseMarkups => {
            if rt.state.edit.ml.open {
                rt.update(|s, _| markups_list::close(s));
                settle(rt);
            }
        }
        Action::EnterMarkupsSearch => {
            if !rt.state.edit.ml.open {
                rt.update(|s, _| markups_list::open(s));
                settle(rt);
            }
            rt.update(|_, tx| tx.focus("markups-search", false));
            settle(rt);
            if rt.core().focused_key().as_deref() != Some("markups-search") {
                return Err(format!("markups-search did not take focus (focused {:?})", rt.core().focused_key()));
            }
            key(rt, Key::Text("init".into()), Mods::default());
            settle(rt);
        }
        Action::PressEscape => match before.active {
            Some(Active::FormText) | Some(Active::FormChoice) => {
                if bug == Some(BUG) {
                    let choice = before.active == Some(Active::FormChoice);
                    rt.update(|s, tx| {
                        s.edit.fm.focus = None;
                        if choice {
                            s.edit.fm.choosing = true;
                            tx.focus("form-1-0", false);
                        } else {
                            tx.focus("form-text-0-0", false);
                        }
                    });
                    settle(rt);
                } else {
                    key(rt, Key::Escape, Mods::default());
                    settle(rt);
                }
            }
            Some(Active::NoteEdit) => {
                if bug == Some(BUG_NOTE_COMMITS) {
                    let editing = rt.state.edit.nt.editing;
                    let words = note_contents(rt);
                    rt.update(|_, tx| tx.blur());
                    settle(rt);
                    if editing.is_some() && !notes::is_editing(&rt.state) && note_contents(rt) == words {
                        // The old route with a markup tool armed could leave the row editor active.
                        rt.update(|s, _| s.edit.nt.editing = editing);
                        settle(rt);
                    }
                } else {
                    key(rt, Key::Escape, Mods::default());
                    settle(rt);
                }
            }
            Some(Active::NotesSearch) | Some(Active::MarkupsSearch) => {
                if bug == Some(BUG_SEARCH_TRAPPED) {
                    rt.update(|s, _| markup::set_tool(s, markup::Tool::Select));
                    settle(rt);
                } else {
                    key(rt, Key::Escape, Mods::default());
                    settle(rt);
                }
            }
            None => {
                key(rt, Key::Escape, Mods::default());
                settle(rt);
            }
        },
        Action::TypeAfterEscape => {
            key(rt, Key::Text("x".into()), Mods::default());
            settle(rt);
        }
    }
    Ok(())
}

fn check(rt: &mut Rt, step: &Step) -> Result<(), String> {
    let m = &step.after;
    let at = format!("step {} ({:?})", m.step, step.action);
    let (notes_searching, markups_searching, text_edit_layer, form_field_layer) = layer_flags(rt);
    let focused_key = rt.core().focused_key();
    let fm_focus = rt.state.edit.fm.focus;
    let fm_choosing = rt.state.edit.fm.choosing;
    let fm_text_focused = rt.state.edit.fm.text.focused;
    let fm_text = rt.state.edit.fm.text.text.clone();
    let nt_editing = notes::is_editing(&rt.state);
    let nt_open = rt.state.edit.nt.open;
    let nt_text = rt.state.edit.nt.text.text.clone();
    let nt_query = rt.state.edit.nt.query.text.clone();
    let ml_editing = markups_list::is_editing(&rt.state);
    let ml_open = rt.state.edit.ml.open;
    let ml_query = rt.state.edit.ml.query.text.clone();
    let armed = markup::armed(&rt.state);
    let contents = note_contents(rt);
    let steps = undo_len(rt);
    let dirty = tab_dirty(rt);
    let name_value = form_value(rt, "name");
    let color_value = form_value(rt, "color");

    if name_value != Some(Value::Text("Alice".into())) {
        return Err(format!("{at}: form field name is {name_value:?}, expected Alice"));
    }
    if color_value != Some(Value::Choice(vec!["Red".into()])) {
        return Err(format!("{at}: form field color is {color_value:?}, expected Red"));
    }
    if contents.as_deref() != Some(m.note_contents.as_str()) {
        return Err(format!("{at}: note contents are {contents:?}, expected {:?}", m.note_contents));
    }
    if steps != m.undo_len {
        return Err(format!("{at}: undo history has {steps} steps, expected {}", m.undo_len));
    }
    if dirty != m.dirty {
        return Err(format!("{at}: tab dirty is {dirty}, expected {}", m.dirty));
    }
    if armed != m.tool_armed {
        return Err(format!("{at}: markup tool armed is {armed}, expected {}", m.tool_armed));
    }
    if nt_open != m.notes_open {
        return Err(format!("{at}: notes sidebar open is {nt_open}, expected {}", m.notes_open));
    }
    if ml_open != m.markups_open {
        return Err(format!("{at}: markups drawer open is {ml_open}, expected {}", m.markups_open));
    }
    if fm_text != m.fm_text {
        return Err(format!("{at}: form editor text is {:?}, expected {:?}", fm_text, m.fm_text));
    }
    if nt_text != m.nt_text {
        return Err(format!("{at}: note editor text is {:?}, expected {:?}", nt_text, m.nt_text));
    }
    if nt_query != m.notes_query {
        return Err(format!("{at}: notes query is {:?}, expected {:?}", nt_query, m.notes_query));
    }
    if ml_query != m.markups_query {
        return Err(format!("{at}: markups query is {:?}, expected {:?}", ml_query, m.markups_query));
    }

    match m.active {
        None => {
            if text_edit_layer {
                return Err(format!("{at}: TextEdit layer is active while idle"));
            }
            if form_field_layer {
                return Err(format!("{at}: FormField layer is active while idle"));
            }
            if fm_choosing {
                return Err(format!("{at}: combo field is still choosing while idle"));
            }
            if fm_focus.is_some() {
                return Err(format!("{at}: form field focus is {fm_focus:?} while idle"));
            }
            if nt_editing {
                return Err(format!("{at}: notes row edit is active while idle"));
            }
            if notes_searching {
                return Err(format!("{at}: notes search is focused while idle"));
            }
            if markups_searching {
                return Err(format!("{at}: markups search is focused while idle"));
            }
            if ml_editing {
                return Err(format!("{at}: markups row edit is active while idle"));
            }
        }
        Some(Active::FormText) => {
            if !form_field_layer {
                return Err(format!("{at}: FormField layer is not in the keymap stack"));
            }
            if text_edit_layer {
                return Err(format!("{at}: TextEdit layer must not be active in a form text field"));
            }
            if fm_focus.is_none() {
                return Err(format!("{at}: form text field has no focus"));
            }
            if fm_choosing {
                return Err(format!("{at}: form text field is choosing"));
            }
            if !fm_text_focused {
                return Err(format!("{at}: form text editor is not focused"));
            }
            if focused_key.as_deref() != Some("form-text-0-0") {
                return Err(format!("{at}: Rune focused key is {focused_key:?}, expected form-text-0-0"));
            }
        }
        Some(Active::FormChoice) => {
            if !form_field_layer {
                return Err(format!("{at}: FormField layer is not in the keymap stack"));
            }
            if text_edit_layer {
                return Err(format!("{at}: TextEdit layer must not be active in a form combo"));
            }
            if fm_focus.is_none() {
                return Err(format!("{at}: combo field has no focus"));
            }
            if !fm_choosing {
                return Err(format!("{at}: combo field options are not open"));
            }
            if focused_key.is_none() {
                return Err(format!("{at}: combo field has no Rune focus"));
            }
        }
        Some(Active::NoteEdit) => {
            if !nt_editing {
                return Err(format!("{at}: notes row edit is not active"));
            }
            if !text_edit_layer {
                return Err(format!("{at}: TextEdit layer is not in the keymap stack during note edit"));
            }
            if form_field_layer {
                return Err(format!("{at}: FormField layer is active during note edit"));
            }
            if focused_key.as_deref() != Some("note-row-text") {
                return Err(format!("{at}: Rune focused key is {focused_key:?}, expected note-row-text"));
            }
            if !nt_open {
                return Err(format!("{at}: notes sidebar is closed during note edit"));
            }
        }
        Some(Active::NotesSearch) => {
            if !notes_searching {
                return Err(format!("{at}: notes search is not focused"));
            }
            if !text_edit_layer {
                return Err(format!("{at}: TextEdit layer is not in the keymap stack during notes search"));
            }
            if form_field_layer {
                return Err(format!("{at}: FormField layer is active during notes search"));
            }
            if focused_key.as_deref() != Some("notes-search") {
                return Err(format!("{at}: Rune focused key is {focused_key:?}, expected notes-search"));
            }
            if !nt_open {
                return Err(format!("{at}: notes sidebar is closed during notes search"));
            }
        }
        Some(Active::MarkupsSearch) => {
            if !markups_searching {
                return Err(format!("{at}: markups search is not focused"));
            }
            if !text_edit_layer {
                return Err(format!("{at}: TextEdit layer is not in the keymap stack during markups search"));
            }
            if form_field_layer {
                return Err(format!("{at}: FormField layer is active during markups search"));
            }
            if focused_key.as_deref() != Some("markups-search") {
                return Err(format!("{at}: Rune focused key is {focused_key:?}, expected markups-search"));
            }
            if !ml_open {
                return Err(format!("{at}: markups drawer is closed during markups search"));
            }
        }
    }

    if step.action == Action::PressEscape {
        match step.before.active {
            Some(Active::FormText) => {
                if fm_focus.is_some() || fm_choosing || fm_text_focused {
                    return Err(format!(
                        "{at}: Esc from form text left focus {:?}, choosing {fm_choosing}, editor focused {fm_text_focused}",
                        fm_focus
                    ));
                }
                if focused_key.is_some() {
                    return Err(format!("{at}: Esc from form text left Rune focused key {focused_key:?}"));
                }
            }
            Some(Active::FormChoice) => {
                if fm_focus.is_some() || fm_choosing {
                    return Err(format!("{at}: Esc from combo left focus {:?}, choosing {fm_choosing}", fm_focus));
                }
                if focused_key.is_some() {
                    return Err(format!("{at}: Esc from combo left Rune focused key {focused_key:?}"));
                }
            }
            Some(Active::NoteEdit) => {
                if nt_editing {
                    return Err(format!("{at}: Esc from note edit left the row editor active"));
                }
                if focused_key.is_some() {
                    return Err(format!("{at}: Esc from note edit left Rune focused key {focused_key:?}"));
                }
                if contents.as_deref() != Some(m.note_contents.as_str()) {
                    return Err(format!("{at}: Esc from note edit changed contents to {contents:?}"));
                }
                if steps != m.undo_len || dirty != m.dirty {
                    return Err(format!("{at}: Esc from note edit changed undo/dirty ({steps}/{dirty})"));
                }
                if armed != m.tool_armed {
                    return Err(format!("{at}: Esc from note edit changed the armed tool to {armed}"));
                }
            }
            Some(Active::NotesSearch) => {
                if notes_searching {
                    return Err(format!("{at}: Esc from notes search left it focused"));
                }
                if !nt_open {
                    return Err(format!("{at}: Esc from notes search closed the sidebar"));
                }
                if nt_query != m.notes_query {
                    return Err(format!("{at}: Esc from notes search changed query to {nt_query:?}"));
                }
                if focused_key.is_some() {
                    return Err(format!("{at}: Esc from notes search left Rune focused key {focused_key:?}"));
                }
                if armed != m.tool_armed {
                    return Err(format!("{at}: Esc from notes search changed the armed tool to {armed}"));
                }
            }
            Some(Active::MarkupsSearch) => {
                if markups_searching {
                    return Err(format!("{at}: Esc from markups search left it focused"));
                }
                if !ml_open {
                    return Err(format!("{at}: Esc from markups search closed the drawer"));
                }
                if ml_query != m.markups_query {
                    return Err(format!("{at}: Esc from markups search changed query to {ml_query:?}"));
                }
                if focused_key.is_some() {
                    return Err(format!("{at}: Esc from markups search left Rune focused key {focused_key:?}"));
                }
                if armed != m.tool_armed {
                    return Err(format!("{at}: Esc from markups search changed the armed tool to {armed}"));
                }
            }
            None => {}
        }
    }
    if step.action == Action::TypeAfterEscape {
        if step.before.fm_text != fm_text || step.before.nt_text != nt_text || step.before.notes_query != nt_query || step.before.markups_query != ml_query {
            return Err(format!("{at}: typing while idle mutated an editor or query"));
        }
    }
    Ok(())
}

pub(super) struct FocusEscapeHost;

impl Host for FocusEscapeHost {
    type App = Desktop;
    type Action = Step;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(NAME);
        std::fs::write(&path, fixture()).map_err(|e| Failure::assert(HOST, format!("write {}: {e}", path.display())))?;
        let desktop = Desktop::start(dir)?;
        desktop
            .run(move |rt| {
                rt.state.open_path(path);
                settle(rt);
                for _ in 0..240 {
                    let ready = rt.state.tab().is_some_and(|t| t.doc.is_some() && t.edit.fields.len() >= 2)
                        && note_contents(rt).as_deref() == Some(INITIAL_NOTE)
                        && rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("form-0-0"));
                    if ready {
                        break;
                    }
                    rt.invalidate();
                    rt.frame(FRAME);
                }
                let ready = rt.state.tab().is_some_and(|t| t.doc.is_some() && t.edit.fields.len() >= 2)
                    && note_contents(rt).as_deref() == Some(INITIAL_NOTE);
                if !ready {
                    return Err(format!("focus fixture did not finish opening with its fields and note (fields {:?})", rt.state.tab().map(|t| t.edit.fields.len())));
                }
                Ok(super::Snap::default())
            })
            .map_err(|e| Failure::assert(HOST, e))?;
        Ok(desktop)
    }

    fn act(&self, app: &mut Desktop, step: Step, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.clone();
        let label = format!("{HOST}/{:?}", step.action);
        app.run(move |rt| {
            perform(rt, &step, bug.as_deref())?;
            check(rt, &step)?;
            Ok(super::Snap::default())
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(&label, e))
    }
}

pub(super) struct FocusEscape;

impl Test for FocusEscape {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Esc hygiene across form text and combo fields, inline note editing, notes search and markups search, with Rune focus, keymap layers, stored values, undo state, queries and an armed markup tool checked after every step".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, FocusEscapeHost)
    }

    fn state(&self) -> Model {
        Model::initial()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m = &*w.state;
        if m.active.is_some() {
            return vec![Choice::exact(PressEscape).weight(10)];
        }
        let mut c = vec![
            Choice::exact(ToggleMarkupTool).weight(4),
            Choice::exact(EnterFormText).weight(4),
            Choice::exact(EnterFormChoice).weight(4),
            Choice::exact(EnterNotesSearch).weight(4),
            Choice::exact(EnterMarkupsSearch).weight(4),
            Choice::exact(TypeAfterEscape).weight(2),
        ];
        if note_matches(&m.notes_query) {
            c.push(Choice::exact(EnterNoteEdit).weight(4));
        }
        if m.notes_open {
            c.push(Choice::exact(CloseNotes).weight(1));
        } else {
            c.push(Choice::exact(OpenNotes).weight(2));
        }
        if m.markups_open {
            c.push(Choice::exact(CloseMarkups).weight(1));
        } else {
            c.push(Choice::exact(OpenMarkups).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        use Action::*;
        let m = &mut *w.state;
        let before = m.clone();
        match action {
            ToggleMarkupTool => m.tool_armed = !m.tool_armed,
            EnterFormText => {
                m.active = Some(Active::FormText);
                m.fm_text = "ZZZ".into();
            }
            EnterFormChoice => {
                m.active = Some(Active::FormChoice);
            }
            OpenNotes => m.notes_open = true,
            CloseNotes => m.notes_open = false,
            EnterNoteEdit => {
                m.notes_open = true;
                m.active = Some(Active::NoteEdit);
                m.nt_text = format!("{}draft", INITIAL_NOTE);
            }
            EnterNotesSearch => {
                m.notes_open = true;
                m.notes_query.push_str("init");
                m.active = Some(Active::NotesSearch);
            }
            OpenMarkups => m.markups_open = true,
            CloseMarkups => m.markups_open = false,
            EnterMarkupsSearch => {
                m.markups_open = true;
                m.markups_query.push_str("init");
                m.active = Some(Active::MarkupsSearch);
            }
            PressEscape => {
                if matches!(before.active, Some(Active::NoteEdit)) {
                    m.nt_text.clear();
                }
                m.active = None;
            }
            TypeAfterEscape => {}
        }
        m.step += 1;
        let after = m.clone();
        w.send(HOST, Step { action, before, after });
        Ok(())
    }
}
