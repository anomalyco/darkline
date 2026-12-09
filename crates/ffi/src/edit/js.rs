//! Document JavaScript through an edit session: a script's events arrive as JSON, run
//! synchronously in the document's confined VM (`reader-js`), and come back as JSON: what to
//! show, what to ask, and the fields the run changed. Nothing calls back into the app.
//!
//! - `reader_document_javascript` says, from the catalog alone, whether a document carries
//!   scripts: a few dictionary lookups at open, no VM, no page scan.
//! - `reader_js_begin` gives a session its scripts (or takes them away); a session with no scripts
//!   never builds one, and a document whose catalog has none never reaches the VM at all.
//! - `reader_js_fire` runs one event (`reader.js_event/1`, with the answers already given in
//!   `reader.js_answers/1`) and returns `reader.js/1`: whether it completed, the prompts still
//!   waiting, the effects the app performs through its own paths, the diagnostics, the pages to
//!   draw again, and, for a keystroke, the text and selection to show.
//! - A run's changes are applied as one `Op::UpdateForm`: one undo step, one journal write, and
//!   the fields' appearances regenerated, exactly as a form fill is.
//!
//! A prompt without an answer pauses the run; the app shows it, then calls `reader_js_fire` again
//! with the same event and the answer. The session restores its starting snapshot and replays, so
//! the script sees one deterministic run. There are no function pointers and no threads of the
//! VM's own.

use super::*;
use reader_js::{JsOutcome, JsSession, KeystrokeOutcome, PromptAnswers};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use reader_ops::action::{ActionEffect, ActionHost, AlertKind, DocViewState, HostPrompt, PromptAnswer};
use reader_ops::edit::EditDoc;
use serde_json::{Map, Value, json};

/// What a document's catalog says about scripts (`reader_document_javascript`, reader-core's
/// `JsProbe`): a hint, read at open. A page's, a field's or an annotation's `/AA` isn't in the
/// catalog, so a document whose catalog has none may still run a field's script.
pub const READER_JS_HAS_NAMES: u32 = 1;
pub const READER_JS_HAS_OPEN_ACTION: u32 = 1 << 1;
/// Its `/OpenAction`, or an action its `/Next` chains to, is JavaScript.
pub const READER_JS_HAS_OPEN_ACTION_JS: u32 = 1 << 2;
pub const READER_JS_HAS_DOC_ACTIONS: u32 = 1 << 3;
pub const READER_JS_HAS_ACROFORM: u32 = 1 << 4;
pub const READER_JS_HAS_CALCULATION_ORDER: u32 = 1 << 5;
pub const READER_JS_HAS_XFA: u32 = 1 << 6;

/// `reader_js_state`'s bits: a session has scripts (`reader_js_begin` with `enabled`), and its VM
/// is still usable, not poisoned by a limit, read-only (certified `/DocMDP /P = 1`) or holding
/// timers.
pub const READER_JS_ACTIVE: u32 = 1;
pub const READER_JS_ENABLED: u32 = 1 << 1;
pub const READER_JS_POISONED: u32 = 1 << 2;
pub const READER_JS_READONLY: u32 = 1 << 3;
pub const READER_JS_PENDING_TIMERS: u32 = 1 << 4;

// This thread's `reader.js/1`, valid until the thread's next `reader_js_fire`: JSON escapes a NUL,
// so a NUL-terminated string carries the whole value, and no result needs freeing.
thread_local! {
    static JS_JSON: RefCell<CString> = RefCell::new(CString::default());
}

