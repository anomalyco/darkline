//! Sending a form through an edit session: the desktop's and the phones' own pipeline
//! (`reader-ops`' `action::submit`), read from the document as it is and never changing it.
//!
//! - `reader_edit_submit_prepare` classifies and serializes: a refused destination (automatic,
//!   plain http, local/private, another scheme) or the whole request (URL, format, fields) for a
//!   confirmation dialog. It reads the form only: no appearance is regenerated, no undo step made,
//!   no journal written, and the document's clean state never changes.
//! - `reader_edit_submit_send` prepares again and sends it over HTTPS, re-checking the destination
//!   and every redirect inside the core. The response body is never read.
//!
//! Both return a thread-local UTF-8 JSON string (valid until the thread's next call): the app
//! shows the dialog and the outcome, and calls send off its UI thread.

use super::*;
use reader_ops::action::submit::{
    self, PreparedSubmit, SubmitDecision, SubmitOutcome, SubmitRefusal,
};
use serde_json::{Map, Value, json};

// This thread's JSON, valid until the thread's next submit call: JSON escapes a NUL, so a
// NUL-terminated string carries the whole value, and no result needs freeing.
thread_local! {
    static SUBMIT_JSON: RefCell<CString> = RefCell::new(CString::default());
}

/// The field names a submit names (`reader.edit_submit_fields/1`): a JSON array of strings, or an
/// object with a `fields` array. Null or empty names none (every field, unless the Include flag is
/// set).
fn parse_fields(s: Option<&str>) -> Result<Vec<String>, Fail> {
    let Some(s) = s else { return Ok(Vec::new()) };
    if s.trim().is_empty() {
        return Ok(Vec::new());
    }
    let v: Value =
        serde_json::from_str(s).map_err(|e| bad(&format!("the fields aren't JSON: {e}")))?;
    let array = match &v {
        Value::Array(a) => a,
        Value::Object(o) => o
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("the fields object has no fields array"))?,
        Value::Null => return Ok(Vec::new()),
        _ => return Err(bad("the fields aren't a JSON array")),
    };
    array
        .iter()
        .map(|f| {
            f.as_str()
                .map(str::to_string)
                .ok_or_else(|| bad("a field name isn't a string"))
        })
        .collect()
}

fn refusal_json(refusal: &SubmitRefusal) -> Value {
    let mut o = Map::new();
    o.insert("decision".into(), json!("refused"));
    o.insert(
        "reason".into(),
        json!(match refusal {
            SubmitRefusal::Automatic { .. } => "auto",
            SubmitRefusal::Unencrypted { .. } => "http",
            SubmitRefusal::PrivateAddress { .. } => "private",
            SubmitRefusal::UnsupportedScheme => "scheme",
        }),
    );
    if let Some(host) = refusal.host() {
        o.insert("host".into(), json!(host));
    }
    Value::Object(o)
}

fn prepared_json(prepared: &PreparedSubmit) -> Value {
    json!({
        "decision": "confirm",
        "host": prepared.host,
        "url": prepared.url,
        "display_url": prepared.display_url,
        "format": prepared.format.wire(),
        "whole_document": prepared.whole_document,
        "fields": prepared.fields.iter().map(|(name, value)| json!({"name": name, "value": value})).collect::<Vec<_>>(),
    })
}

fn prepared(
    doc: &reader_ops::edit::EditDoc,
    url: &str,
    fields: &[String],
    flags: u32,
    user_initiated: bool,
) -> Result<SubmitDecision, Fail> {
    submit::prepare_submit(doc, url, fields, flags, user_initiated)
        .map_err(|e| Fail(ReaderStatus::Internal, e))
}

fn decision_json(decision: &SubmitDecision) -> Value {
    match decision {
        SubmitDecision::Refused(refusal) => refusal_json(refusal),
        SubmitDecision::Confirm(prepared) => prepared_json(prepared),
    }
}

