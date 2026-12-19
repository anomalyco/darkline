//! Filling a form through its scripts, in one edit: open, the supplied values through their
//! keystroke and validation actions, the `/CO` calculation cascade, each changed field's `/F`
//! format, and one `Op::UpdateForm`. Nothing is written when a validation rejects, and the
//! caller gets the effects and diagnostics as data.
//!
//! A script that throws is not a rejection: what it said is reported with the values, which are
//! written as they would be with no scripts. Only a check that answers `event.rc = false`
//! refuses a value. Every value the fill reports filled is in the document: one its scripts took
//! but never wrote, or that couldn't run to their end, fails the fill instead.

use std::collections::BTreeMap;

use reader_ops::action::document_actions;
use reader_ops::edit::EditDoc;
use reader_ops::edit::Op;
use reader_ops::edit::forms::{self, FieldChange, Kind, Value};

use crate::JsSession;
use crate::headless::HeadlessHost;
use crate::session::PromptAnswers;

/// Whether a document carries a script anywhere: `/Names /JavaScript`, an open action, an
/// additional action, an annotation's action, or a field's.
pub fn has_scripts(doc: &EditDoc) -> bool {
    !document_actions(doc).scripts.is_empty()
}

/// What a headless fill is pinned to.
#[derive(Clone, Copy, Debug, Default)]
pub struct FillOptions {
    /// `Date.now()`.
    pub now_ms: i64,
    /// `Math.random()`'s seed.
    pub seed: u64,
}

/// One field's value before and after.
#[derive(Clone, Debug)]
pub struct FieldValue {
    pub field: String,
    pub from: String,
    pub to: String,
}

/// The effects and diagnostics one fill produced: a script's requests, recorded, never carried
/// out, and what it said.
#[derive(Clone, Debug, Default)]
pub struct ScriptRun {
    pub complete: bool,
    pub converged: bool,
    pub effects: Vec<reader_ops::action::ActionEffect>,
    pub prompts: Vec<reader_ops::action::HostPrompt>,
    pub diagnostics: Vec<String>,
}

/// What a fill did, for a report.
#[derive(Clone, Debug, Default)]
pub struct FillReport {
    /// The fields supplied, with their values before and after.
    pub filled: Vec<FieldValue>,
    /// Fields a calculation changed that the caller didn't supply.
    pub calculated: Vec<FieldValue>,
    pub scripts: ScriptRun,
}

impl FillReport {
    pub fn json(&self) -> serde_json::Value {
        use serde_json::json;
        let values = |list: &[FieldValue]| list.iter().map(|f| json!({"field": f.field, "from": f.from, "to": f.to})).collect::<Vec<_>>();
        json!({
            "filled": values(&self.filled),
            "calculated": values(&self.calculated),
            "scripts": {
                "ran": true,
                "complete": self.scripts.complete,
                "converged": self.scripts.converged,
                "effects": self.scripts.effects.iter().map(reader_ops::action::effect_json).collect::<Vec<_>>(),
                "prompts": self.scripts.prompts.iter().map(reader_ops::action::prompt_json).collect::<Vec<_>>(),
                "diagnostics": self.scripts.diagnostics,
            },
        })
    }
}

/// Why a fill stopped.
#[derive(Clone, Debug)]
pub struct FillError {
    /// `validation_failed`, `calculation_cycle`, `invalid_argument`, `script_error` (the scripts
    /// couldn't run to their end) or `not_filled` (a value was taken but never written).
    pub code: &'static str,
    pub field: Option<String>,
    pub message: String,
}

impl FillError {
    fn new(code: &'static str, field: Option<String>, message: impl Into<String>) -> FillError {
        FillError { code, field, message: message.into() }
    }

    fn validation(field: &str, message: impl Into<String>) -> FillError {
        FillError::new("validation_failed", Some(field.to_string()), message)
    }

    fn invalid(message: impl Into<String>) -> FillError {
        FillError::new("invalid_argument", None, message)
    }
}

impl std::fmt::Display for FillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.field, self.code) {
            (Some(field), "validation_failed") => write!(f, "{} rejected: {}", field, self.message),
            (Some(field), _) => write!(f, "{} not filled: {}", field, self.message),
            (None, _) => f.write_str(&self.message),
        }
    }
}

