//! `standards`: standards conformance claims and accessibility checks, with their rule codes.
//! `accessibility-repair`: deterministic accessibility repairs and guided title, language and
//! figure alt-text or decorative fixes, with before/after check counts.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each_with};
use crate::input::Input;
use crate::out::{Fail, line, print_json};
use clap::Args;
use reader_core::CancelToken;
use reader_ops::edit::accessibility::{AccessibilityRepairSpec, FigureAltFix, FigureFix};
use reader_ops::edit::{Op, OpResult, SaveOptions};
use reader_ops::inspect::{Inspector, StandardsReport};

#[derive(Args, Debug)]
pub struct StandardsArgs {
    /// The PDF to check.
    #[arg(value_name = "FILE")]
    pub file: String,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

fn report_of(input: &Input) -> Result<StandardsReport, Fail> {
    let insp = input.inspector()?;
    insp.standards(&CancelToken::new())
        .map_err(Fail::from)
        .and_then(|r| r.ok_or_else(|| Fail::new("cancelled", 6, "the standards check was cancelled")))
        .map_err(|e| e.file(&input.name))
}

fn print_report(file: &str, r: &StandardsReport) -> Result<(), Fail> {
    line(format!("file: {file}"))?;
    line("Claims:")?;
    line(format!("  pdf/a:     {}", r.claims.pdfa.as_deref().unwrap_or("none")))?;
    line(format!("  pdf/ua:    {}", r.claims.pdfua.as_deref().unwrap_or("none")))?;
    line(format!("  pdf:       {}", r.claims.pdf_version))?;
    line(format!("  xmp:       {}", if r.claims.xmp_present { "present" } else { "absent" }))?;
    line(format!(
        "Verified Checks: {} pass, {} fail, {} warn, {} review ({} ms)",
        r.pass_count, r.fail_count, r.warn_count, r.review_count, r.elapsed_ms
    ))?;
    for c in &r.checks {
        line(format!("  {:<6} {:<24} {} — {}", status_name(c.status), c.id, c.title, c.value))?;
        for i in &c.instances {
            let detail = i.detail.as_deref().unwrap_or("");
            if detail.is_empty() {
                line(format!("           page {}: {}", i.page, i.label))?;
            } else {
                line(format!("           page {}: {} ({detail})", i.page, i.label))?;
            }
        }
    }
    line(format!("elapsed: {} ms", r.elapsed_ms))?;
    Ok(())
}

fn status_name(s: reader_ops::inspect::CheckStatus) -> &'static str {
    match s {
        reader_ops::inspect::CheckStatus::Pass => "pass",
        reader_ops::inspect::CheckStatus::Fail => "fail",
        reader_ops::inspect::CheckStatus::Warn => "warn",
        reader_ops::inspect::CheckStatus::Info => "info",
        reader_ops::inspect::CheckStatus::NotApplicable => "n/a",
        reader_ops::inspect::CheckStatus::Review => "review",
    }
}

pub fn standards(a: &StandardsArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let report = report_of(&input)?;
    if g.json {
        return print_json(&report);
    }
    print_report(&input.name, &report)
}

// ---- accessibility-repair ----

#[derive(Args, Debug)]
pub struct AccessibilityRepairArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Set the document title (Info /Title and XMP dc:title).
    #[arg(long)]
    pub title: Option<String>,
    /// Set the document language (BCP 47, e.g. en, de-DE).
    #[arg(long)]
    pub lang: Option<String>,
    /// Give a figure explicit alternate text: `PAGE:INDEX=TEXT` (page and index are 1-based).
    #[arg(long = "alt")]
    pub alts: Vec<String>,
    /// Mark a figure as decorative: `PAGE:INDEX` (page and index are 1-based).
    #[arg(long = "decorative")]
    pub decoratives: Vec<String>,
    /// Skip the deterministic automatic repairs (tagging, title display, tab order, tree and metadata).
    #[arg(long)]
    pub no_auto: bool,
}