/// A session's document scripts, on a thread of their own. The engine's VM belongs to the thread
/// that made it (`LiveSession` is `!Send`: its native functions are kept in that thread's storage),
/// while a session's calls come from whatever thread runs the app's queue: a serial GCD queue or a
/// Kotlin dispatcher moves between threads, and on another thread none of the prelude's functions
/// were found, so a keystroke failed to build its event and the typing was refused ("the prelude
/// could not build the event"). Every call is handed to this thread and waited for; the VM is
/// made and dropped there too.
pub(crate) struct Scripts {
    jobs: Option<mpsc::Sender<Job<'static>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Work for the scripts' thread, with its session; `'static` once it's sent (`Scripts::run`).
type Job<'a> = Box<dyn FnOnce(&mut Option<JsSession>) + Send + 'a>;

/// A main thread's stack, not a queue's (512 KiB): the engine budgets 512 KiB from each entry.
const SCRIPTS_STACK: usize = 8 << 20;

impl Scripts {
    pub(crate) fn new(doc: &EditDoc) -> Result<Scripts, Fail> {
        let (jobs, rx) = mpsc::channel::<Job<'static>>();
        let thread = std::thread::Builder::new()
            .name("document scripts".into())
            .stack_size(SCRIPTS_STACK)
            .spawn(move || {
                let mut js = None;
                while let Ok(job) = rx.recv() {
                    job(&mut js);
                }
            })
            .map_err(|e| Fail(ReaderStatus::Internal, format!("no thread for the document's scripts: {e}")))?;
        let s = Scripts { jobs: Some(jobs), thread: Some(thread) };
        s.run(|js| JsSession::new(doc).map(|made| *js = Some(made)))??;
        Ok(s)
    }

    /// `f` run on the scripts' thread with its session, waited for.
    pub(crate) fn with<R: Send>(&self, f: impl FnOnce(&mut JsSession) -> R + Send) -> Result<R, Fail> {
        self.run(|js| js.as_mut().map(f))?.ok_or_else(|| Fail(ReaderStatus::Internal, "the document's scripts never started".into()))
    }

    fn run<R: Send>(&self, f: impl FnOnce(&mut Option<JsSession>) -> R + Send) -> Result<R, Fail> {
        let (back, answer) = mpsc::sync_channel(1);
        let job: Job<'_> = Box::new(move |js| {
            let _ = back.send(catch_unwind(AssertUnwindSafe(|| f(js))));
        });
        // SAFETY: the job borrows from this call's caller, and this call returns only once the job
        // has run (its answer is what's waited for) or can never run (refused, or its thread gone,
        // when it's dropped unrun): nothing it borrows is used after.
        let job = unsafe { std::mem::transmute::<Job<'_>, Job<'static>>(job) };
        let gone = || Fail(ReaderStatus::Internal, "the document's scripts' thread has ended".into());
        self.jobs.as_ref().ok_or_else(gone)?.send(job).map_err(|_| gone())?;
        match answer.recv() {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            Err(_) => Err(gone()),
        }
    }
}