/// Fill `values` (field name, value) through the document's scripts: open, each value through its
/// keystroke and validation actions, the `/CO` cascade, then every changed field's format, applied
/// as one [`Op::UpdateForm`]. An `event.rc = false` stops here with the document unchanged.
pub fn fill(doc: &mut EditDoc, values: &[(String, Value)], options: &FillOptions) -> Result<FillReport, FillError> {
    let before = snapshot(doc);
    let mut session = JsSession::new(doc).map_err(|e| FillError::new("script_error", None, e.to_string()))?;
    let mut host = HeadlessHost::new(options.now_ms, options.seed);
    let answers = PromptAnswers::new();
    let mut changes: Vec<FieldChange> = Vec::new();
    let mut effects = Vec::new();

    let opened = session.open(doc, &mut host, &answers);
    if !opened.complete {
        return Err(other_error(&opened.diagnostics, "the document's open action did not finish"));
    }
    merge(&mut changes, opened.op);
    effects.extend(opened.effects);

    let all = forms::fields(doc);
    for (name, value) in values {
        let f = all.iter().find(|f| &f.name == name).ok_or_else(|| FillError::invalid(format!("no form field named {name:?}")))?;
        if f.read_only {
            return Err(FillError::invalid(format!("{name} is read-only")));
        }
        match &f.kind {
            Kind::Text { .. } | Kind::Check | Kind::Radio => {
                let text = match value {
                    Value::Text(s) => s.clone(),
                    Value::On(Some(s)) => s.clone(),
                    Value::On(None) => "Off".to_string(),
                    Value::Choice(v) => v.join(","),
                };
                let out = session.commit_text(doc, name, &text, 2, &mut host, &answers);
                effects.extend(out.js.effects.clone());
                taken(&out.js, out.accepted, name)?;
                written(&changes, &out.js.op, f, value_of(&f.kind, &out.text))?;
                merge(&mut changes, out.js.op);
            }
            Kind::Combo { .. } | Kind::List { .. } => {
                let chosen = match value {
                    Value::Choice(v) => v.clone(),
                    Value::Text(s) if s.is_empty() => Vec::new(),
                    Value::Text(s) => vec![s.clone()],
                    Value::On(Some(s)) => vec![s.clone()],
                    Value::On(None) => Vec::new(),
                };
                let indexes: Option<Vec<usize>> = chosen.iter().map(|c| f.options.iter().position(|(export, _)| export == c)).collect();
                match indexes {
                    Some(indexes) => {
                        let (out, accepted) = session.select_choice_checked(doc, name, &indexes, &mut host, &answers);
                        effects.extend(out.effects.clone());
                        taken(&out, accepted && !has_field_error(&out.effects), name)?;
                        written(&changes, &out.op, f, Value::Choice(chosen.clone()))?;
                        merge(&mut changes, out.op);
                    }
                    None => {
                        let text = chosen.join(",");
                        let out = session.commit_text(doc, name, &text, 2, &mut host, &answers);
                        effects.extend(out.js.effects.clone());
                        taken(&out.js, out.accepted, name)?;
                        written(&changes, &out.js.op, f, value_of(&f.kind, &out.text))?;
                        merge(&mut changes, out.js.op);
                    }
                }
            }
            Kind::PushButton | Kind::Signature | Kind::Unknown => return Err(FillError::invalid(format!("{name} is a button or a signature field: it isn't filled"))),
        }
    }

    let calculated = session.calculate_now(doc, &mut host, &answers);
    effects.extend(calculated.effects.clone());
    if !calculated.complete {
        return Err(other_error(&calculated.diagnostics, "the calculation cascade did not finish"));
    }
    if !calculated.converged {
        return Err(FillError::new("calculation_cycle", None, "the calculation order never settled (a /CO script changes its own input)"));
    }
    let converged = calculated.converged;
    merge(&mut changes, calculated.op);

    if !changes.is_empty() {
        doc.apply(Op::UpdateForm { changes, clear_need_appearances: true }).map_err(|e| FillError::new("script_error", None, e.to_string()))?;
    }

    let after = snapshot(doc);
    let supplied: BTreeMap<&str, ()> = values.iter().map(|(n, _)| (n.as_str(), ())).collect();
    let mut seen = std::collections::HashSet::new();
    let filled: Vec<FieldValue> = values
        .iter()
        .map(|(name, _)| name)
        .filter(|n| seen.insert(n.as_str()))
        .map(|name| FieldValue { field: name.clone(), from: before.get(name).cloned().unwrap_or_default(), to: after.get(name).cloned().unwrap_or_default() })
        .collect();
    let calculated: Vec<FieldValue> = after
        .iter()
        .filter(|(name, value)| !supplied.contains_key(name.as_str()) && before.get(*name) != Some(*value))
        .map(|(name, value)| FieldValue { field: name.clone(), from: before.get(name).cloned().unwrap_or_default(), to: value.clone() })
        .collect();

    effects.extend(host.effects.iter().cloned());
    Ok(FillReport { filled, calculated, scripts: ScriptRun { complete: true, converged, effects, prompts: host.prompts.clone(), diagnostics: session.diagnostics().to_vec() } })
}