fn parse_loc(s: &str, flag: &str) -> Result<(usize, usize), Fail> {
    let bad = || Fail::usage(format!("{flag} `{s}` is PAGE:INDEX (both 1-based)"));
    let (p, i) = s.split_once(':').ok_or_else(bad)?;
    let page: usize = p.trim().parse().map_err(|_| bad())?;
    let index: usize = i.trim().parse().map_err(|_| bad())?;
    if page == 0 || index == 0 {
        return Err(Fail::usage(format!("{flag} `{s}`: PAGE and INDEX are 1-based")));
    }
    Ok((page - 1, index - 1))
}

fn parse_alt(s: &str) -> Result<FigureFix, Fail> {
    let bad = || Fail::usage(format!("--alt `{s}` is PAGE:INDEX=TEXT"));
    let (loc, text) = s.split_once('=').ok_or_else(bad)?;
    let (page, index) = parse_loc(loc, "--alt")?;
    if text.trim().is_empty() {
        return Err(Fail::usage(format!("--alt `{s}`: alternate text is empty")));
    }
    Ok(FigureFix { page, index, elem_ref: None, fix: FigureAltFix::Text(text.to_string()) })
}

fn parse_decorative(s: &str) -> Result<FigureFix, Fail> {
    let (page, index) = parse_loc(s, "--decorative")?;
    Ok(FigureFix { page, index, elem_ref: None, fix: FigureAltFix::Decorative })
}

fn counts(r: &StandardsReport) -> serde_json::Value {
    serde_json::json!({
        "pass": r.pass_count,
        "fail": r.fail_count,
        "warn": r.warn_count,
        "review": r.review_count,
        "figures": r.figures_total,
        "figures_missing_alt": r.figures_missing_alt.len(),
    })
}

fn standards_of_overlay(
    input: &Input,
    doc: &reader_ops::edit::EditDoc,
) -> Result<StandardsReport, Fail> {
    let base = input.doc()?;
    let overlaid = if doc.has_overlay() {
        let overlay = doc.overlay().map_err(Fail::from).map_err(|e| e.file(&input.name))?;
        base.with_overlay(overlay).map_err(Fail::from).map_err(|e| e.file(&input.name))?
    } else {
        base.clone()
    };
    let insp = Inspector::from_document(&overlaid)
        .ok_or_else(|| Fail::new("inspect", 1, "cannot inspect edited document").file(&input.name))?;
    insp.standards(&CancelToken::new())
        .map_err(Fail::from)
        .and_then(|r| r.ok_or_else(|| Fail::new("cancelled", 6, "the standards check was cancelled")))
        .map_err(|e| e.file(&input.name))
}

pub fn repair(a: &AccessibilityRepairArgs, g: &Global) -> Result<(), Fail> {
    if a.no_auto && a.title.is_none() && a.lang.is_none() && a.alts.is_empty() && a.decoratives.is_empty() {
        return Err(Fail::usage("nothing to do: omit --no-auto for automatic repairs, or give --title, --lang, --alt or --decorative"));
    }
    let mut figures = Vec::with_capacity(a.alts.len() + a.decoratives.len());
    for s in &a.alts {
        figures.push(parse_alt(s)?);
    }
    for s in &a.decoratives {
        figures.push(parse_decorative(s)?);
    }
    let spec = AccessibilityRepairSpec { auto_fix: !a.no_auto, title: a.title.clone(), lang: a.lang.clone(), figures };
    edit_each_with("accessibility-repair", &a.files, g, |input, doc| {
        let before = report_of(input)?;
        let applied = match doc.apply(Op::RepairAccessibility { spec: spec.clone() }).map_err(Fail::from).map_err(|e| e.file(&input.name))? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let after = standards_of_overlay(input, doc)?;
        let details = serde_json::json!({
            "applied": applied,
            "auto_fix": spec.auto_fix,
            "title": spec.title,
            "lang": spec.lang,
            "figures": spec.figures.len(),
            "before": counts(&before),
            "after": counts(&after),
        });
        let summary = format!(
            "applied {applied} accessibility fix(es); failed checks {} -> {}, missing alt {} -> {}",
            before.fail_count, after.fail_count, before.figures_missing_alt.len(), after.figures_missing_alt.len()
        );
        Ok((SaveOptions::default(), details, vec![], Some(summary)))
    })
}
