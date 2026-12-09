//! `scripts`: every script a document carries, read statically. Nothing here runs one: the
//! report is the whole result, so a file that parses is a success. `script` authors them: named
//! document scripts, page open and close scripts, field and button scripts, and the calculation
//! order.

use crate::Global;
use crate::input::{Docs, Input};
use crate::out::{Fail, line, print_json, schema};
use clap::{Args, Subcommand};
use reader_ops::action::inventory::{ScriptsReport, script_inventory};
use reader_ops::edit::Op;
use reader_ops::edit::script_author::{FieldScriptEvent, PageScriptEvent};
use reader_ops::edit::{SaveMode, SaveOptions};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::json;
use std::str::FromStr;

#[derive(Args, Debug)]
pub struct ScriptsArgs {
    #[command(flatten)]
    pub docs: Docs,
    /// Include each script's whole source (its byte length and a preview are always reported).
    #[arg(long)]
    pub source: bool,
}

/// `reader.scripts/1`
#[derive(Serialize, JsonSchema)]
pub struct ScriptsDoc {
    schema: String,
    file: String,
    #[serde(flatten)]
    report: ScriptsReport,
}

pub fn run(a: &ScriptsArgs, g: &Global) -> Result<(), Fail> {
    let password = a.docs.password.get()?;
    a.docs.each(g.json, |input| one(a, g, input, password))
}

fn one(a: &ScriptsArgs, g: &Global, input: &Input, password: Option<&str>) -> Result<(), Fail> {
    let doc = crate::cmd::edit::open(input, password)?;
    let report = script_inventory(&doc, a.source);
    if g.json {
        return print_json(&ScriptsDoc { schema: schema("scripts"), file: input.name.clone(), report });
    }
    line(format!("file:    {}", input.name))?;
    line(format!("scripts: {}{}", report.count, if report.xfa { " (XFA; its scripts aren't read)" } else { "" }))?;
    if !report.has_scripts {
        return Ok(());
    }
    for n in &report.names {
        line(format!("name    {:?} ({} bytes): {}", n.name, n.script.bytes, n.script.preview))?;
    }
    if let Some(open) = &report.open_action {
        match &open.script {
            Some(s) => line(format!("open    JavaScript ({} bytes): {}", s.bytes, s.preview))?,
            None => line("open    an action (not JavaScript)")?,
        }
    }
    for t in &report.document_aa {
        line(format!("doc /AA {:<3} {} bytes: {}", t.trigger, t.script.bytes, t.script.preview))?;
    }
    for t in &report.page_aa {
        line(format!("page {} /AA {:<3} {} bytes: {}", t.page, t.trigger, t.script.bytes, t.script.preview))?;
    }
    if !report.field_actions.calculation_order.is_empty() {
        let order: Vec<&str> = report.field_actions.calculation_order.iter().map(|n| n.as_deref().unwrap_or("(not a field)")).collect();
        line(format!("calculation order: {}", order.join(", ")))?;
    }
    for f in &report.field_actions.fields {
        let triggers: Vec<&str> = f.triggers.iter().map(|t| t.trigger.as_str()).collect();
        line(format!("field   {:?} [{}]{}", f.name, triggers.join(","), f.calculate_index.map(|i| format!(" /CO #{i}")).unwrap_or_default()))?;
    }
    Ok(())
}

// ---- script: authoring ----

#[derive(Args, Debug)]
pub struct ScriptArgs {
    #[command(subcommand)]
    pub action: ScriptAction,
}

#[derive(Subcommand, Debug)]
pub enum ScriptAction {
    /// Add or replace a document-level script (/Names /JavaScript).
    Add(DocScriptArgs),
    /// Remove a document-level script.
    Remove(RemoveScriptArgs),
    /// Set or remove a page's open or close script.
    Page(PageScriptArgs),
    /// Set or remove a field's or button's script.
    Field(FieldScriptArgs),
    /// Set or clear the calculation order (/AcroForm /CO).
    CalcOrder(CalcOrderArgs),
}

pub fn script(a: &ScriptArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        ScriptAction::Add(x) => add(x, g),
        ScriptAction::Remove(x) => remove(x, g),
        ScriptAction::Page(x) => set_page(x, g),
        ScriptAction::Field(x) => set_field("script field", x, g),
        ScriptAction::CalcOrder(x) => set_calc_order("script calc-order", x, g),
    }
}

#[derive(Args, Debug)]
pub struct DocScriptArgs {
    #[command(flatten)]
    pub files: super::edit::EditFiles,
    /// The script's name in /Names /JavaScript.
    #[arg(long)]
    pub name: String,
    /// The JavaScript source.
    #[arg(long, conflicts_with = "code_file")]
    pub code: Option<String>,
    /// Read the source from this file.
    #[arg(long, value_name = "PATH", conflicts_with = "code")]
    pub code_file: Option<String>,
}

#[derive(Args, Debug)]
pub struct RemoveScriptArgs {
    #[command(flatten)]
    pub files: super::edit::EditFiles,
    /// The script's name in /Names /JavaScript.
    #[arg(long)]
    pub name: String,
}

#[derive(Args, Debug)]
pub struct PageScriptArgs {
    #[command(flatten)]
    pub files: super::edit::EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// open or close (or the PDF keys o and c).
    #[arg(long)]
    pub event: String,
    /// The JavaScript source.
    #[arg(long, conflicts_with_all = ["code_file", "remove"])]
    pub code: Option<String>,
    /// Read the source from this file.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["code", "remove"])]
    pub code_file: Option<String>,
    /// Remove the page's script for this event.
    #[arg(long, conflicts_with_all = ["code", "code_file"])]
    pub remove: bool,
}

