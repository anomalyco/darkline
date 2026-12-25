//! Whose changes are unsaved edits, through the phones' C interface (reader_js_fire on an edit
//! session): the document's own scripts (it opening, its pages opening and closing, focus moving,
//! the pointer passing over a button, a timer, a print about to start) against the person's (a
//! button pressed, a value typed with the calculation after it), undo, saves, and scripts setting
//! `this.dirty` either way. After every step: the session is unsaved exactly when the person
//! changed something since its clean point (opened or saved, with what scripts did on their own
//! while nothing was unsaved), its journal is there exactly then, holding the person's edits after
//! the document's own, and `this.dirty` read what the person had unsaved.

use reader::{ReaderDocument, ReaderEdit, ReaderEditState, ReaderStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

use crate::common;

/// Planted in this host, not in the core: a press of the button is sent as the pointer passing
/// over it, so the person's change is taken for the document's own.
const BUG: &str = "press-as-hover";
const HOST: &str = "scripts";

fn action(code: &str) -> String {
    let mut out = String::from("<< /S /JavaScript /JS (");
    for c in code.chars() {
        match c {
            '\\' | '(' | ')' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out.push_str(") >>");
    out
}

/// Adds one to field `name`: every script here changes the document each time it runs.
fn bump(name: &str) -> String {
    format!(r#"getField("{name}").value = Number(getField("{name}").value) + 1;"#)
}

/// The form: `qty` typed by the person, `total` calculated from it; a push button whose press
/// counts in `clicks` and whose Focus, Blur, Mouse Enter and Mouse Exit count in `seen`, as the
/// document's opening, its page's opening and closing and a print about to start do. The page's
/// open script writes what `this.dirty` said into `said` (after setting it true), its close script
/// sets it false, and the document's script starts a timer that counts in `clock`.
fn fixture() -> Vec<u8> {
    let field = |name: &str, y: u32, extra: &str| format!("<< /FT /Tx /T ({name}) /V (0) /Type /Annot /Subtype /Widget /Rect [20 {y} 220 {}] /P 3 0 R /DA (/Helv 10 Tf 0 g) {extra}>>", y + 20);
    let seen = bump("seen");
    common::pdf(&[
        format!(
            "<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript 12 0 R >> /OpenAction {} /AA << /WP {} >> /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] /CO [5 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 11 0 R >> >> >> >>",
            action(&seen),
            action(&seen)
        ),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".into(),
        format!(
            "<< /Type /Page /Parent 2 0 R /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] /AA << /O {} /C {} >> >>",
            action(&format!(r#"getField("said").value = String(this.dirty); this.dirty = true; {seen}"#)),
            action(&format!("this.dirty = false; {seen}"))
        ),
        field("qty", 700, ""),
        field("total", 670, &format!("/AA << /C {} >> ", action(r#"event.value = Number(getField("qty").value) * 2;"#))),
        field("seen", 640, ""),
        field("said", 610, ""),
        field("clicks", 580, ""),
        field("clock", 550, ""),
        format!(
            "<< /FT /Btn /Ff 65536 /T (btn) /Type /Annot /Subtype /Widget /Rect [20 500 120 520] /P 3 0 R /AA << /U {} /Fo {seen} /Bl {seen} /E {seen} /X {seen} >> >>",
            action(&bump("clicks")),
            seen = action(&seen)
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Names [(init) 13 0 R] >>".into(),
        action(&format!("app.setInterval(function () {{ {} }}, 1000);", bump("clock"))),
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Who {
    Person,
    Document,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    /// The document's own: its page opening or closing, focus moving to or from the button, the
    /// pointer entering or leaving it, a print about to start.
    PageOpen,
    PageClose,
    Focus,
    Blur,
    Enter,
    Exit,
    WillPrint,
    /// The timer the open script started: it updates `clock` without an undo step.
    Tick,
    /// The person's: the button pressed, `qty` typed (`total` calculated after it).
    Press,
    Type(u32),
    Undo,
    Save,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    /// The document's own operations before the clean point, and whose each one after it is.
    pub settled: usize,
    pub after: Vec<Who>,
    pub qty: u32,
    /// Current `clock` value written by timer ticks, and what each recorded step restores on undo.
    pub clock: u32,
    pub step_clocks: Vec<u32>,
    pub pending_tick: Option<u32>,
    /// What the session had unsaved before the step (what `this.dirty` must have said).
    pub before: bool,
}

pub struct App {
    dir: PathBuf,
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    journals: CString,
    timer: u64,
    bug: bool,
}

// SAFETY: the handles are used from one thread at a time (tear calls hooks in turn).
unsafe impl Send for App {}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

impl App {
    fn fire(&self, event: Value) -> Result<Value, Failure> {
        let ev = CString::new(event.to_string()).map_err(|e| Failure::assert("event", e.to_string()))?;
        let json = unsafe { reader::reader_js_fire(self.edit, ev.as_ptr(), ptr::null()) };
        if json.is_null() {
            return status("js-fire", ReaderStatus::InvalidArgument).map(|_| Value::Null);
        }
        let text = unsafe { CStr::from_ptr(json) }.to_string_lossy().into_owned();
        serde_json::from_str(&text).map_err(|e| Failure::assert("js-json", e.to_string()))
    }

    fn event(kind: &str, extra: Value) -> Value {
        let mut v = serde_json::json!({ "schema": "reader.js_event/1", "kind": kind });
        if let (Some(o), Value::Object(x)) = (v.as_object_mut(), extra) {
            o.extend(x);
        }
        v
    }

    fn field(&self, name: &str) -> Result<String, Failure> {
        let mut f = ptr::null_mut();
        status("form-fields", unsafe { reader::reader_edit_form_fields(self.edit, 0, &mut f) })?;
        let (mut n, mut sn) = (0usize, 0usize);
        let items = unsafe { std::slice::from_raw_parts(reader::reader_fields_items(f, &mut n), n) };
        let strings = unsafe { std::slice::from_raw_parts(reader::reader_fields_strings(f, &mut sn), sn) };
        let text = |off: u32, len: u32| String::from_utf8_lossy(&strings[off as usize..(off + len) as usize]).into_owned();
        let value = items.iter().find(|i| text(i.name_offset, i.name_len) == name).map(|i| text(i.value_offset, i.value_len));
        unsafe { reader::reader_fields_free(f) };
        value.ok_or_else(|| Failure::assert("field", format!("no field {name}")))
    }

    /// The journal on disk: how many operations it holds (none: no journal).
    fn journaled(&self) -> Result<usize, Failure> {
        let mut s = ptr::null_mut();
        status("journals", unsafe { reader::reader_journals(self.journals.as_ptr(), &mut s) })?;
        let mut n = 0;
        let bytes = unsafe { std::slice::from_raw_parts(reader::reader_string_utf8(s, &mut n), n) };
        let list: Value = serde_json::from_slice(bytes).map_err(|e| Failure::assert("journals-json", e.to_string()))?;
        unsafe { reader::reader_string_free(s) };
        Ok(list.as_array().map_or(0, |a| a.iter().filter_map(|j| j["edits"].as_u64()).sum::<u64>() as usize))
    }
}

/// What a step answered: what the page's open script said `this.dirty` was.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    said: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    unsaved: bool,
    journaled: bool,
    /// Operations the journal on disk holds.
    journal: usize,
    qty: String,
    total: String,
    clock: String,
}

pub struct ScriptsHost;

impl Host for ScriptsHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let dir = common::trial_dir(ctx, "script-edits")?;
        let path = dir.join("form.pdf");
        common::ok("fixture", std::fs::write(&path, fixture()))?;
        let c = CString::new(path.display().to_string()).map_err(|e| Failure::assert("path", e.to_string()))?;
        let journals = CString::new(dir.join("journals").display().to_string()).map_err(|e| Failure::assert("path", e.to_string()))?;
        let mut doc = ptr::null_mut();
        status("open", unsafe { reader::reader_open_path(c.as_ptr(), ptr::null(), 0, &mut doc) })?;
        let mut edit = ptr::null_mut();
        status("edit-begin", unsafe { reader::reader_edit_begin(doc, ptr::null(), 0, journals.as_ptr(), ptr::null(), &mut edit) })?;
        if unsafe { reader::reader_js_begin(edit, true) } != 0 {
            return Err(Failure::assert("js-begin", "scripts didn't begin"));
        }
        let mut app = App { dir, doc, edit, journals, timer: 0, bug: ctx.bug.as_deref() == Some(BUG) };
        // The document opens: its script has started the timer.
        let opened = app.fire(App::event("open", serde_json::json!({})))?;
        app.timer = opened["timers"][0]["id"].as_u64().ok_or_else(|| Failure::assert("timer", format!("the open script started no timer: {opened}")))?;
        Ok(app)
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let btn = serde_json::json!({ "name": "btn" });
        let null = ptr::null_mut();
        let mut said = None;
        match action {
            Action::PageOpen => {
                app.fire(App::event("page_open", serde_json::json!({ "page": 0 })))?;
                said = Some(app.field("said")?);
            }
            Action::PageClose => drop(app.fire(App::event("page_close", serde_json::json!({ "page": 0 })))?),
            Action::Focus => drop(app.fire(App::event("focus", btn))?),
            Action::Blur => drop(app.fire(App::event("blur", btn))?),
            Action::Enter => drop(app.fire(App::event("mouse_enter", btn))?),
            Action::Exit => drop(app.fire(App::event("mouse_exit", btn))?),
            Action::WillPrint => drop(app.fire(App::event("doc_will_print", serde_json::json!({})))?),
            Action::Tick => drop(app.fire(App::event("timer", serde_json::json!({ "id": app.timer })))?),
            Action::Press => drop(app.fire(App::event(if app.bug { "mouse_enter" } else { "mouse_up" }, btn))?),
            Action::Type(v) => drop(app.fire(App::event("keystroke", serde_json::json!({ "name": "qty", "value": v.to_string(), "commit": true })))?),
            Action::Undo => status("undo", unsafe { reader::reader_edit_undo(app.edit, null) })?,
            Action::Save => status("save", unsafe { reader::reader_edit_save(app.edit, -1, ptr::null_mut(), null) })?,
        }
        Ok(Reply { said })
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let mut st = ReaderEditState::default();
            status("edit-state", unsafe { reader::reader_edit_state(app.edit, &mut st) })?;
            Ok(Shown { unsaved: st.unsaved == 1, journaled: st.journaled == 1, journal: app.journaled()?, qty: app.field("qty")?, total: app.field("total")?, clock: app.field("clock")? })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: App, _ctx: &HostCtx) {
        unsafe {
            reader::reader_edit_end(app.edit);
            reader::reader_close(app.doc);
        }
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct ScriptEditsTest;

impl Test for ScriptEditsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "script-edits".into(),
            description: Some("Only the person's changes are unsaved edits: the document's own scripts (open, pages, focus, hover, timers, print) against presses and typing, and this.dirty set either way".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ScriptsHost)
    }

    fn state(&self) -> State {
        // The open script's change is the document as it opens.
        State { settled: 1, step_clocks: vec![0], ..Default::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c: Vec<Choice<Action>> = [Action::PageOpen, Action::PageClose, Action::Focus, Action::Blur, Action::Enter, Action::Exit, Action::WillPrint, Action::Tick]
            .into_iter()
            .map(Choice::exact)
            .collect();
        c.push(Choice::exact(Action::Press).weight(3));
        c.push(Choice::exact(Action::Type((s.qty + 1) % 10)).weight(3));
        // Undo takes back the person's steps (and the document's after them); taking back what
        // the document did on its own before is the person's own change, not this test's.
        if !s.after.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(2));
        }
        c.push(Choice::exact(Action::Save));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        s.before = !s.after.is_empty();
        let who = match &action {
            Action::Press | Action::Type(_) => Some(Who::Person),
            Action::Tick | Action::Undo | Action::Save => None,
            _ => Some(Who::Document),
        };
        match (&action, who) {
            // The document's own on a document with nothing unsaved is its clean point.
            (_, Some(Who::Document)) if s.after.is_empty() => {
                s.settled += 1;
                if s.step_clocks.is_empty() {
                    s.step_clocks.push(s.pending_tick.take().unwrap_or(s.clock));
                } else {
                    s.pending_tick = None;
                    s.step_clocks.push(s.clock);
                }
            }
            (_, Some(w)) => {
                s.after.push(w);
                if s.step_clocks.is_empty() {
                    s.step_clocks.push(s.pending_tick.take().unwrap_or(s.clock));
                } else {
                    s.pending_tick = None;
                    s.step_clocks.push(s.clock);
                }
            }
            (Action::Tick, None) => {
                s.pending_tick.get_or_insert(s.clock);
                s.clock += 1;
            }
            (Action::Undo, None) => {
                s.after.pop();
                s.pending_tick = None;
                if let Some(prev) = s.step_clocks.pop() {
                    s.clock = prev;
                }
            }
            (Action::Save, None) => {
                (s.settled, s.after) = (0, Vec::new());
                s.step_clocks.clear();
                s.pending_tick = None;
            }
            _ => {}
        }
        if let Action::Type(v) = action {
            s.qty = v;
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &*w.state;
        let r: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        if let Some(said) = r.said {
            // Set true by the script itself just before, and false on the page closing: it says
            // the person's unsaved changes all the same.
            expect_eq!("this-dirty-is-the-persons", said, s.before.to_string());
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let app = shown.map_err(|e| Failure::assert("read-session", e))?;
        let unsaved = !s.after.is_empty();
        expect_eq!("unsaved-is-the-persons-changes", app.unsaved, unsaved);
        expect_eq!("journaled", app.journaled, unsaved);
        // The journal: none without the person's changes; with them, the document's own before
        // the clean point, then the person's (and the document's after them).
        expect_eq!("journal", app.journal, if unsaved { s.settled + s.after.len() } else { 0 });
        expect_eq!("total-calculated", app.total, (app.qty.parse::<u32>().unwrap_or(0) * 2).to_string());
        expect_eq!("clock", app.clock, s.clock.to_string());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ScriptEditsTest)]
}