fn outcome_json(outcome: &SubmitOutcome) -> Value {
    let mut o = Map::new();
    let (kind, host, status) = match outcome {
        SubmitOutcome::Sent { host, status } => ("sent", host, Some(*status)),
        SubmitOutcome::HttpError { host, status } => ("http_error", host, Some(*status)),
        SubmitOutcome::Unencrypted { host } => ("unencrypted", host, None),
        SubmitOutcome::PrivateAddress { host } => ("private", host, None),
        SubmitOutcome::NetworkError { host } => ("network", host, None),
        SubmitOutcome::BrowserBlocked { host } => ("browser_blocked", host, None),
    };
    o.insert("outcome".into(), json!(kind));
    o.insert("host".into(), json!(host));
    if let Some(status) = status {
        o.insert("status".into(), json!(status));
    }
    Value::Object(o)
}

/// The prepared submit as this thread's JSON string.
fn return_json(value: Value) -> Result<*mut c_char, Fail> {
    let utf8 =
        serde_json::to_vec(&value).map_err(|e| Fail(ReaderStatus::Internal, e.to_string()))?;
    let c = CString::new(utf8)
        .map_err(|_| Fail(ReaderStatus::Internal, "the submit JSON holds a NUL".into()))?;
    Ok(SUBMIT_JSON.with(|b| {
        *b.borrow_mut() = c;
        b.borrow().as_ptr().cast_mut()
    }))
}

/// Prepare a form submit (`reader.edit_submit/1`): `url`, `fields_json` (see
/// [`parse_fields`]), ISO 32000-1 Table 237 `flags`, and whether a person's click asked for it.
/// Returns `{"decision":"refused","reason":"auto"|"http"|"private"|"scheme","host":"…"}` or
/// `{"decision":"confirm","host":"…","url":"…","display_url":"…","format":"html"|"fdf"|"xfdf"|"pdf",
/// "whole_document":bool,"fields":[{"name":"…","value":"…"}]}`. The document is read only: no
/// undo step, journal write or clean-state change. Null on failure (reader_last_error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_submit_prepare(
    edit: *const ReaderEdit,
    url: *const c_char,
    fields_json: *const c_char,
    flags: u32,
    user_initiated: bool,
) -> *mut c_char {
    let mut out = std::ptr::null_mut();
    let status = call(|| {
        let url = unsafe { text_arg(url, "the URL") }?.ok_or_else(|| bad("no URL"))?;
        let fields = parse_fields(unsafe { text_arg(fields_json, "the fields") }?)?;
        let decision = unsafe {
            session(edit, std::ptr::null_mut(), |s| {
                prepared(&s.doc, url, &fields, flags, user_initiated)
            })
        }?;
        out = return_json(decision_json(&decision))?;
        Ok(())
    });
    if status == ReaderStatus::Ok {
        out
    } else {
        std::ptr::null_mut()
    }
}

/// Prepare and send a form submit, re-checking the destination (and every redirect) inside the
/// core; the response body is ignored. Returns `{"outcome":"sent"|"http_error"|"unencrypted"|
/// "private"|"network"|"browser_blocked","host":"…","status":200}` (`status` only for the first
/// two). Called on a background thread by the apps; never touches save, dirty or journal state.
/// Null on failure (reader_last_error).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_submit_send(
    edit: *const ReaderEdit,
    url: *const c_char,
    fields_json: *const c_char,
    flags: u32,
) -> *mut c_char {
    let mut out = std::ptr::null_mut();
    let status = call(|| {
        let url = unsafe { text_arg(url, "the URL") }?.ok_or_else(|| bad("no URL"))?;
        let fields = parse_fields(unsafe { text_arg(fields_json, "the fields") }?)?;
        let decision = unsafe {
            session(edit, std::ptr::null_mut(), |s| {
                prepared(&s.doc, url, &fields, flags, true)
            })
        }?;
        let outcome = match decision {
            SubmitDecision::Refused(refusal) => match refusal {
                SubmitRefusal::Unencrypted { host } => SubmitOutcome::Unencrypted { host },
                SubmitRefusal::PrivateAddress { host } => SubmitOutcome::PrivateAddress { host },
                SubmitRefusal::Automatic { host } => SubmitOutcome::NetworkError { host },
                SubmitRefusal::UnsupportedScheme => SubmitOutcome::NetworkError {
                    host: reader_core::url::display_host_of(url),
                },
            },
            SubmitDecision::Confirm(prepared) => submit::send_submit(&prepared),
        };
        out = return_json(outcome_json(&outcome))?;
        Ok(())
    });
    if status == ReaderStatus::Ok {
        out
    } else {
        std::ptr::null_mut()
    }
}