impl Drop for Scripts {
    /// The VM is dropped on its own thread (its native functions are that thread's to let go).
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The host a run sees: its prompts come only from the answers the caller gave (a prompt without
/// one pauses the run), and its effects come back in the `reader.js/1` JSON, never performed here.
struct JsHost {
    pages: usize,
    title: String,
    /// The person's unsaved changes (`Session::unsaved`): what `this.dirty` reads.
    unsaved: bool,
}

impl ActionHost for JsHost {
    fn doc_view(&self) -> DocViewState {
        DocViewState { page: 0, num_pages: self.pages, zoom: 1.0, title: self.title.clone(), unsaved: self.unsaved, ..DocViewState::default() }
    }

    fn resolve_prompt(&mut self, _id: u32, _prompt: &HostPrompt) -> Option<PromptAnswer> {
        // The caller's answers are handed to the session itself; a replay of a paused event uses
        // exactly those (the session memoizes its clock and randomness).
        None
    }

    fn emit(&mut self, _effect: ActionEffect) {
        // The run's effects are in its outcome (`reader.js/1`): nothing runs here.
    }
}

/// One event as `reader.js_event/1` carries it.
struct JsEvent {
    kind: String,
    page: usize,
    /// The field's fully qualified name.
    name: String,
    /// The field's id (`ReaderField::id`), for a caller that has only that.
    field: Option<u64>,
    value: String,
    change: String,
    sel_start: usize,
    sel_end: usize,
    commit: bool,
    commit_key: i64,
    /// A choice's options picked (`choose`), by index.
    picked: Vec<usize>,
    /// A reset's fields (`reset`; none: every field), or every field but them (`exclude`).
    fields: Vec<String>,
    exclude: bool,
    /// A timer's id (`timer`), from `reader.js/1`'s `timers`.
    timer: u32,
}

/// A text event's result, as `reader.js/1` gives it.
struct Key {
    accepted: bool,
    text: String,
    sel_start: usize,
    sel_end: usize,
}

fn number(v: Option<&Value>, default: u64) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)).unwrap_or(default),
        Some(Value::Bool(b)) => u64::from(*b),
        _ => default,
    }
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn parse_event(s: &str) -> Result<JsEvent, Fail> {
    let v: Value = serde_json::from_str(s).map_err(|e| bad(&format!("the event isn't JSON: {e}")))?;
    if v.get("schema").is_some_and(|schema| schema.as_str() != Some("reader.js_event/1")) {
        return Err(bad("the event isn't reader.js_event/1"));
    }
    let kind = v.get("kind").and_then(Value::as_str).ok_or_else(|| bad("the event has no kind"))?.to_string();
    Ok(JsEvent {
        kind,
        page: number(v.get("page"), 0) as usize,
        name: text_of(v.get("name")),
        field: v.get("field").and_then(Value::as_u64),
        value: text_of(v.get("value")),
        change: text_of(v.get("change")),
        sel_start: number(v.get("sel_start"), 0) as usize,
        sel_end: number(v.get("sel_end"), 0) as usize,
        commit: v.get("commit").and_then(Value::as_bool).or_else(|| v.get("will_commit").and_then(Value::as_bool)).unwrap_or(false),
        commit_key: number(v.get("commit_key"), 0) as i64,
        picked: v.get("picked").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(|i| i as usize).collect()).unwrap_or_default(),
        fields: v.get("fields").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        exclude: v.get("exclude").and_then(Value::as_bool).unwrap_or(false),
        timer: number(v.get("id"), 0) as u32,
    })
}

/// The answers already given (`reader.js_answers/1`): a button index for an alert (0 the first,
/// 1 the second), text for a response.
fn parse_answers(s: Option<&str>) -> Result<PromptAnswers, Fail> {
    let mut out = PromptAnswers::new();
    let Some(s) = s else { return Ok(out) };
    let v: Value = serde_json::from_str(s).map_err(|e| bad(&format!("the answers aren't JSON: {e}")))?;
    if v.get("schema").is_some_and(|schema| schema.as_str() != Some("reader.js_answers/1")) {
        return Err(bad("the answers aren't reader.js_answers/1"));
    }
    let Some(map) = v.get("answers").and_then(Value::as_object) else { return Ok(out) };
    for (id, answer) in map {
        let id: u32 = id.parse().map_err(|_| bad(&format!("{id} isn't a prompt id")))?;
        let answer = match answer {
            Value::Number(n) => match n.as_u64() {
                Some(0) => PromptAnswer::Ok,
                Some(1) => PromptAnswer::Cancel,
                Some(i) => PromptAnswer::Text(i.to_string()),
                None => return Err(bad(&format!("prompt {id}'s answer isn't a button index"))),
            },
            Value::String(text) => PromptAnswer::Text(text.clone()),
            Value::Bool(ok) => {
                if *ok {
                    PromptAnswer::Ok
                } else {
                    PromptAnswer::Cancel
                }
            }
            _ => return Err(bad(&format!("prompt {id}'s answer isn't a number or text"))),
        };
        out.insert(id, answer);
    }
    Ok(out)
}