/// Whether one field's events took its value: they ran to their end, and no check refused it.
fn taken(out: &crate::JsOutcome, accepted: bool, name: &str) -> Result<(), FillError> {
    if !out.complete {
        let message = out.diagnostics.last().cloned().unwrap_or_else(|| "its scripts did not run to their end".to_string());
        return Err(FillError::new("script_error", Some(name.to_string()), message));
    }
    if accepted {
        return Ok(());
    }
    if has_field_error(&out.effects) {
        return Err(validation_error(&out.effects, &out.diagnostics, name));
    }
    let message = out.diagnostics.last().cloned().unwrap_or_else(|| "the value was not taken".to_string());
    Err(FillError::new("not_filled", Some(name.to_string()), message))
}

/// Whether a value the field's events took is in their change, or was the field's already. One
/// that's in neither was dropped on the way. A field with its own calculation may put its old
/// value back, which is the document's doing, so it isn't held to this.
fn written(changes: &[FieldChange], op: &Option<Op>, field: &forms::FormField, value: Value) -> Result<(), FillError> {
    if field.actions.iter().any(|(trigger, _)| trigger == "C") {
        return Ok(());
    }
    let current = changes.iter().rev().find(|c| c.field == field.field).and_then(|c| c.value.clone()).unwrap_or_else(|| field.value.clone());
    let wrote = matches!(op, Some(Op::UpdateForm { changes, .. }) if changes.iter().any(|c| c.field == field.field && c.value.is_some()));
    if current == value || wrote {
        return Ok(());
    }
    Err(FillError::new("not_filled", Some(field.name.clone()), "the value was taken but not written"))
}

/// The value a committed text becomes in a field of `kind`, as the session commits it.
fn value_of(kind: &Kind, text: &str) -> Value {
    match kind {
        Kind::Check | Kind::Radio => Value::On(if text.is_empty() || text == "Off" { None } else { Some(text.to_string()) }),
        Kind::Combo { .. } | Kind::List { .. } => Value::Choice(if text.is_empty() { Vec::new() } else { text.split(',').map(str::to_string).collect() }),
        _ => Value::Text(text.to_string()),
    }
}

fn has_field_error(effects: &[reader_ops::action::ActionEffect]) -> bool {
    effects.iter().any(|e| matches!(e, reader_ops::action::ActionEffect::FieldError { .. }))
}

fn validation_error(effects: &[reader_ops::action::ActionEffect], diagnostics: &[String], name: &str) -> FillError {
    let message = effects
        .iter()
        .find_map(|e| match e {
            reader_ops::action::ActionEffect::FieldError { field, message } if field == name => Some(message.clone()),
            _ => None,
        })
        .or_else(|| diagnostics.last().cloned())
        .unwrap_or_else(|| "the value does not match the field's format".to_string());
    FillError::validation(name, message)
}

fn other_error(diagnostics: &[String], fallback: &str) -> FillError {
    FillError::new("script_error", None, diagnostics.last().cloned().unwrap_or_else(|| fallback.to_string()))
}

/// The values of every terminal field by name.
fn snapshot(doc: &EditDoc) -> BTreeMap<String, String> {
    forms::fields(doc).into_iter().map(|f| (f.name, text_of(&f.value))).collect()
}

fn text_of(value: &Value) -> String {
    match value {
        Value::Text(s) => s.clone(),
        Value::On(Some(s)) => s.clone(),
        Value::On(None) => "Off".to_string(),
        Value::Choice(v) => v.join(","),
    }
}

/// Add one event's changes, a later event's value for a field replacing an earlier one's.
fn merge(changes: &mut Vec<FieldChange>, incoming: Option<Op>) {
    let Some(Op::UpdateForm { changes: incoming, clear_need_appearances: _ }) = incoming else { return };
    for change in incoming {
        match changes.iter_mut().find(|c| c.field == change.field) {
            Some(existing) => {
                macro_rules! take {
                    ($($field:ident),* $(,)?) => {
                        $(if change.$field.is_some() { existing.$field = change.$field; })*
                    };
                }
                take!(value, formatted, display, readonly, required, text_color, fill_color, stroke_color, text_size, caption, options);
            }
            None => changes.push(change),
        }
    }
}
