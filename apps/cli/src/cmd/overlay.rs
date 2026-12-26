//! Revision tools: an overlay PDF of an old and a new drawing, and replacing revised pages
//! onto a base document while carrying its markups across.

use crate::Global;
use crate::cmd::edit::{kept, open, save_doc_report, source};
use crate::input::Input;
use crate::out::{Fail, line, note, print_json, schema};
use crate::write::{WriteOpts, check_not_input};
use clap::{Args, ValueEnum};
use reader_core::compare::overlay::{OverlayMode, OverlayOptions};
use reader_ops::edit::replace_pages::{MatchMode, ReplacePagesRow, plan_replace_pages_with_password};
use reader_ops::edit::{Op, SaveMode, SaveOptions};
use reader_ops::edit::overlay::export_overlay_pdf;
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

fn display(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn filename(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| display(p))
}

fn password_from(file: &Option<PathBuf>) -> Result<Option<crate::secret::Secret>, Fail> {
    let Some(path) = file else { return Ok(None) };
    let s = path.to_str().ok_or_else(|| Fail::usage(format!("the password file {} isn't a valid path", display(path))))?;
    Ok(Some(crate::secret::from_file(s)?))
}

// ---- overlay ----

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum OverlayModeArg {
    Both,
    Old,
    New,
}

impl OverlayModeArg {
    fn mode(self) -> OverlayMode {
        match self {
            OverlayModeArg::Both => OverlayMode::Both,
            OverlayModeArg::Old => OverlayMode::Old,
            OverlayModeArg::New => OverlayMode::New,
        }
    }
}