fn name_of(doc: &EditDoc, event: &JsEvent) -> Result<String, Fail> {
    if !event.name.is_empty() {
        return Ok(event.name.clone());
    }
    let id = event.field.ok_or_else(|| bad("the event names no field"))?;
    reader_ops::edit::forms::fields(doc).into_iter().find(|f| id_of(f.field) == id).map(|f| f.name).ok_or_else(|| bad(&format!("no form field {id}")))
}

fn run_event(js: &mut JsSession, doc: &EditDoc, event: &JsEvent, answers: &PromptAnswers, host: &mut JsHost) -> Result<(JsOutcome, Option<Key>), Fail> {
    let page = |p: usize| {
        if p < doc.page_count() {
            Ok(p)
        } else {
            Err(Fail(ReaderStatus::PageOutOfRange, format!("page {p} is out of range (the document has {} pages)", doc.page_count())))
        }
    };
    let outcome = match event.kind.as_str() {
        "open" => js.open(doc, host, answers),
        "page_open" => js.page_open(doc, page(event.page)?, host, answers),
        "page_close" => js.page_close(doc, page(event.page)?, host, answers),
        "keystroke" if event.commit => return keystroke(js.commit_text(doc, &name_of(doc, event)?, &event.value, event.commit_key, host, answers)),
        "keystroke" => return keystroke(js.keystroke(doc, &name_of(doc, event)?, &event.value, &event.change, event.sel_start, event.sel_end, host, answers)),
        "validate" => return keystroke(js.commit_text(doc, &name_of(doc, event)?, &event.value, event.commit_key, host, answers)),
        "calculate" => js.calculate_now(doc, host, answers),
        "click" => js.click_pushbutton(doc, &name_of(doc, event)?, host, answers),
        "toggle" => js.toggle_button(doc, &name_of(doc, event)?, host, answers),
        "choose" => js.select_choice(doc, &name_of(doc, event)?, &event.picked, host, answers),
        "reset" => js.reset_fields(doc, &event.fields, event.exclude, host, answers),
        "timer" => js.fire_timer(event.timer, doc, host, answers),
        "focus" => js.focus(doc, &name_of(doc, event)?, host, answers),
        "blur" => js.blur(doc, &name_of(doc, event)?, host, answers),
        "mouse_enter" => js.mouse_enter(doc, &name_of(doc, event)?, host, answers),
        "mouse_exit" => js.mouse_exit(doc, &name_of(doc, event)?, host, answers),
        "mouse_down" => js.mouse_down(doc, &name_of(doc, event)?, host, answers),
        "mouse_up" => js.mouse_up(doc, &name_of(doc, event)?, host, answers),
        "doc_will_save" => js.will_save(doc, host, answers),
        "doc_did_save" => js.did_save(doc, host, answers),
        "doc_will_print" => js.will_print(doc, host, answers),
        "doc_did_print" => js.did_print(doc, host, answers),
        "doc_will_close" => js.will_close(doc, host, answers),
        other => return Err(bad(&format!("no JavaScript event kind {other}"))),
    };
    Ok((outcome, None))
}

fn keystroke(k: KeystrokeOutcome) -> Result<(JsOutcome, Option<Key>), Fail> {
    Ok((k.js, Some(Key { accepted: k.accepted, text: k.text, sel_start: k.sel_start, sel_end: k.sel_end })))
}

fn icon(kind: AlertKind) -> &'static str {
    match kind {
        AlertKind::Error => "error",
        AlertKind::Warning => "warning",
        AlertKind::Info => "info",
        AlertKind::Status => "status",
    }
}

fn prompt_json((id, prompt): &(u32, HostPrompt)) -> Value {
    match prompt {
        HostPrompt::Alert { title, message, kind, buttons } => json!({"id": id, "kind": "alert", "icon": icon(*kind), "buttons": buttons, "title": title, "message": message}),
        HostPrompt::Response { title, question, default, password } => json!({"id": id, "kind": "response", "title": title, "question": question, "default": default, "password": password}),
    }
}