#[derive(Args, Debug)]
pub struct FieldScriptArgs {
    #[command(flatten)]
    pub files: super::edit::EditFiles,
    /// The field's fully qualified name.
    #[arg(long)]
    pub name: String,
    /// keystroke, format, validate, calculate, mouse-up, mouse-down, enter, exit, focus, blur or
    /// action (or the PDF keys K, F, V, C, U, D, E, X, Fo, Bl, A).
    #[arg(long)]
    pub event: String,
    /// The JavaScript source.
    #[arg(long, conflicts_with_all = ["code_file", "remove"])]
    pub code: Option<String>,
    /// Read the source from this file.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["code", "remove"])]
    pub code_file: Option<String>,
    /// Remove the field's script for this event.
    #[arg(long, conflicts_with_all = ["code", "code_file"])]
    pub remove: bool,
}

#[derive(Args, Debug)]
pub struct CalcOrderArgs {
    #[command(flatten)]
    pub files: super::edit::EditFiles,
    /// The fields in calculation order, comma separated.
    #[arg(long, value_delimiter = ',', conflicts_with = "clear")]
    pub fields: Vec<String>,
    /// Remove the calculation order.
    #[arg(long)]
    pub clear: bool,
}

/// The source a script flag names: `--code`, else `--code-file` (a path the caller may read).
pub(crate) fn read_code(code: &Option<String>, code_file: &Option<String>) -> Result<String, Fail> {
    match (code, code_file) {
        (Some(code), None) => Ok(code.clone()),
        (None, Some(path)) => {
            crate::confine::read(path)?;
            std::fs::read_to_string(path).map_err(|e| Fail::usage(format!("{path}: {e}")))
        }
        (Some(_), Some(_)) => Err(Fail::usage("give --code or --code-file, not both")),
        (None, None) => Err(Fail::usage("give --code or --code-file (or --remove)")),
    }
}

/// `Some(code)` to set a script, `None` with `--remove`.
pub(crate) fn code_or_remove(code: &Option<String>, code_file: &Option<String>, remove: bool) -> Result<Option<String>, Fail> {
    if remove {
        return Ok(None);
    }
    read_code(code, code_file).map(Some)
}

/// A save that rewrites when a script is removed: an appended update would leave it in the file.
pub(crate) fn save_after(removing: bool) -> SaveOptions {
    if removing { SaveOptions { mode: SaveMode::Rewrite, ..Default::default() } } else { SaveOptions::default() }
}

fn add(a: &DocScriptArgs, g: &Global) -> Result<(), Fail> {
    let code = read_code(&a.code, &a.code_file)?;
    let name = a.name.clone();
    super::edit::edit_each("script add", &a.files, g, |_, doc| {
        doc.apply(Op::SetDocScript { name: name.clone(), code: Some(code.clone()) }).map_err(Fail::from)?;
        Ok((SaveOptions::default(), json!({"name": name, "bytes": code.len()}), vec![]))
    })
}

fn remove(a: &RemoveScriptArgs, g: &Global) -> Result<(), Fail> {
    let name = a.name.clone();
    super::edit::edit_each("script remove", &a.files, g, |_, doc| {
        doc.apply(Op::SetDocScript { name: name.clone(), code: None }).map_err(Fail::from)?;
        Ok((save_after(true), json!({"name": name, "removed": true}), vec![]))
    })
}

fn page_event(s: &str) -> Result<PageScriptEvent, Fail> {
    PageScriptEvent::from_str(s).map_err(Fail::usage)
}

pub(crate) fn field_event(s: &str) -> Result<FieldScriptEvent, Fail> {
    FieldScriptEvent::from_str(s).map_err(Fail::usage)
}

pub(crate) fn set_page(a: &PageScriptArgs, g: &Global) -> Result<(), Fail> {
    if a.page == 0 {
        return Err(Fail::usage("pages are 1-based"));
    }
    let event = page_event(&a.event)?;
    let code = code_or_remove(&a.code, &a.code_file, a.remove)?;
    let page = a.page - 1;
    let removing = code.is_none();
    super::edit::edit_each("script page", &a.files, g, |_, doc| {
        doc.apply(Op::SetPageScript { page, event, code: code.clone() }).map_err(Fail::from)?;
        Ok((save_after(removing), json!({"page": page + 1, "event": event.as_str(), "removed": removing}), vec![]))
    })
}

pub(crate) fn set_field(command: &str, a: &FieldScriptArgs, g: &Global) -> Result<(), Fail> {
    let event = field_event(&a.event)?;
    let code = code_or_remove(&a.code, &a.code_file, a.remove)?;
    let name = a.name.clone();
    let removing = code.is_none();
    super::edit::edit_each(command, &a.files, g, |_, doc| {
        doc.apply(Op::SetFieldScript { field: name.clone(), event, code: code.clone() }).map_err(Fail::from)?;
        Ok((save_after(removing), json!({"name": name, "event": event.as_str(), "removed": removing}), vec![]))
    })
}

pub(crate) fn set_calc_order(command: &str, a: &CalcOrderArgs, g: &Global) -> Result<(), Fail> {
    if !a.clear && a.fields.is_empty() {
        return Err(Fail::usage("say --fields A,B,... or --clear"));
    }
    let fields = if a.clear { Vec::new() } else { a.fields.clone() };
    let removing = fields.is_empty();
    super::edit::edit_each(command, &a.files, g, |_, doc| {
        doc.apply(Op::SetCalculationOrder { fields: fields.clone() }).map_err(Fail::from)?;
        Ok((save_after(removing), json!({"fields": fields, "cleared": removing}), vec![]))
    })
}
