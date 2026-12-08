//! `scripts`: every script a document carries, read statically. Nothing here runs one: the
//! report is the whole result, so a file that parses is a success.

use crate::Global;
use crate::input::{Docs, Input};
use crate::out::{Fail, line, print_json, schema};
use clap::Args;
use reader_ops::action::inventory::{ScriptsReport, script_inventory};
use schemars::JsonSchema;
use serde::Serialize;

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