fn ocg_json(changes: &[reader_core::OcgStateChange]) -> Value {
    Value::Array(
        changes
            .iter()
            .map(|change| match change {
                reader_core::OcgStateChange::On(groups) => json!({"on": groups}),
                reader_core::OcgStateChange::Off(groups) => json!({"off": groups}),
                reader_core::OcgStateChange::Toggle(groups) => json!({"toggle": groups}),
            })
            .collect(),
    )
}

/// A submit destination's refusal, as the phones read it (null: a public https host; "http": no
/// encryption; "private": a local or private host; "scheme": anything else). The desktop classifies
/// in reader_core::url itself.
fn submit_refusal(url: &str) -> Value {
    match reader_core::url::check_submit_url(url) {
        Ok(_) => Value::Null,
        Err(reader_core::url::SubmitUrlError::Unencrypted { .. }) => json!("http"),
        Err(reader_core::url::SubmitUrlError::PrivateAddress { .. }) => json!("private"),
        Err(reader_core::url::SubmitUrlError::UnsupportedScheme) => json!("scheme"),
    }
}

fn effect_json(effect: &ActionEffect, doc: &EditDoc) -> Value {
    match effect {
        ActionEffect::GoTo { page, top } => json!({"kind": "goto", "page": page, "top": top}),
        // The dialog must show the host the way the resolver sees it (punycode), never the native-script form a homograph uses; and it must say when the address carries the form's own text, which opening it would share.
        ActionEffect::OpenUri { uri } => json!({
            "kind": "open_uri",
            "uri": uri,
            "display_host": reader_core::url::display_host_of(uri),
            "leaked_fields": reader_ops::action::leaked_fields_in_doc(uri, doc),
        }),
        ActionEffect::Beep => json!({"kind": "beep"}),
        ActionEffect::Print => json!({"kind": "print"}),
        ActionEffect::ResetForm { fields, exclude } => json!({"kind": "reset_form", "fields": fields, "exclude": exclude}),
        ActionEffect::SubmitForm { url, fields, flags } => json!({
            "kind": "submit_form",
            "url": url,
            "fields": fields,
            "flags": flags,
            "display_host": reader_core::url::display_host_of(url),
            "refused": submit_refusal(url),
        }),
        ActionEffect::SetFocus { field } => json!({"kind": "focus", "field": field}),
        ActionEffect::SetOcgState { changes, preserve_rb } => json!({"kind": "set_ocg_state", "changes": ocg_json(changes), "preserve": preserve_rb}),
        ActionEffect::FieldError { field, message } => json!({"kind": "field_error", "field": field, "message": message}),
        ActionEffect::ConsoleLog { message } => json!({"kind": "log", "message": message}),
        ActionEffect::LaunchRequested { target } => json!({"kind": "launch", "target": target}),
    }
}

/// `reader.js/1`: the run's outcome, the prompts still waiting, the effects, and (for a text
/// event) the text and selection to show.
fn outcome_json(outcome: &JsOutcome, key: Option<&Key>, dirty: &[ReaderDirty], timers: &[(u32, i64)], doc: &EditDoc) -> Result<Vec<u8>, Fail> {
    let mut o = Map::new();
    o.insert("schema".into(), json!("reader.js/1"));
    o.insert("complete".into(), json!(outcome.complete));
    o.insert("converged".into(), json!(outcome.converged));
    o.insert("user_initiated".into(), json!(outcome.user_initiated));
    o.insert("pending".into(), Value::Array(outcome.pending.iter().map(prompt_json).collect()));
    o.insert("effects".into(), Value::Array(outcome.effects.iter().map(|e| effect_json(e, doc)).collect()));
    o.insert("diagnostics".into(), json!(outcome.diagnostics));
    let mut pages: Vec<u32> = dirty.iter().map(|d| d.page).collect();
    pages.sort_unstable();
    pages.dedup();
    o.insert("dirty_pages".into(), json!(pages));
    o.insert("timers".into(), Value::Array(timers.iter().map(|(id, at)| json!({"id": id, "at": at})).collect()));
    if let Some(k) = key {
        o.insert("accepted".into(), json!(k.accepted));
        o.insert("text".into(), json!(k.text));
        o.insert("sel_start".into(), json!(k.sel_start));
        o.insert("sel_end".into(), json!(k.sel_end));
    }
    serde_json::to_vec(&Value::Object(o)).map_err(|e| Fail(ReaderStatus::Internal, e.to_string()))
}