#[derive(Args, Debug)]
pub struct OverlayArgs {
    /// The old PDF (drawn red).
    pub old: PathBuf,
    /// The new PDF (drawn blue).
    pub new: PathBuf,
    /// Where to write the overlay PDF.
    #[arg(short, long, value_name = "PATH")]
    pub output: PathBuf,
    /// Resolution of the blended page renders.
    #[arg(long, default_value_t = 150.0)]
    pub dpi: f32,
    /// Horizontal offset of the new page on the old, in points.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    pub dx: f32,
    /// Vertical offset of the new page on the old, in points.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    pub dy: f32,
    /// Opacity of the old page (0 to 1).
    #[arg(long, default_value_t = 1.0)]
    pub opacity_a: f32,
    /// Opacity of the new page (0 to 1).
    #[arg(long, default_value_t = 1.0)]
    pub opacity_b: f32,
    /// Which side(s) to draw: both, old or new.
    #[arg(long, value_enum, default_value_t = OverlayModeArg::Both)]
    pub mode: OverlayModeArg,
    /// Draw the dark palette (light ink on dark paper).
    #[arg(long)]
    pub dark: bool,
    /// Read the password of the old PDF from this file: its first line. Keep it this user's only (0600).
    #[arg(long, value_name = "PATH")]
    pub password_old_file: Option<PathBuf>,
    /// Read the password of the new PDF from this file: its first line. Keep it this user's only (0600).
    #[arg(long, value_name = "PATH")]
    pub password_new_file: Option<PathBuf>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

/// `reader.overlay/1`
#[derive(Serialize, JsonSchema)]
pub struct OverlayDoc {
    schema: String,
    old: String,
    new: String,
    output: String,
    pages: usize,
    bytes: usize,
    dpi: f32,
}

pub fn overlay(a: &OverlayArgs, g: &Global) -> Result<(), Fail> {
    if !a.dpi.is_finite() || a.dpi <= 0.0 {
        return Err(Fail::usage("--dpi must be a finite number above 0"));
    }
    if !a.dx.is_finite() || !a.dy.is_finite() {
        return Err(Fail::usage("--dx and --dy must be finite numbers"));
    }
    if !a.opacity_a.is_finite() || !a.opacity_b.is_finite() {
        return Err(Fail::usage("--opacity-a and --opacity-b must be finite numbers"));
    }
    let dpi = a.dpi.clamp(36.0, 600.0);
    let old_s = display(&a.old);
    let new_s = display(&a.new);
    let out_s = display(&a.output);
    check_not_input(&out_s, &[old_s.clone(), new_s.clone()])?;
    let old_pw = password_from(&a.password_old_file)?;
    let new_pw = password_from(&a.password_new_file)?;
    let generic_pw = a.password.get()?;
    let old_pw = old_pw.as_ref().map(|p| p.as_str()).or(generic_pw);
    let new_pw = new_pw.as_ref().map(|p| p.as_str()).or(generic_pw);
    let old_in = Input::open(&old_s, old_pw)?;
    let new_in = Input::open(&new_s, new_pw)?;
    let old_doc = old_in.doc()?;
    let new_doc = new_in.doc()?;
    let opts = OverlayOptions {
        mode: a.mode.mode(),
        opacity_a: a.opacity_a,
        opacity_b: a.opacity_b,
        offset_x_pt: a.dx,
        offset_y_pt: a.dy,
        dark: a.dark,
    };
    let bytes = export_overlay_pdf(old_doc, new_doc, dpi, &opts, &filename(&a.old), &filename(&a.new)).map_err(Fail::from)?;
    let pages = old_doc.page_count().max(new_doc.page_count());
    crate::write::write_file(&out_s, &bytes)?;
    let doc = OverlayDoc { schema: schema("overlay"), old: old_s, new: new_s, output: out_s, pages, bytes: bytes.len(), dpi };
    let to_stderr = doc.output == "-";
    if g.json {
        if to_stderr {
            note(serde_json::to_string(&doc).map_err(|e| Fail::io(e.to_string()))?);
        } else {
            print_json(&doc)?;
        }
    } else {
        let words = format!("wrote {} ({} pages, {} bytes, {} dpi)", doc.output, doc.pages, doc.bytes, doc.dpi);
        if to_stderr {
            note(words);
        } else {
            line(words)?;
        }
    }
    Ok(())
}

// ---- replace-pages ----

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum MatchArg {
    Label,
    Index,
}

impl MatchArg {
    fn mode(self) -> MatchMode {
        match self {
            MatchArg::Label => MatchMode::Label,
            MatchArg::Index => MatchMode::Index,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            MatchArg::Label => "label",
            MatchArg::Index => "index",
        }
    }
}

#[derive(Args, Debug)]
pub struct ReplacePagesArgs {
    /// The base PDF whose pages and markups are kept.
    pub base: PathBuf,
    /// The revised PDF supplying replacement pages.
    pub revised: PathBuf,
    /// How revised pages are matched to base pages: by page label or by page number.
    #[arg(long, value_enum, default_value_t = MatchArg::Label)]
    pub r#match: MatchArg,
    /// Add revised pages that match no base page at the end.
    #[arg(long)]
    pub append_unmatched: bool,
    /// Where to write the updated PDF.
    #[arg(short, long, value_name = "PATH", conflicts_with = "in_place")]
    pub output: Option<PathBuf>,
    /// Replace the base PDF (atomically).
    #[arg(long)]
    pub in_place: bool,
    /// Do all the work and report the plan, but write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Read the password of the base PDF from this file: its first line. Keep it this user's only (0600).
    #[arg(long, value_name = "PATH")]
    pub password_base_file: Option<PathBuf>,
    /// Read the password of the revised PDF from this file: its first line. Keep it this user's only (0600).
    #[arg(long, value_name = "PATH")]
    pub password_revised_file: Option<PathBuf>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

/// `reader.replace-pages/1`
#[derive(Serialize, JsonSchema)]
pub struct ReplacePagesDoc {
    schema: String,
    base: String,
    revised: String,
    output: String,
    match_mode: String,
    dry_run: bool,
    matched: usize,
    total_base: usize,
    markups_kept: usize,
    unmatched_revised: usize,
    pages: usize,
    rows: Vec<ReplacePagesRow>,
}

pub fn replace_pages(a: &ReplacePagesArgs, g: &Global) -> Result<(), Fail> {
    if a.in_place && a.base.as_os_str() == "-" {
        return Err(Fail::usage("cannot use --in-place with stdin '-'"));
    }
    let base_s = display(&a.base);
    let revised_s = display(&a.revised);
    let (out_s, in_place) = if a.in_place {
        crate::confine::write(&base_s)?;
        (base_s.clone(), true)
    } else {
        let out = a.output.as_ref().ok_or_else(|| Fail::usage("say where to write: -o OUT.pdf (or -o - for stdout, or --in-place)"))?;
        let out_s = display(out);
        check_not_input(&out_s, &[base_s.clone(), revised_s.clone()])?;
        (out_s, false)
    };
    let base_pw = password_from(&a.password_base_file)?;
    let revised_pw = password_from(&a.password_revised_file)?;
    let generic_pw = a.password.get()?;
    let pw_base = base_pw.as_ref().map(|p| p.as_str()).or(generic_pw);
    let pw_revised = revised_pw.as_ref().map(|p| p.as_str()).or(generic_pw);
    let base_in = Input::open(&base_s, pw_base)?;
    let revised_in = Input::open(&revised_s, pw_revised)?;
    let mut base_doc = open(&base_in, pw_base)?;
    let plan = plan_replace_pages_with_password(&base_doc, revised_in.bytes.clone(), pw_revised, a.r#match.mode()).map_err(Fail::from)?;
    let total_base = base_doc.page_count();
    let matched = plan.matched_count;
    let markups_kept = plan.total_markups_kept;
    let unmatched_revised = plan.unmatched_revised.len();
    let rows = plan.rows;
    let predicted_pages = total_base + if a.append_unmatched { unmatched_revised } else { 0 };
    let pages = if a.dry_run {
        predicted_pages
    } else {
        let mappings: Vec<(usize, usize)> = rows.iter().filter_map(|r| r.revised_page.map(|rev| (r.base_page, rev))).collect();
        let index = u16::try_from(base_doc.source_count()).map_err(|_| Fail::usage("too many inserted documents"))?;
        let src = source(&revised_in, pw_revised, index)?;
        let source_idx = base_doc.add_source(src);
        let (encrypt, _) = kept(&base_doc)?;
        let (id, date) = reader_ops::edit::annots::stamp();
        base_doc.apply(Op::ReplacePages { source: source_idx, mappings, append_unmatched: a.append_unmatched, id, date }).map_err(Fail::from)?;
        let expect = base_doc.page_count();
        let w = WriteOpts::default();
        let opts = SaveOptions { mode: SaveMode::Rewrite, encrypt, ..Default::default() };
        let (written, _saved) = save_doc_report(&base_doc, &out_s, in_place, &w, opts, expect)?;
        written.pages
    };
    let doc = ReplacePagesDoc {
        schema: schema("replace-pages"),
        base: base_s,
        revised: revised_s,
        output: out_s,
        match_mode: a.r#match.as_str().to_string(),
        dry_run: a.dry_run,
        matched,
        total_base,
        markups_kept,
        unmatched_revised,
        pages,
        rows,
    };
    let to_stderr = doc.output == "-" && !doc.dry_run;
    if g.json {
        if to_stderr {
            note(serde_json::to_string(&doc).map_err(|e| Fail::io(e.to_string()))?);
        } else {
            print_json(&doc)?;
        }
    } else {
        let say = |words: String| -> Result<(), Fail> {
            if to_stderr {
                note(words);
                Ok(())
            } else {
                line(words)
            }
        };
        say(format!(
            "{} of {} pages matched, {} markups kept",
            doc.matched, doc.total_base, doc.markups_kept
        ))?;
        if doc.unmatched_revised > 0 {
            let appended = if a.append_unmatched { ", appended" } else { ", left out" };
            say(format!("{} revised pages weren't matched{}", doc.unmatched_revised, appended))?;
        }
        let verb = if doc.dry_run { "would write" } else { "wrote" };
        say(format!("{verb} {} ({} pages)", doc.output, doc.pages))?;
    }
    Ok(())
}