unsafe fn fire(edit: *mut ReaderEdit, event: *const c_char, answers: *const c_char) -> Result<Vec<u8>, Fail> {
    let event = parse_event(unsafe { text_arg(event, "the event") }?.ok_or_else(|| bad("no event"))?)?;
    let answers = parse_answers(unsafe { text_arg(answers, "the answers") }?)?;
    unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            if !s.js_enabled {
                return Err(bad("scripts are off for this session: reader_js_begin with enabled"));
            }
            if s.js.is_none() {
                s.js = Some(Scripts::new(&s.doc)?);
            }
            let (title, unsaved) = (s.file_stem(), s.unsaved());
            let (mut outcome, key, timers) = {
                let Session { doc, js, .. } = &mut *s;
                let js = js.as_ref().expect("made just above");
                let doc = &*doc;
                let mut host = JsHost { pages: doc.page_count(), title, unsaved };
                js.with(|js| run_event(js, doc, &event, &answers, &mut host).map(|(outcome, key)| (outcome, key, js.pending_timers())))??
            };
            let mut dirty = Vec::new();
            if outcome.complete && let Some(op) = outcome.op.take() {
                if event.kind == "timer" {
                    s.apply_unrecorded(op)?;
                } else {
                    // What the document's own scripts do, not the person (it opening, its pages
                    // opening and closing, focus moving, a save or print: `JsOutcome::user`), isn't
                    // an edit on its own: on a document with nothing unsaved it's the document as
                    // it is, not a change to save or ask about.
                    let clean = !outcome.user && !s.unsaved();
                    s.apply(vec![op])?;
                    if clean {
                        s.settle_clean();
                    }
                }
                dirty = s.dirty.clone();
            }
            outcome_json(&outcome, key.as_ref(), &dirty, &timers, &s.doc)
        })
    }
}

/// The print job of the document as edited, written to `path` (UTF-8): every page, form values
/// drawn and annotations flattened by their Print flag, with no form, actions or JavaScript left in
/// it (reader-ops' print-ready PDF), so whatever spools it can't run a document's scripts or redraw
/// its fields. A scripted document prints this after its Will Print scripts ran; any other prints
/// its own file. READER_STATUS_UNSUPPORTED when the document doesn't allow printing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_print_copy(edit: *const ReaderEdit, path: *const c_char) -> ReaderStatus {
    call(|| unsafe {
        let path = PathBuf::from(text_arg(path, "the path")?.ok_or_else(|| bad("no path"))?);
        let doc = session(edit, std::ptr::null_mut(), |s| Ok(s.doc.clone()))?;
        reader_ops::print::print_document(&doc, &reader_ops::print::PrintOptions::all(doc.page_count()), &path)?;
        Ok(())
    })
}

/// What the document's catalog says about scripts (`READER_JS_*` bits): cheap (a few dictionary
/// lookups, no VM, no page scan), and zero for a document without scripts. 0 without a document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_document_javascript(document: *const ReaderDocument) -> u32 {
    get(0, || unsafe { document.as_ref() }.map_or(0, |d| d.doc.js_probe().bits() as u32))
}

/// Give the session its document's scripts (`enabled` true), building the VM lazily on the first
/// event, or take them away (`enabled` false: the VM is dropped). A session with scripts that
/// never runs an event pays no VM. Returns READER_STATUS_OK, or a status for a failure.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_js_begin(edit: *const ReaderEdit, enabled: bool) -> c_int {
    call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            s.js_enabled = enabled;
            if !enabled {
                s.js = None;
            } else if s.js.is_none() {
                s.js = Some(Scripts::new(&s.doc)?);
            }
            Ok(())
        })
    }) as c_int
}

/// End the session's scripts: a document's `/AA /WC` runs if it has scripts, then the VM and its
/// state are dropped. Null does nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_js_end(edit: *mut ReaderEdit) {
    if edit.is_null() {
        return;
    }
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            if let Some(js) = s.js.take() {
                let mut host = JsHost { pages: s.doc.page_count(), title: s.file_stem(), unsaved: s.unsaved() };
                let doc = &s.doc;
                let _ = js.with(|js| drop(js.will_close(doc, &mut host, &PromptAnswers::new())));
            }
            s.js_enabled = false;
            Ok(())
        })
    });
}

/// `READER_JS_*` bits for the session now: active, enabled, poisoned, read-only, timers pending.
/// 0 for no session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_js_state(edit: *const ReaderEdit) -> u32 {
    get(0, || unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            let mut bits = 0;
            if s.js_enabled {
                bits |= READER_JS_ENABLED;
            }
            if let Some(js) = s.js.as_ref() {
                bits |= READER_JS_ACTIVE;
                bits |= js.with(|js| {
                    let mut bits = 0;
                    if js.is_poisoned() {
                        bits |= READER_JS_POISONED;
                    }
                    if js.is_read_only() {
                        bits |= READER_JS_READONLY;
                    }
                    if !js.pending_timers().is_empty() {
                        bits |= READER_JS_PENDING_TIMERS;
                    }
                    bits
                })?;
            }
            Ok(bits)
        })
        .unwrap_or(0)
    })
}

/// Run one event (`reader.js_event/1` JSON) with the answers already given (`reader.js_answers/1`
/// JSON, null for none), synchronously, and return `reader.js/1` JSON: `complete` (false: a prompt
/// waits), `pending` (each with `id`, and an alert's icon, title and message or a response's
/// question, default and password), `effects` (goto, open_uri, beep, print, reset_form,
/// submit_form, focus, set_ocg_state, field_error, log, launch; an `open_uri` also carries
/// `display_host` and `leaked_fields`, the form's fields whose values its query or fragment
/// holds), `converged`, `diagnostics`,
/// `dirty_pages`, `timers` (each armed timer's `id` and when it's due, `at` in epoch ms, earliest
/// first: fire it as a `timer` event), and for a keystroke or a commit `accepted`, `text`,
/// `sel_start`, `sel_end`. Kinds besides the page's, the document's and a field's own: `toggle` (a
/// check box or radio group, by `name`), `choose` (a choice's `picked` option indices), `reset`
/// (`fields` back to their defaults, every one but them with `exclude`, all with none) and `timer`
/// (`id`).
/// A complete run's field changes are applied as one undo step before it returns. A paused run
/// changes nothing: answer it, then call again with the same event. The JSON is UTF-8, valid on
/// this thread until its next reader_js_fire; null on failure (reader_last_error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_js_fire(edit: *mut ReaderEdit, event: *const c_char, answers: *const c_char) -> *mut c_char {
    let mut out = std::ptr::null_mut();
    let status = call(|| {
        let utf8 = unsafe { fire(edit, event, answers) }?;
        let c = CString::new(utf8).map_err(|_| Fail(ReaderStatus::Internal, "the effect JSON holds a NUL".into()))?;
        out = JS_JSON.with(|b| {
            *b.borrow_mut() = c;
            b.borrow().as_ptr().cast_mut()
        });
        Ok(())
    });
    if status == ReaderStatus::Ok { out } else { std::ptr::null_mut() }
}