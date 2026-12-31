//! Writing commands: split, merge, pages, rotate, crop, compress, optimize, decrypt, encrypt,
//! metadata, images-to-pdf. They parse flags into operations on an [`EditDoc`] and save
//! it: an incremental update in place, a streaming rewrite otherwise (`SaveMode::Auto`'s
//! policy, in reader-ops). Never over an input without --in-place, always atomic, --dry-run writes
//! nothing. An encrypted input stays encrypted, with its password and permissions (`crypt::kept`,
//! as the apps' saves keep it): only `decrypt` takes it off, and `encrypt` sets another.

use crate::Global;
use crate::input::{Input, expand, parse_pages};
use crate::out::{Fail, line, par_map, print_json, schema};
use crate::write::{WriteOpts, WriteReport, Written, check_not_input, report};
use clap::{ArgGroup, Args, ValueEnum};
use reader_ops::edit::{self, AssembleOptions, EditDoc, Op, OutlineMode, Pick, SaveMode, SaveOptions, SaveReport};
use reader_ops::pdf::crypt;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Map;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Flags of commands that rewrite their inputs one by one.
#[derive(Args, Clone, Debug)]
pub struct EditFiles {
    /// PDF files (several need --in-place or {stem} in -o).
    #[arg(required = true, num_args = 1.., value_name = "FILE")]
    pub files: Vec<String>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    #[command(flatten)]
    pub write: WriteOpts,
}

impl EditFiles {
    pub fn inputs(&self) -> Result<Vec<String>, Fail> {
        let files = expand(&self.files)?;
        if files.len() > 1 {
            if let Some(pattern) = self.write.output.as_ref().filter(|o| o.contains("{stem}")) {
                let mut outputs = crate::write::OutputPaths::default();
                for file in &files {
                    let path = pattern.replace("{stem}", &stem(file));
                    crate::confine::write(&path)?;
                    outputs.reserve(&path)?;
                }
            } else if self.write.in_place {
                let mut outputs = crate::write::OutputPaths::default();
                for file in &files {
                    crate::confine::write(file)?;
                    outputs.reserve(file)?;
                }
            }
        }
        Ok(files)
    }
}

pub fn stem(name: &str) -> String {
    if name == "-" {
        return "stdin".into();
    }
    std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "doc".into())
}

/// Refuse a non-PDF format before the PDF editor opens its bytes.
fn ensure_pdf_input(input: &Input) -> Result<(), Fail> {
    let raw = input.bytes.as_ref().as_ref();
    if !reader_core::format::has_pdf_header(raw) && reader_core::FormatRegistry::global().probe_bytes(raw, Some(&input.name)).is_some() {
        return Err(Fail::unsupported("This command only edits PDF files.").hint("Run \"convert\" to create an editable PDF copy.").file(&input.name));
    }
    Ok(())
}

/// Open an input for editing (lazily: only its cross-reference table is read).
pub fn open(input: &Input, password: Option<&str>) -> Result<EditDoc, Fail> {
    ensure_pdf_input(input)?;
    let path = (input.name != "-").then(|| Path::new(&input.name));
    edit::open(input.bytes.clone(), password, path).map_err(|e| Fail::from(e).file(&input.name))
}

pub fn source(input: &Input, password: Option<&str>, index: u16) -> Result<Arc<edit::Source>, Fail> {
    ensure_pdf_input(input)?;
    let path = (input.name != "-").then(|| Path::new(&input.name));
    edit::source(input.bytes.clone(), password, path, index).map(Arc::new).map_err(|e| Fail::from(e).file(&input.name))
}

/// Bytes counted, nothing kept (--dry-run).
struct Count(u64);
impl std::io::Write for Count {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Save `doc` to `out` (`-` for stdout) and check the result opens with `expect` pages.
/// `in_place`: `out` is the input file itself.
pub fn save_doc(doc: &EditDoc, out: &str, in_place: bool, w: &WriteOpts, o: SaveOptions, expect: usize) -> Result<Written, Fail> {
    save_doc_report(doc, out, in_place, w, o, expect).map(|r| r.0)
}

/// [`save_doc`], with the engine's report.
pub fn save_doc_report(doc: &EditDoc, out: &str, in_place: bool, w: &WriteOpts, mut o: SaveOptions, expect: usize) -> Result<(Written, SaveReport), Fail> {
    if w.rewrite {
        o.mode = SaveMode::Rewrite;
    } else if w.incremental {
        o.mode = SaveMode::Incremental;
    }
    o.new_file = !in_place;
    let rep: SaveReport = if w.dry_run {
        let mut c = Count(0);
        let mut r = doc.save_to(&mut c, &o).map_err(Fail::from)?;
        r.bytes = c.0;
        r
    } else if out == "-" {
        let mut v = Vec::new();
        let r = doc.save_to(&mut v, &o).map_err(Fail::from)?;
        crate::out::emit(&v)?;
        r
    } else {
        doc.save(Path::new(out), in_place, &o).map_err(Fail::from)?
    };
    let mut pages = expect;
    if !w.dry_run && out != "-" {
        let encrypted = o.encrypt.is_some();
        if !encrypted {
            let d = reader_core::Document::open(out).map_err(|e| Fail::new("write_failed", 6, format!("the written PDF doesn't re-open: {}", e.message)).hint("this is a bug; please report it with the input file"))?;
            pages = d.page_count();
            if pages != expect {
                return Err(Fail::new("write_failed", 6, format!("the written PDF has {pages} pages, expected {expect}")));
            }
        }
    }
    Ok((Written { path: out.to_string(), bytes: rep.bytes, pages, source_pages: None, mode: Some(rep.mode.clone()), reason: Some(rep.reason.clone()), signatures: (rep.signatures > 0).then_some(rep.signatures) }, rep))
}

/// Where one input's result goes, and whether that is the input itself.
pub(crate) fn target(w: &WriteOpts, name: &str, all: &[String], many: bool) -> Result<(String, bool), Fail> {
    if w.in_place {
        return w.target(name, all).map(|t| (t, true));
    }
    let out = w.output.clone().ok_or_else(|| Fail::usage("say where to write: -o OUT.pdf (or -o - for stdout, or --in-place)"))?;
    if many && !out.contains("{stem}") {
        return Err(Fail::usage("several inputs need {stem} in -o (e.g. -o 'out/{stem}.pdf') or --in-place"));
    }
    let out = out.replace("{stem}", &stem(name));
    check_not_input(&out, all)?;
    Ok((out, false))
}

/// Edit each input with `f` (which applies operations and returns save options, details and
/// warnings), then save it.
pub fn edit_each(
    command: &str,
    e: &EditFiles,
    g: &Global,
    f: impl FnMut(&Input, &mut EditDoc) -> Result<(SaveOptions, serde_json::Value, Vec<String>), Fail>,
) -> Result<(), Fail> {
    edit_each_saved(command, e, g, f, |_, _| {})
}

/// [`edit_each`], with `after` run on each saved document: a command that made an object
/// resolves the reference it got to the number the save wrote it under (`SaveReport::saved_ref`),
/// so its JSON names an object the file on disk has.
pub fn edit_each_saved(
    command: &str,
    e: &EditFiles,
    g: &Global,
    mut f: impl FnMut(&Input, &mut EditDoc) -> Result<(SaveOptions, serde_json::Value, Vec<String>), Fail>,
    after: impl FnMut(&SaveReport, &mut serde_json::Value),
) -> Result<(), Fail> {
    edit_each_inner(command, e, g, |input, doc| f(input, doc).map(|(save, details, warnings)| (save, details, warnings, None)), after)
}

/// [`edit_each`], with a line for people about what it did (plain output prints it under the
/// output line; see [`WriteReport::summary`]).
pub fn edit_each_with(
    command: &str,
    e: &EditFiles,
    g: &Global,
    f: impl FnMut(&Input, &mut EditDoc) -> Result<(SaveOptions, serde_json::Value, Vec<String>, Option<String>), Fail>,
) -> Result<(), Fail> {
    edit_each_inner(command, e, g, f, |_, _| {})
}

/// What every editing command shares: apply `f`'s operations, save, then resolve saved object
/// ids (`after`) and keep `f`'s summary line for plain output. Both are no-ops when a caller
/// doesn't use them, so no command carries another's work.
fn edit_each_inner(
    command: &str,
    e: &EditFiles,
    g: &Global,
    mut f: impl FnMut(&Input, &mut EditDoc) -> Result<(SaveOptions, serde_json::Value, Vec<String>, Option<String>), Fail>,
    mut after: impl FnMut(&SaveReport, &mut serde_json::Value),
) -> Result<(), Fail> {
    let files = e.inputs()?;
    let many = files.len() > 1;
    let mut fails = crate::out::Failures::default();
    for name in &files {
        let r = (|| -> Result<(), Fail> {
            let input = Input::open(name, e.password.get()?)?;
            let mut doc = open(&input, e.password.get()?)?;
            let (mut o, mut details, mut warnings, summary) = f(&input, &mut doc)?;
            if command != "decrypt" && o.encrypt.is_none() && doc.source_count() > 0 {
                o.encrypt = crypt::kept(doc.source(0)).map_err(Fail::from)?;
            }
            let (out, in_place) = target(&e.write, name, &files, many)?;
            let (written, saved) = save_doc_report(&doc, &out, in_place, &e.write, o, doc.page_count())?;
            after(&saved, &mut details);
            warnings.extend(saved.warnings);
            if written.mode.as_deref() == Some("rewrite") && written.signatures.is_some() {
                warnings.push("the document was signed; rewriting it invalidates the signatures".into());
            }
            let mut rep = WriteReport::new(command, vec![name.clone()], e.write.dry_run);
            rep.outputs.push(written);
            rep.details = details;
            rep.warnings = warnings;
            rep.summary = summary;
            report(rep, g.json)
        })();
        if let Err(err) = r {
            if !many {
                return Err(err);
            }
            fails.add(err.file(name), g.json);
        }
    }
    fails.finish()
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum OutlineArg {
    /// Keep outline entries that point at kept pages.
    Keep,
    /// One entry per input file holding its outline (merge).
    Files,
    /// No outline.
    None,
}

fn outline_mode(o: OutlineArg, names: Vec<String>) -> OutlineMode {
    match o {
        OutlineArg::Keep => OutlineMode::Keep,
        OutlineArg::Files => OutlineMode::Files(names),
        OutlineArg::None => OutlineMode::None,
    }
}

// ---- split ----

#[derive(Args, Debug)]
pub struct SplitArgs {
    /// The PDF to split.
    pub file: String,
    /// A new file every N pages (default 1: one file per page).
    #[arg(long, conflicts_with_all = ["at", "ranges"])]
    pub every: Option<usize>,
    /// Start a new file at each of these pages (`5,10` gives 1-4, 5-9, 10-end).
    #[arg(long, value_name = "PAGES", conflicts_with = "ranges")]
    pub at: Option<String>,
    /// One file per range, separated by `;` (`1-3;4,6;7-`); pages not named are left out.
    #[arg(long, value_name = "RANGES")]
    pub ranges: Option<String>,
    /// Output path pattern: `{n}` part number (zero-padded), `{start}`, `{end}`, `{stem}`.
    #[arg(short, long, default_value = "{stem}-{n}.pdf")]
    pub output: String,
    /// What happens to the outline in each part.
    #[arg(long, value_enum, default_value_t = OutlineArg::Keep)]
    pub outline: OutlineArg,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    /// Report the parts without writing them.
    #[arg(long)]
    pub dry_run: bool,
}

pub fn split(a: &SplitArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let src = source(&input, a.password.get()?, 0)?;
    let n = src.page_refs().len();
    let parts: Vec<Vec<usize>> = if let Some(r) = &a.ranges {
        r.split(';').map(str::trim).filter(|s| !s.is_empty()).map(|s| parse_pages(s, n, true)).collect::<Result<_, _>>()?
    } else if let Some(at) = &a.at {
        let mut cuts = parse_pages(at, n, false)?;
        cuts.retain(|&c| c > 0);
        cuts.sort();
        cuts.dedup();
        let mut bounds = vec![0];
        bounds.extend(cuts);
        bounds.push(n);
        bounds.windows(2).map(|w| (w[0]..w[1]).collect()).collect()
    } else {
        let every = a.every.unwrap_or(1).max(1);
        (0..n).collect::<Vec<_>>().chunks(every).map(|c| c.to_vec()).collect()
    };
    if parts.len() > 1 && !a.output.contains("{n}") && !a.output.contains("{start}") {
        return Err(Fail::usage("several parts need {n} or {start} in -o"));
    }
    let width = parts.len().to_string().len();
    let options = AssembleOptions { outline: outline_mode(a.outline, vec![stem(&a.file)]), ..Default::default() };
    let outs: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            a.output
                .replace("{n}", &format!("{:0width$}", i + 1))
                .replace("{start}", &(p.first().map_or(0, |x| x + 1)).to_string())
                .replace("{end}", &(p.last().map_or(0, |x| x + 1)).to_string())
                .replace("{stem}", &stem(&a.file))
        })
        .collect();
    let mut outputs = crate::write::OutputPaths::default();
    for o in &outs {
        check_not_input(o, std::slice::from_ref(&a.file))?;
        outputs.reserve(o)?;
    }
    let w = WriteOpts { dry_run: a.dry_run, ..Default::default() };
    let save = SaveOptions { encrypt: crypt::kept(&src).map_err(Fail::from)?, ..Default::default() };
    let jobs: Vec<usize> = (0..parts.len()).collect();
    // Parts are written in parallel, at most 8 at once (each streams its share of the file).
    let workers = if g.threads > 0 { g.threads } else { 8 };
    let results = par_map(&jobs, workers, |&i| -> Result<Written, Fail> {
        let mut doc = EditDoc::open(src.clone());
        let picks: Vec<Pick> = parts[i].iter().map(|&page| Pick { source: 0, page, rotate: 0 }).collect();
        doc.apply(Op::SetPages { picks, options: options.clone() }).map_err(Fail::from)?;
        let mut wr = save_doc(&doc, &outs[i], false, &w, save.clone(), parts[i].len())?;
        wr.source_pages = Some(parts[i].iter().map(|p| p + 1).collect());
        Ok(wr)
    });
    let mut rep = WriteReport::new("split", vec![a.file.clone()], a.dry_run);
    for r in results {
        rep.outputs.push(r?);
    }
    report(rep, g.json)
}

// ---- merge ----

#[derive(Args, Debug)]
pub struct MergeArgs {
    /// Inputs in order; `file.pdf:RANGE` takes only those pages (`a.pdf:1-3`, `b.pdf:last`).
    #[arg(required = true, num_args = 1.., value_name = "FILE[:PAGES]")]
    pub inputs: Vec<String>,
    /// The merged PDF.
    #[arg(short, long, required = true)]
    pub output: String,
    /// Outline of the result: each input's own (`keep`), one entry per input (`files`), or none.
    #[arg(long, value_enum, default_value_t = OutlineArg::Keep)]
    pub outline: OutlineArg,
    /// Leave out form fields.
    #[arg(long)]
    pub no_forms: bool,
    /// Leave out the inputs' attachment lists.
    #[arg(long)]
    pub no_attachments: bool,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    #[arg(long)]
    pub dry_run: bool,
}

/// `a.pdf:1-3` -> (`a.pdf`, Some(`1-3`)), when `a.pdf:1-3` itself isn't a file.
pub fn split_range(s: &str) -> (String, Option<String>) {
    if std::path::Path::new(s).exists() {
        return (s.to_string(), None);
    }
    if let Some((f, r)) = s.rsplit_once(':')
        && !r.is_empty()
        && r.split(',').all(|p| {
            let p = p.trim().to_ascii_lowercase();
            p == "last" || p == "odd" || p == "even" || p == "all" || (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit() || c == '-' || c == ' ') || p.split('-').all(|x| x.trim() == "last" || x.trim().chars().all(|c| c.is_ascii_digit())))
        })
    {
        return (f.to_string(), Some(r.to_string()));
    }
    (s.to_string(), None)
}

pub fn merge(a: &MergeArgs, g: &Global) -> Result<(), Fail> {
    let mut specs = Vec::new();
    for i in &a.inputs {
        let (f, r) = split_range(i);
        for e in expand(&[f])? {
            specs.push((e, r.clone()));
        }
    }
    let names: Vec<String> = specs.iter().map(|(f, _)| f.clone()).collect();
    check_not_input(&a.output, &names)?;
    // A file named twice is read once and its objects shared (pages repeat, content is written
    // once), unless it has form fields: then each mention is its own copy, fields renamed, so
    // both forms stay fillable.
    let mut doc: Option<EditDoc> = None;
    let mut picks = Vec::new();
    let mut titles_by_source = Vec::new();
    let mut shared: HashMap<String, usize> = HashMap::new();
    for (f, r) in specs.iter() {
        let reuse = shared.get(f).copied();
        let si = match reuse {
            Some(si) => si,
            None => {
                let input = Input::open(f, a.password.get()?)?;
                let index = doc.as_ref().map_or(0, |d| d.source_count()) as u16;
                let src = source(&input, a.password.get()?, index)?;
                let si = match doc.as_mut() {
                    None => {
                        doc = Some(EditDoc::open(src));
                        0
                    }
                    Some(d) => d.add_source(src),
                };
                titles_by_source.push(stem(f));
                if !doc.as_ref().expect("opened").has_form_fields(si) {
                    shared.insert(f.clone(), si);
                }
                si
            }
        };
        let n = doc.as_ref().expect("opened").source(si).page_refs().len();
        let pages = match r {
            Some(r) => parse_pages(r, n, true).map_err(|e| e.file(f))?,
            None => (0..n).collect(),
        };
        picks.extend(pages.into_iter().map(|page| Pick { source: si, page, rotate: 0 }));
    }
    let mut doc = doc.ok_or_else(|| Fail::usage("no inputs"))?;
    let options = AssembleOptions { outline: outline_mode(a.outline, titles_by_source), forms: !a.no_forms, attachments: !a.no_attachments, metadata_from: 0 };
    let n = picks.len();
    doc.apply(Op::SetPages { picks, options }).map_err(Fail::from)?;
    let w = WriteOpts { dry_run: a.dry_run, ..Default::default() };
    let (encrypt, unlike) = kept(&doc)?;
    let (written, saved) = save_doc_report(&doc, &a.output, false, &w, SaveOptions { encrypt, ..Default::default() }, n)?;
    let mut rep = WriteReport::new("merge", names, a.dry_run);
    rep.outputs.push(written);
    rep.warnings.extend(saved.warnings);
    if unlike {
        rep.warnings.push("the inputs weren't all encrypted alike; the merged file is encrypted as the strictest of them: their password, and only what every encrypted input allows".into());
    }
    report(rep, g.json)
}

/// The encryption a document of several files keeps (merge's inputs, a document tool's inserted
/// files), and whether they weren't all encrypted alike. None when no file is encrypted; else
/// AES-256 at least as strict as each encrypted file, so no page comes out less protected than it
/// went in (dropping it, or keeping only the first file's, would hand an encrypted file's pages to
/// anyone, or to whoever may open another): the password if any file needs one (the CLI opens them
/// all with the one it's given), only what every encrypted file allows, and the owner password
/// only when every encrypted file was opened with it. One file: `crypt::kept`'s, as it is.
pub(crate) fn kept(doc: &EditDoc) -> Result<(Option<edit::EncryptOptions>, bool), Fail> {
    let mut keep: Option<edit::EncryptOptions> = None;
    let mut first = None;
    let mut unlike = false;
    for i in 0..doc.source_count() {
        let src = doc.source(i);
        let k = crypt::kept(src).map_err(Fail::from)?;
        // How it's protected, to compare: whether it needs a password, and what it allows.
        let how = k.as_ref().map(|k| (k.user_password.is_empty(), [k.print, k.print_high_quality, k.modify, k.copy, k.annotate, k.fill_forms, k.accessibility, k.assemble]));
        unlike |= *first.get_or_insert(how) != how;
        let Some(mut k) = k else { continue };
        let Some(m) = keep.as_mut() else {
            keep = Some(k);
            continue;
        };
        if m.user_password.is_empty() {
            m.user_password = std::mem::take(&mut k.user_password);
        } else if !k.user_password.is_empty() && k.user_password != m.user_password {
            // Files opened with passwords of their own (a document tool's inserted file): the
            // first one's opens the others' pages too.
            unlike = true;
        }
        // `kept`'s own rule: the given password is the owner's only when it opened the file as that.
        if !(src.password().is_some_and(|p| !p.is_empty()) && src.opened_with_owner_password()) {
            m.owner_password = std::mem::take(&mut k.owner_password);
        }
        m.print &= k.print;
        m.print_high_quality &= k.print_high_quality;
        m.modify &= k.modify;
        m.copy &= k.copy;
        m.annotate &= k.annotate;
        m.fill_forms &= k.fill_forms;
        m.accessibility &= k.accessibility;
        m.assemble &= k.assemble;
    }
    Ok((keep, unlike))
}

// ---- pages ----

#[derive(Args, Debug)]
pub struct PagesArgs {
    /// The PDF.
    pub file: String,
    /// Pages to keep, in this order; repeats duplicate (`3,1,2`, `1,1,2-`, `odd`, `last-1`... default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Leave these pages out.
    #[arg(long, value_name = "PAGES")]
    pub delete: Option<String>,
    /// Reverse the order.
    #[arg(long)]
    pub reverse: bool,
    /// Rotate by this many degrees (multiple of 90; negative is counter-clockwise).
    #[arg(long, allow_hyphen_values = true)]
    pub rotate: Option<i32>,
    /// Which source pages --rotate applies to (default: all kept pages).
    #[arg(long, value_name = "PAGES")]
    pub rotate_pages: Option<String>,
    /// Insert blank pages here: `1` before the first page, `end` after the last.
    #[arg(long, value_name = "AT")]
    pub insert_blank: Option<String>,
    /// How many blank pages to insert.
    #[arg(long, default_value_t = 1, requires = "insert_blank")]
    pub blank_count: usize,
    /// Their size: a4, letter, legal, a3, a5 or WxH (`210x297mm`); default the page next to them.
    #[arg(long, value_name = "SIZE", requires = "insert_blank")]
    pub size: Option<String>,
    /// Insert the pages of another PDF, at --before.
    #[arg(long, value_name = "PATH")]
    pub insert_file: Option<String>,
    /// Which of that file's pages to insert (default all).
    #[arg(long, value_name = "PAGES")]
    pub src_pages: Option<String>,
    /// Insert images (JPEG or PNG), one page each, at --before.
    #[arg(long, value_name = "FILES", num_args = 1..)]
    pub insert_images: Vec<String>,
    /// Where inserted files' or images' pages go: `1` before the first page, `end` after the last
    /// (the default).
    #[arg(long, value_name = "AT")]
    pub before: Option<String>,
    #[arg(long, value_enum, default_value_t = OutlineArg::Keep)]
    pub outline: OutlineArg,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    #[command(flatten)]
    pub write: WriteOpts,
}

pub fn pages(a: &PagesArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let mut doc = open(&input, a.password.get()?)?;
    let n = doc.page_count();
    let mut sel = parse_pages(&a.pages, n, true)?;
    if let Some(d) = &a.delete {
        let del: HashSet<usize> = parse_pages(d, n, false)?.into_iter().collect();
        sel.retain(|p| !del.contains(p));
    }
    if a.reverse {
        sel.reverse();
    }
    if sel.is_empty() {
        return Err(Fail::usage("that leaves no pages"));
    }
    let rot = a.rotate.unwrap_or(0);
    if rot % 90 != 0 {
        return Err(Fail::usage("--rotate takes a multiple of 90"));
    }
    let rot_set: Option<HashSet<usize>> = a.rotate_pages.as_deref().map(|s| parse_pages(s, n, false)).transpose()?.map(|v| v.into_iter().collect());
    let mut picks: Vec<Pick> = sel.iter().map(|&page| Pick { source: 0, page, rotate: if rot_set.as_ref().is_none_or(|s| s.contains(&page)) { rot } else { 0 } }).collect();
    let inserted = a.insert_blank.is_some() || a.insert_file.is_some() || !a.insert_images.is_empty();
    // Pages go into the document's own tree when the selection is untouched and one kind of
    // insert is asked for: an incremental save appends just them, and undo takes them back.
    let plain = a.pages == "all" && a.delete.is_none() && !a.reverse && a.rotate.is_none() && a.outline == OutlineArg::Keep;
    let single_insert = a.insert_blank.is_some() != !a.insert_images.is_empty();
    let mut in_tree = false;
    if plain && single_insert && a.insert_file.is_none() && doc.can_insert_pages_in_place() {
        if let Some(spec) = &a.insert_blank {
            let at = insert_at(Some(spec), picks.len())?.min(doc.page_count());
            let count = a.blank_count.clamp(1, 100);
            let size = match &a.size {
                Some(s) => page_size(s)?,
                None => pick_size(&doc, picks.get(at).or_else(|| picks.last()))?,
            };
            doc.apply(Op::InsertBlank { at, count, size }).map_err(Fail::from)?;
            in_tree = true;
        } else {
            let at = insert_at(a.before.as_deref(), picks.len())?.min(doc.page_count());
            let images = read_images(&a.insert_images)?;
            doc.apply(Op::InsertImages { at, images }).map_err(Fail::from)?;
            in_tree = true;
        }
    }
    if !in_tree {
        let mut titles_by_source = vec![stem(&a.file)];
        if let Some(spec) = &a.insert_blank {
            let at = insert_at(Some(spec), picks.len())?;
            let count = a.blank_count.clamp(1, 100);
            let size = match &a.size {
                Some(s) => page_size(s)?,
                None => pick_size(&doc, picks.get(at).or_else(|| picks.last()))?,
            };
            let bytes = edit::new_blank(count, size).map_err(Fail::from)?.to_bytes(&SaveOptions::default()).map_err(Fail::from)?;
            let source = add_source_bytes(&mut doc, bytes)?;
            titles_by_source.push("blank".into());
            picks.splice(at..at, (0..count).map(|page| Pick { source, page, rotate: 0 }));
        }
        if let Some(path) = &a.insert_file {
            crate::confine::read(path)?;
            let other = Input::open(path, a.password.get()?)?;
            let index = u16::try_from(doc.source_count()).map_err(|_| Fail::usage("too many inserted documents"))?;
            let src = source(&other, a.password.get()?, index)?;
            let m = src.page_refs().len();
            let pages = match &a.src_pages {
                Some(r) => parse_pages(r, m, false)?,
                None => (0..m).collect(),
            };
            if pages.is_empty() {
                return Err(Fail::usage(format!("{path} inserts no pages")));
            }
            let at = insert_at(a.before.as_deref(), picks.len())?;
            let source = doc.add_source(src);
            titles_by_source.push(stem(path));
            picks.splice(at..at, pages.into_iter().map(|page| Pick { source, page, rotate: 0 }));
        }
        if !a.insert_images.is_empty() {
            let images = read_images(&a.insert_images)?;
            let count = images.len();
            let made = edit::images_to_pdf(&images.iter().map(|i| edit::ImageInput { name: i.name.clone(), bytes: i.bytes.as_ref().clone() }).collect::<Vec<_>>(), edit::PageSize::Natural).map_err(Fail::from)?;
            let bytes = made.to_bytes(&SaveOptions::default()).map_err(Fail::from)?;
            let source = add_source_bytes(&mut doc, bytes)?;
            titles_by_source.push(if a.insert_images.len() == 1 { stem(&a.insert_images[0]) } else { "images".into() });
            let at = insert_at(a.before.as_deref(), picks.len())?;
            picks.splice(at..at, (0..count).map(|page| Pick { source, page, rotate: 0 }));
        }
        let options = AssembleOptions { outline: outline_mode(a.outline, titles_by_source), ..Default::default() };
        doc.apply(Op::SetPages { picks, options }).map_err(Fail::from)?;
    }
    let (out, in_place) = (a.write.target(&a.file, std::slice::from_ref(&a.file))?, a.write.in_place);
    let (encrypt, unlike) = kept(&doc)?;
    let o = SaveOptions { encrypt, ..Default::default() };
    let n = doc.page_count();
    let (mut w, saved) = save_doc_report(&doc, &out, in_place, &a.write, o, n)?;
    if !inserted {
        w.source_pages = Some(sel.iter().map(|p| p + 1).collect());
    }
    let mut rep = WriteReport::new("pages", vec![a.file.clone()], a.write.dry_run);
    rep.outputs.push(w);
    rep.warnings.extend(saved.warnings);
    if unlike {
        rep.warnings.push("the inputs weren't all encrypted alike; the result is encrypted as the strictest of them: their password, and only what every encrypted input allows".into());
    }
    report(rep, g.json)
}

/// Where `--insert-blank` / `--before` puts an inserted run in the output (1-based, `end`).
fn insert_at(spec: Option<&str>, len: usize) -> Result<usize, Fail> {
    match spec {
        None => Ok(len),
        Some(s) if s.eq_ignore_ascii_case("end") || s.eq_ignore_ascii_case("last") => Ok(len),
        Some(s) => match s.parse::<usize>() {
            Ok(n) if n >= 1 => Ok((n - 1).min(len)),
            _ => Err(Fail::usage(format!("--insert-blank/--before `{s}` is a page position (1 or more) or `end`"))),
        },
    }
}

/// A pick's page size, for a blank page beside it; letter when there's no page to ask.
fn pick_size(doc: &EditDoc, p: Option<&Pick>) -> Result<[f64; 2], Fail> {
    match p {
        Some(p) => {
            let r = doc.source_pages(p.source).get(p.page).copied().ok_or_else(|| Fail::usage("that pick's page isn't in its document"))?;
            let (w, h) = edit::PageGeom::of(doc, r).size();
            Ok([w, h])
        }
        None => Ok([612.0, 792.0]),
    }
}

/// Image files as placed pictures, each checked before the document is touched.
fn read_images(paths: &[String]) -> Result<Vec<edit::picture::ImageData>, Fail> {
    let mut out = Vec::new();
    for path in paths {
        crate::confine::read(path)?;
        let bytes = std::fs::read(path).map_err(|e| Fail::io(format!("{path}: {e}")))?;
        let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        edit::picture::natural_size(&name, &bytes).map_err(Fail::from)?;
        out.push(edit::picture::ImageData { name, bytes: Arc::new(bytes) });
    }
    Ok(out)
}

/// Bytes added to `doc` as a source of pages, returning its index.
fn add_source_bytes(doc: &mut EditDoc, bytes: Vec<u8>) -> Result<usize, Fail> {
    let index = u16::try_from(doc.source_count()).map_err(|_| Fail::usage("too many inserted documents"))?;
    let src = edit::source(Arc::new(reader_ops::Bytes::Owned(bytes)), None, None, index).map_err(Fail::from)?;
    Ok(doc.add_source(Arc::new(src)))
}

// ---- rotate ----

#[derive(Args, Debug)]
pub struct RotateArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Degrees, a multiple of 90; negative is counter-clockwise.
    #[arg(long, short = 'd', allow_hyphen_values = true, default_value_t = 90)]
    pub degrees: i32,
    /// Set the rotation to --degrees instead of adding to it.
    #[arg(long)]
    pub absolute: bool,
    /// Pages to rotate (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

pub fn rotate(a: &RotateArgs, g: &Global) -> Result<(), Fail> {
    edit_each("rotate", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        doc.apply(Op::Rotate { pages: pages.clone(), degrees: a.degrees, absolute: a.absolute }).map_err(Fail::from)?;
        Ok((SaveOptions::default(), serde_json::json!({"pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(), "degrees": a.degrees, "absolute": a.absolute}), vec![]))
    })
}

// ---- crop ----

#[derive(Args, Debug)]
pub struct CropArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The visible area in page points from the displayed top-left: `x,y,w,h`.
    #[arg(long = "box", value_name = "X,Y,W,H", conflicts_with_all = ["margins", "auto", "reset"])]
    pub rect: Option<String>,
    /// Remove the crop: the pages show their whole media box again.
    #[arg(long, conflicts_with_all = ["margins", "auto"])]
    pub reset: bool,
    /// Trim from the edges: `all`, `vertical,horizontal` or `top,right,bottom,left` (points).
    #[arg(long, value_name = "T,R,B,L", conflicts_with = "auto")]
    pub margins: Option<String>,
    /// Crop to what each page draws (found by rendering), plus --padding.
    #[arg(long)]
    pub auto: bool,
    /// Space kept around the content with --auto, in points.
    #[arg(long, default_value_t = 12.0)]
    pub padding: f64,
    /// Pages to crop (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

// ---- edit-image ----

#[derive(Args, Debug)]
pub struct EditImageArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The image: its place among the images the page draws, 1-based, in the order `images --json` lists the page's placements.
    #[arg(short, long)]
    pub index: usize,
    /// Move or resize it to fill this box (its bounding box), in page points from the displayed top-left: `x,y,w,h`.
    #[arg(long, value_name = "X,Y,W,H", allow_hyphen_values = true, conflicts_with_all = ["remove", "replace"], required_unless_present_any = ["remove", "replace"])]
    pub to: Option<String>,
    /// Remove it.
    #[arg(long, conflicts_with = "replace")]
    pub remove: bool,
    /// Put these pixels (a JPEG or a PNG) in its place: the same box, clipping and order, and the
    /// same image elsewhere (another page, another use here) left as it was.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["to", "remove"])]
    pub replace: Option<String>,
}

pub fn edit_image(a: &EditImageArgs, g: &Global) -> Result<(), Fail> {
    edit_each("edit-image", &a.files, g, |_, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let list = reader_ops::edit::page_images::list(doc, page).map_err(Fail::from)?;
        let image = a.index.checked_sub(1).and_then(|i| list.get(i)).ok_or_else(|| Fail::usage(format!("page {} draws {} images; there's no image {} (1-based, as `images` lists them)", a.page, list.len(), a.index)))?;
        let index = image.index;
        let mut details = serde_json::json!({"page": a.page, "index": a.index, "object": image.object, "inline": image.inline, "from": image.rect.map(|v| (v * 100.0).round() / 100.0)});
        match (&a.to, &a.replace) {
            (Some(to), _) => {
                let v = nums(to, "--to")?;
                let [x, y, w, h] = v[..] else { return Err(Fail::usage(format!("--to `{to}` needs x,y,w,h"))) };
                let rect = [x, y, x + w, y + h];
                doc.apply(Op::MovePageImage { page, index, rect }).map_err(Fail::from)?;
                details["to"] = serde_json::json!(rect);
            }
            (None, Some(path)) => {
                crate::confine::read(path)?;
                let bytes = std::fs::read(path).map_err(|e| Fail::usage(format!("couldn't read {path}: {e}")))?;
                let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                // Checked now, so a bad file is refused before anything changes.
                reader_ops::edit::picture::natural_size(&name, &bytes).map_err(Fail::from)?;
                let image = reader_ops::edit::picture::ImageData { name, bytes: Arc::new(bytes) };
                doc.apply(Op::ReplacePageImage { page, index, image }).map_err(Fail::from)?;
                details["replaced"] = serde_json::json!(true);
            }
            (None, None) => {
                doc.apply(Op::RemovePageImage { page, index }).map_err(Fail::from)?;
                details["removed"] = serde_json::json!(true);
            }
        }
        Ok((SaveOptions::default(), details, vec![]))
    })
}

fn nums(s: &str, what: &str) -> Result<Vec<f64>, Fail> {
    s.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("{what} `{s}` is not a list of numbers")))
}

pub fn crop(a: &CropArgs, g: &Global) -> Result<(), Fail> {
    if a.rect.is_none() && a.margins.is_none() && !a.auto && !a.reset {
        return Err(Fail::usage("say how to crop: --box x,y,w,h, --margins, --auto, or --reset"));
    }
    edit_each("crop", &a.files, g, |input, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        if a.reset {
            doc.apply(Op::Uncrop { pages: pages.clone() }).map_err(Fail::from)?;
            let details: Vec<serde_json::Value> = pages.iter().map(|p| serde_json::json!({"page": p + 1, "box": null})).collect();
            return Ok((SaveOptions::default(), serde_json::json!({ "pages": details }), vec![]));
        }
        let mut boxes = Vec::new();
        let mut warnings = Vec::new();
        let core = if a.auto { Some(input.doc()?) } else { None };
        for &p in &pages {
            let (w, h) = edit::PageGeom::of(doc, doc.page(p).map_err(Fail::from)?).size();
            let r = if let Some(s) = &a.rect {
                match nums(s, "--box")?[..] {
                    [x, y, bw, bh] if bw > 0.0 && bh > 0.0 => [x, y, x + bw, y + bh],
                    _ => return Err(Fail::usage("--box takes x,y,w,h with a positive size")),
                }
            } else if let Some(m) = &a.margins {
                let (t, r, b, l) = match nums(m, "--margins")?[..] {
                    [a] => (a, a, a, a),
                    [v, hz] => (v, hz, v, hz),
                    [t, r, b, l] => (t, r, b, l),
                    _ => return Err(Fail::usage("--margins takes 1, 2 or 4 numbers")),
                };
                [l, t, w - r, h - b]
            } else {
                match edit::crop::content_bounds(core.expect("auto"), p).map_err(Fail::from)? {
                    Some(c) => [(c[0] - a.padding).max(0.0), (c[1] - a.padding).max(0.0), (c[2] + a.padding).min(w), (c[3] + a.padding).min(h)],
                    None => {
                        warnings.push(format!("page {} draws nothing; left as it was", p + 1));
                        continue;
                    }
                }
            };
            boxes.push((p, r));
        }
        if boxes.is_empty() {
            return Ok((SaveOptions::default(), serde_json::json!({ "pages": [] }), warnings));
        }
        doc.apply(Op::Crop { boxes: boxes.clone() }).map_err(Fail::from)?;
        let details: Vec<serde_json::Value> = boxes.iter().map(|(p, r)| serde_json::json!({"page": p + 1, "box": r.map(|v| (v * 100.0).round() / 100.0)})).collect();
        Ok((SaveOptions::default(), serde_json::json!({ "pages": details }), warnings))
    })
}

#[derive(Args, Debug)]
pub struct ResizeArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The new page size: a4, a3, a5, b5, letter, legal, tabloid, or WxH with a unit (`210x297mm`, `8.5x11in`, `612x792pt`; points without one). Its orientation follows each page's.
    #[arg(long, value_name = "SIZE")]
    pub size: String,
    /// Keep the content at its size, centred, instead of scaling it to fit the new size.
    #[arg(long)]
    pub center: bool,
    /// Pages to resize (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

/// A page size as `--size` takes it, in points.
pub fn page_size(s: &str) -> Result<[f64; 2], Fail> {
    if let Some((w, h)) = reader_ops::print::Sheet::paper(s) {
        return Ok([w, h]);
    }
    let t = s.trim().to_ascii_lowercase();
    let (body, k) = match () {
        _ if t.ends_with("mm") => (&t[..t.len() - 2], 72.0 / 25.4),
        _ if t.ends_with("cm") => (&t[..t.len() - 2], 72.0 / 2.54),
        _ if t.ends_with("in") => (&t[..t.len() - 2], 72.0),
        _ if t.ends_with("pt") => (&t[..t.len() - 2], 1.0),
        _ => (t.as_str(), 1.0),
    };
    match body.split('x').map(|v| v.trim().parse::<f64>()).collect::<Result<Vec<_>, _>>().as_deref() {
        Ok([w, h]) if *w > 0.0 && *h > 0.0 => Ok([w * k, h * k]),
        _ => Err(Fail::usage(format!("--size `{s}` is not a paper name or WxH (210x297mm, 8.5x11in)"))),
    }
}

pub fn resize(a: &ResizeArgs, g: &Global) -> Result<(), Fail> {
    let size = page_size(&a.size)?;
    let fit = if a.center { edit::crop::Fit::Centre } else { edit::crop::Fit::Scale };
    edit_each("resize", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        doc.apply(Op::Resize { pages: pages.clone(), size, fit }).map_err(Fail::from)?;
        let details: Vec<serde_json::Value> = pages
            .iter()
            .map(|&p| {
                let (w, h) = doc.page(p).map(|r| edit::PageGeom::of(doc, r).size()).unwrap_or((0.0, 0.0));
                serde_json::json!({"page": p + 1, "size": [(w * 100.0).round() / 100.0, (h * 100.0).round() / 100.0]})
            })
            .collect();
        Ok((SaveOptions::default(), serde_json::json!({ "pages": details, "fit": if a.center { "center" } else { "scale" } }), vec![]))
    })
}

// ---- compress / optimize ----

#[derive(Args, Debug)]
pub struct CompressArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Also re-encode images (lossy): downsample above --max-dpi, JPEG at --quality; kept only when smaller.
    #[arg(long)]
    pub images: bool,
    /// With --images: the highest resolution images keep, as drawn.
    #[arg(long, default_value_t = 150.0)]
    pub max_dpi: f32,
    /// With --images: JPEG quality, 1-100.
    #[arg(long, default_value_t = 75)]
    pub quality: u8,
    /// The finest copy no larger than SIZE, an upload limit such as 2M, 500K or 1.5MB in binary units (1M is 1,048,576 bytes). Lossless when it fits, else images scaled down and re-encoded as little as fits, never below 72 dpi at quality 60; when even that is larger, it's written and a warning says so.
    #[arg(long, value_name = "SIZE", conflicts_with_all = ["images", "max_dpi", "quality"])]
    pub target: Option<String>,
    /// Write the result even when it is larger than the input.
    #[arg(long)]
    pub force: bool,
    /// Write the result as a linearized PDF for fast web view.
    #[arg(long)]
    pub linearize: bool,
}

/// What `compress` changed.
#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct CompressReport {
    pub input_bytes: u64,
    pub output_bytes: u64,
    /// Negative when the result is larger (then the input is written unchanged unless --force).
    pub saved_bytes: i64,
    pub saved_percent: f64,
    /// Whether the copy is smaller than the input (reader-ops' `Reduced::smaller`): the app's own
    /// rule, so the CLI and the apps agree on what's worth keeping.
    pub smaller: bool,
    pub images_recompressed: usize,
    /// With --target: the size asked for, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_bytes: Option<u64>,
    /// With --target: whether what was written is no larger than `target_bytes`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_met: Option<bool>,
    /// With --target, when images were re-encoded: the resolution and JPEG quality chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpi: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<u8>,
}

/// A size as people read it: bytes, or KiB, MiB or GiB to two places.
fn human_size(b: u64) -> String {
    match b {
        0..1024 => format!("{b} B"),
        1024..0x10_0000 => format!("{:.2} KiB", b as f64 / 1024.0),
        0x10_0000..0x4000_0000 => format!("{:.2} MiB", b as f64 / 1048576.0),
        _ => format!("{:.2} GiB", b as f64 / 1073741824.0),
    }
}

/// Why a reduced copy couldn't be made, as the CLI says it.
fn reduced(f: edit::compress::Failed) -> Fail {
    use edit::compress::Failed;
    match f {
        Failed::Write(e) => Fail::from(e),
        Failed::Cancelled => Fail::from(reader_core::Error::new(reader_core::ErrorKind::Cancelled, "cancelled")),
        f => Fail::new("write_failed", 6, f.to_string()).hint("this is a bug; please report it with the input file"),
    }
}

/// `compress` and `optimize`: the app's Reduce File Size (reader-ops' `compress::reduce`), at the
/// lossless level or with `--images`' own resolution and quality. The copy is written whole,
/// checked to open with every page and kept encrypted as the input is; one that isn't smaller is
/// thrown away and the input written unchanged, unless --force. With `fit` (bytes), the finest
/// copy that fits it (`compress::reduce_to_target`), by the same rule.
fn compress_run(command: &str, e: &EditFiles, g: &Global, images: Option<(f32, u8)>, fit: Option<u64>, force: bool, linearize: bool) -> Result<(), Fail> {
    let files = e.inputs()?;
    let many = files.len() > 1;
    let mut fails = crate::out::Failures::default();
    if e.write.incremental {
        return Err(Fail::usage("compress writes the whole file: --incremental doesn't apply"));
    }
    const UNCHANGED: &str = "the rewritten file wasn't smaller; the input is written unchanged (--force keeps the rewrite)";
    let level = match images {
        None => edit::compress::Level::Lossless,
        Some((max_dpi, quality)) => edit::compress::Level::Custom { max_dpi, quality },
    };
    for name in &files {
        let r = (|| -> Result<(), Fail> {
            let input = Input::open(name, e.password.get()?)?;
            let doc = open(&input, e.password.get()?)?;
            let in_bytes = input.bytes.as_ref().as_ref().len() as u64;
            let mut rep = CompressReport::default();
            let (out, in_place) = target(&e.write, name, &files, many)?;
            let pages = doc.page_count();
            let cancel = reader_core::CancelToken::new();
            let mut warnings = Vec::new();
            // A copy is a rewrite, so a signed input's signatures don't survive it (the apps say
            // so before they make one).
            if doc.signatures() > 0 {
                warnings.push("the input is digitally signed; a compressed copy is a rewrite, so it has no signatures".into());
            }
            // Written whole, so nothing of the input is left in it; the bytes first, where they
            // aren't kept (a dry run, or stdout).
            let mut targeted = None;
            let (made, bytes) = if e.write.dry_run || out == "-" {
                let (bytes, made) = match fit {
                    Some(max) => {
                        let (bytes, t) = edit::compress::reduce_to_target_bytes_with_options(&doc, max, linearize, &cancel).map_err(reduced)?;
                        targeted = Some(t);
                        (bytes, t.reduced)
                    }
                    None => edit::compress::reduce_to_bytes_with_options(&doc, level, linearize, &cancel).map_err(reduced)?,
                };
                (made, Some(bytes))
            } else {
                // Beside the target under a random name (the put renames over it): nothing can be
                // planted there ahead, and a copy that isn't kept never reaches the target.
                let tmp = reader_ops::pdf::durable::temp_beside(Path::new(&out), "compress");
                let made = match fit {
                    Some(max) => edit::compress::reduce_to_target_with_options(&doc, max, linearize, &tmp, &cancel).map(|t| {
                        targeted = Some(t);
                        t.reduced
                    }),
                    None => edit::compress::reduce_with_options(&doc, level, linearize, &tmp, &cancel),
                }
                .map_err(|err| {
                    let _ = std::fs::remove_file(&tmp);
                    reduced(err)
                })?;
                if made.smaller() || force {
                    reader_ops::pdf::durable::replace(&tmp, Path::new(&out)).map_err(|err| Fail::io(format!("{out}: {err}")))?;
                } else {
                    let _ = std::fs::remove_file(&tmp);
                    warnings.push(UNCHANGED.into());
                    // In place: the input is already there, untouched. Elsewhere: its bytes
                    // written whole, through a temporary name of its own (never a fixed one
                    // beside the target, where a symlink could be planted).
                    if !in_place {
                        reader_ops::pdf::durable::write(Path::new(&out), input.bytes.as_ref().as_ref()).map_err(|err| Fail::io(format!("{out}: {err}")))?;
                    }
                }
                (made, None)
            };
            // Stdout by the file's rule: the input unchanged when the copy isn't smaller. A dry run
            // writes nothing there either.
            if let Some(bytes) = bytes
                && out == "-"
                && !e.write.dry_run
            {
                if made.smaller() || force {
                    crate::out::emit(&bytes)?;
                } else {
                    warnings.push(UNCHANGED.into());
                    crate::out::emit(input.bytes.as_ref().as_ref())?;
                }
            }
            let kept = made.smaller() || force || e.write.dry_run;
            rep.images_recompressed = made.images;
            rep.smaller = made.smaller();
            rep.input_bytes = in_bytes;
            rep.output_bytes = if kept { made.after } else { in_bytes };
            rep.saved_bytes = in_bytes as i64 - rep.output_bytes as i64;
            rep.saved_percent = if in_bytes > 0 { ((rep.saved_bytes as f64 / in_bytes as f64) * 1000.0).round() / 10.0 } else { 0.0 };
            // Against what was written: the input itself when the copy wasn't kept.
            if let Some(t) = targeted {
                let met = rep.output_bytes <= t.target_bytes;
                rep.target_bytes = Some(t.target_bytes);
                rep.target_met = Some(met);
                if let Some((dpi, quality)) = t.rung.filter(|_| kept) {
                    (rep.dpi, rep.quality) = (Some(dpi), Some(quality));
                }
                if !met {
                    warnings.push(format!("target {} not met: smallest readable copy is {}", human_size(t.target_bytes), human_size(rep.output_bytes)));
                }
            }
            let written = Written { path: out.clone(), bytes: rep.output_bytes, pages, source_pages: None, mode: Some("rewrite".into()), reason: None, signatures: None };
            let mut wr = WriteReport::new(command, vec![name.clone()], e.write.dry_run);
            wr.outputs.push(written);
            wr.details = serde_json::to_value(&rep).unwrap_or_default();
            wr.warnings = warnings;
            // Not when the PDF itself goes to stdout: a summary there would be part of the file.
            if !g.json && out != "-" {
                match (rep.target_bytes, rep.target_met) {
                    (Some(t), Some(met)) => {
                        let change = if rep.saved_bytes == 0 { "unchanged".to_string() } else { format!("{}% smaller", rep.saved_percent) };
                        let fit = if met { format!("under the target of {}", human_size(t)) } else { format!("over the target of {}, the smallest readable copy", human_size(t)) };
                        line(format!("{name}: {} -> {} ({change}); {fit}", human_size(rep.input_bytes), human_size(rep.output_bytes)))?;
                    }
                    _ => line(format!("{name}: {} -> {} bytes ({}% smaller)", rep.input_bytes, rep.output_bytes, rep.saved_percent))?,
                }
            }
            report(wr, g.json)
        })();
        if let Err(err) = r {
            if !many {
                return Err(err);
            }
            fails.add(err.file(name), g.json);
        }
    }
    fails.finish()
}

pub fn compress(a: &CompressArgs, g: &Global) -> Result<(), Fail> {
    let target = a.target.as_deref().map(|t| edit::compress::parse_target_size(t).map_err(|e| Fail::usage(format!("--target: {e}")))).transpose()?;
    compress_run("compress", &a.files, g, a.images.then_some((a.max_dpi, a.quality)), target, a.force, a.linearize)
}

#[derive(Args, Debug)]
pub struct OptimizeArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Write the result as a linearized PDF for fast web view.
    #[arg(long)]
    pub linearize: bool,
}

pub fn optimize(a: &OptimizeArgs, g: &Global) -> Result<(), Fail> {
    compress_run("optimize", &a.files, g, None, None, false, a.linearize)
}

// ---- decrypt / encrypt ----

#[derive(Args, Debug)]
pub struct DecryptArgs {
    #[command(flatten)]
    pub files: EditFiles,
}

pub fn decrypt(a: &DecryptArgs, g: &Global) -> Result<(), Fail> {
    edit_each("decrypt", &a.files, g, |input, doc| {
        let o = SaveOptions { mode: SaveMode::Rewrite, ..Default::default() };
        if !doc.source(0).trailer.encrypted {
            return Ok((o, serde_json::json!({"was_encrypted": false}), vec![format!("{} wasn't encrypted", input.name)]));
        }
        Ok((o, serde_json::json!({"was_encrypted": true}), vec![]))
    })
}

#[derive(Args, Debug)]
pub struct EncryptArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// A file holding the password needed to open the result, its first line (none: anyone can
    /// open it, permissions still apply). Keep it this user's only (0600).
    #[arg(long, value_name = "PATH")]
    pub user_password_file: Option<String>,
    /// A file holding the password that lifts the restrictions (default: the user password).
    #[arg(long, value_name = "PATH")]
    pub owner_password_file: Option<String>,
    /// What readers may do: `all`, `none`, or a list of print, print-hq, modify, copy, annotate, fill, accessibility, assemble.
    #[arg(long, value_delimiter = ',', default_value = "all")]
    pub allow: Vec<String>,
    /// Leave the XMP metadata readable.
    #[arg(long)]
    pub plain_metadata: bool,
}

pub fn encrypt(a: &EncryptArgs, g: &Global) -> Result<(), Fail> {
    let all = a.allow.iter().any(|s| s == "all");
    let has = |k: &str| all || a.allow.iter().any(|s| s == k);
    for s in &a.allow {
        if !["all", "none", "print", "print-hq", "modify", "copy", "annotate", "fill", "accessibility", "assemble"].contains(&s.as_str()) {
            return Err(Fail::usage(format!("unknown permission `{s}`")));
        }
    }
    let read = |p: &Option<String>| p.as_deref().map(crate::secret::from_file).transpose();
    let user = read(&a.user_password_file)?.unwrap_or_default();
    let owner = read(&a.owner_password_file)?.unwrap_or_else(|| user.clone());
    let eo = edit::EncryptOptions {
        user_password: user.to_string(),
        owner_password: owner.to_string(),
        print: has("print"),
        print_high_quality: has("print-hq"),
        modify: has("modify"),
        copy: has("copy"),
        annotate: has("annotate"),
        fill_forms: has("fill"),
        accessibility: has("accessibility"),
        assemble: has("assemble"),
        encrypt_metadata: !a.plain_metadata,
    };
    if eo.user_password.is_empty() && eo.owner_password.is_empty() {
        return Err(Fail::usage("give a user password, an owner password, or both"));
    }
    edit_each("encrypt", &a.files, g, |_, _| {
        let o = SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(eo.clone()), ..Default::default() };
        Ok((o, serde_json::json!({"method": "aes256", "user_password": !eo.user_password.is_empty(), "allow": a.allow}), vec![]))
    })
}

// ---- metadata ----

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum MetaAction {
    /// Print the metadata.
    Get,
    /// Change it (needs -o or --in-place).
    Set,
}

#[derive(Args, Debug)]
pub struct MetadataArgs {
    pub action: MetaAction,
    #[command(flatten)]
    pub files: EditFiles,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub author: Option<String>,
    #[arg(long)]
    pub subject: Option<String>,
    #[arg(long)]
    pub keywords: Option<String>,
    #[arg(long)]
    pub creator: Option<String>,
    #[arg(long)]
    pub producer: Option<String>,
    /// ISO 8601 (`2024-05-01T12:00:00Z`) or `now`.
    #[arg(long)]
    pub creation_date: Option<String>,
    /// ISO 8601 or `now`.
    #[arg(long)]
    pub modification_date: Option<String>,
    /// Any info entry: `Key=Value`; repeat.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    pub set: Vec<String>,
    /// Remove an entry (`title`, `Company`...); repeat.
    #[arg(long, value_name = "KEY")]
    pub unset: Vec<String>,
    /// Start from an empty info dictionary.
    #[arg(long)]
    pub clear: bool,
    /// Remove the XMP packet (readers may show it instead of the info dictionary).
    #[arg(long)]
    pub strip_xmp: bool,
    /// With get: include the XMP packet.
    #[arg(long)]
    pub xmp: bool,
}

/// `reader.metadata/1`
#[derive(Serialize, JsonSchema)]
pub struct MetadataDoc {
    schema: String,
    file: String,
    #[serde(flatten)]
    metadata: edit::Metadata,
}

pub fn metadata(a: &MetadataArgs, g: &Global) -> Result<(), Fail> {
    if a.action == MetaAction::Get {
        return crate::input::each_file(&a.files.files, a.files.password.get()?, g.json, |input| {
            let doc = open(input, a.files.password.get()?)?;
            let m = edit::get_metadata(&doc, a.xmp);
            if g.json {
                return print_json(&MetadataDoc { schema: schema("metadata"), file: input.name.clone(), metadata: m });
            }
            for (k, v) in [("title", &m.title), ("author", &m.author), ("subject", &m.subject), ("keywords", &m.keywords), ("creator", &m.creator), ("producer", &m.producer), ("created", &m.creation_date), ("modified", &m.modification_date)] {
                if let Some(v) = v {
                    line(format!("{:<10} {v}", format!("{k}:")))?;
                }
            }
            for (k, v) in &m.custom {
                line(format!("{:<10} {v}", format!("{k}:")))?;
            }
            if let Some(x) = &m.xmp {
                line(x)?;
            }
            Ok(())
        });
    }
    let mut changes: Vec<(String, Option<String>)> = Vec::new();
    for (k, v) in [("title", &a.title), ("author", &a.author), ("subject", &a.subject), ("keywords", &a.keywords), ("creator", &a.creator), ("producer", &a.producer), ("creation_date", &a.creation_date), ("modification_date", &a.modification_date)] {
        if let Some(v) = v {
            changes.push((k.into(), Some(v.clone())));
        }
    }
    for s in &a.set {
        let (k, v) = s.split_once('=').ok_or_else(|| Fail::usage(format!("--set `{s}` is not KEY=VALUE")))?;
        changes.push((k.trim().into(), Some(v.into())));
    }
    for k in &a.unset {
        changes.push((k.clone(), None));
    }
    if changes.is_empty() && !a.clear && !a.strip_xmp {
        return Err(Fail::usage("nothing to set: give --title, --set KEY=VALUE, --unset KEY, --clear or --strip-xmp"));
    }
    edit_each("metadata", &a.files, g, |_, doc| {
        let had_xmp = edit::get_metadata(doc, false).has_xmp;
        doc.apply(Op::SetMetadata { changes: changes.clone(), clear: a.clear, strip_xmp: a.strip_xmp }).map_err(Fail::from)?;
        let mut w = vec![];
        if had_xmp && !a.strip_xmp {
            w.push("the document also has XMP metadata, which some readers show instead; --strip-xmp removes it".into());
        }
        Ok((SaveOptions::default(), serde_json::to_value(edit::get_metadata(doc, false)).unwrap_or_default(), w))
    })
}

// ---- images-to-pdf ----

#[derive(Args, Debug)]
pub struct ImagesToPdfArgs {
    /// JPEG or PNG files (or quoted globs), one page each, in order.
    #[arg(required = true, num_args = 1.., value_name = "IMAGE")]
    pub images: Vec<String>,
    #[arg(short, long, required = true)]
    pub output: String,
    /// `fit` (page = image at its resolution), `a4`, `letter`, `legal`, `a3`, `a5`, or `WxH` in points.
    #[arg(long, default_value = "fit")]
    pub page_size: String,
    /// Resolution for `fit`, over the one the image records (without it, the image's own, else 72 dpi).
    #[arg(long)]
    pub dpi: Option<f64>,
    /// Margin on fixed page sizes, in points.
    #[arg(long, default_value_t = 0.0)]
    pub margin: f64,
    /// Swap width and height of a fixed page size.
    #[arg(long)]
    pub landscape: bool,
    #[arg(long)]
    pub dry_run: bool,
}

/// Image arguments with quoted globs expanded (sorted), in order.
fn image_files(images: &[String]) -> Result<Vec<String>, Fail> {
    let mut files = Vec::new();
    for p in images {
        if !std::path::Path::new(p).exists() && p.contains(['*', '?', '[']) {
            let mut v: Vec<String> = glob::glob(p).map_err(|e| Fail::usage(e.to_string()))?.filter_map(|r| r.ok()).filter(|q| crate::confine::readable(q)).map(|q| q.to_string_lossy().into_owned()).collect();
            v.sort();
            files.extend(v);
        } else {
            files.push(p.clone());
        }
    }
    Ok(files)
}

/// One page per image file, written to `output`, reported as `command`.
fn write_images(command: &str, files: Vec<String>, output: &str, size: edit::PageSize, dry_run: bool, g: &Global) -> Result<(), Fail> {
    check_not_input(output, &files)?;
    for f in &files {
        crate::confine::read(f)?;
    }
    let inputs: Vec<edit::ImageInput> = files.iter().map(|f| std::fs::read(f).map(|bytes| edit::ImageInput { name: f.clone(), bytes }).map_err(|e| Fail::io(format!("{f}: {e}")))).collect::<Result<_, _>>()?;
    let doc = edit::images_to_pdf(&inputs, size).map_err(Fail::from)?;
    let w = WriteOpts { dry_run, ..Default::default() };
    let written = save_doc(&doc, output, false, &w, SaveOptions { object_streams: Some(true), ..Default::default() }, inputs.len())?;
    let mut rep = WriteReport::new(command, files, dry_run);
    rep.outputs.push(written);
    report(rep, g.json)
}

pub fn images_to_pdf(a: &ImagesToPdfArgs, g: &Global) -> Result<(), Fail> {
    let files = image_files(&a.images)?;
    let size = match a.page_size.to_ascii_lowercase().as_str() {
        // The pages the desktop app makes from dropped images, unless --dpi says otherwise.
        "fit" => a.dpi.map_or(edit::PageSize::Natural, |d| edit::PageSize::Fit { dpi: Some(d) }),
        s => {
            let (w, h) = match s {
                "a4" => (595.28, 841.89),
                "letter" => (612.0, 792.0),
                "legal" => (612.0, 1008.0),
                "a3" => (841.89, 1190.55),
                "a5" => (419.53, 595.28),
                other => {
                    let v = other.split(['x', 'X']).map(|n| n.trim().parse::<f64>()).collect::<Result<Vec<_>, _>>().map_err(|_| Fail::usage(format!("--page-size `{other}` is not fit, a4, letter, legal, a3, a5 or WxH")))?;
                    match v[..] {
                        [w, h] if w > 0.0 && h > 0.0 => (w, h),
                        _ => return Err(Fail::usage("--page-size WxH needs two positive numbers")),
                    }
                }
            };
            let (w, h) = if a.landscape { (h, w) } else { (w, h) };
            edit::PageSize::Fixed { w, h, margin: a.margin }
        }
    };
    write_images("images-to-pdf", files, &a.output, size, a.dry_run, g)
}

#[derive(Args, Debug)]
pub struct ReplaceArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Text to find (whitespace matches any run of it).
    #[arg(long, required_unless_present = "pattern")]
    pub query: Option<String>,
    /// A kind of text instead, each match checked (an IBAN's check digits, a card number's Luhn
    /// digit): email, phone, iban, card, date or url.
    #[arg(long, value_parser = ["email", "phone", "iban", "card", "date", "url"], conflicts_with = "query")]
    pub pattern: Option<String>,
    /// What each match becomes.
    #[arg(long, allow_hyphen_values = true)]
    pub with: String,
    /// Pages to change (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Match case.
    #[arg(long, short = 's')]
    pub case_sensitive: bool,
    /// Match only whole words.
    #[arg(long, short = 'w')]
    pub whole_word: bool,
    /// Treat the query as a regular expression.
    #[arg(long, short = 'e')]
    pub regex: bool,
    /// Match letters regardless of accents ("cafe" finds "café").
    #[arg(long)]
    pub ignore_diacritics: bool,
}

/// `replace`: the same engine the agent tools' `content replace` and the app's find bar use, so a
/// script, `batch` and an agent change text alike.
///
/// A match it refuses (its text spans runs or lines, its line would change) is not a failure: the
/// rest are replaced and the file is written, as the app does. So the exit status stays 0, like
/// `search` and `find` with no matches and every other writing command; the plain output always
/// says how many were replaced and why the rest weren't (`--json`: `details.replaced`,
/// `details.refused` and `details.left`).
pub fn replace(a: &ReplaceArgs, g: &Global) -> Result<(), Fail> {
    edit_each_with("replace", &a.files, g, |input, doc| {
        let base = input.doc()?;
        let mut args = Map::new();
        args.insert("op".into(), serde_json::json!("replace"));
        if let Some(q) = &a.query {
            args.insert("query".into(), serde_json::json!(q));
        }
        if let Some(p) = &a.pattern {
            args.insert("pattern".into(), serde_json::json!(p));
        }
        for (k, v) in [
            ("with", serde_json::json!(a.with)),
            ("pages", serde_json::json!(a.pages)),
            ("case_sensitive", serde_json::json!(a.case_sensitive)),
            ("whole_word", serde_json::json!(a.whole_word)),
            ("regex", serde_json::json!(a.regex)),
            ("ignore_diacritics", serde_json::json!(a.ignore_diacritics)),
        ] {
            args.insert(k.into(), v);
        }
        let host = crate::mcp::Files { password: a.files.password.get()?.map(|p| crate::secret::Secret::new(p.to_string())) };
        let done = reader_mcp::pdf::call(reader_mcp::pdf::Kind::File, "content", &args, doc, base, &host).map_err(Fail::usage)?;
        let (summary, warnings) = replace_said(&done.answer);
        Ok((SaveOptions::default(), done.answer, warnings, Some(summary)))
    })
}

/// What a replace did, for people: a line with the counts and why each refused match stayed as it
/// was, and a warning for every character the runs' fonts lacked. Refusals are grouped by page and
/// reason (a page's several matches of one run share it); past a few, the rest are counted.
/// (`left`, what the query or the ids' texts still finds, is `details`' for scripts: the line keeps
/// to what changed and why the rest didn't.)
fn replace_said(answer: &serde_json::Value) -> (String, Vec<String>) {
    let n = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_u64).unwrap_or(0);
    let replaced = n(answer, "replaced");
    let refused = answer.get("refused").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    // "0 replaced" first, as a person reads the count: the file was written, but nothing changed.
    let mut said = if replaced == 0 { "0 replaced".to_string() } else { format!("replaced {replaced}") };
    if !refused.is_empty() {
        said.push_str(&format!(" ({} refused)", refused.len()));
    } else if replaced == 0 {
        said.push_str(": no match found");
    }
    // Why each stayed, a line a page and reason with how many matches it covers.
    let mut why: Vec<(String, usize)> = Vec::new();
    for r in &refused {
        let line = format!("page {}: {}", n(r, "page"), r.get("reason").and_then(serde_json::Value::as_str).unwrap_or("it can't be replaced"));
        match why.iter_mut().find(|(l, _)| *l == line) {
            Some((_, count)) => *count += 1,
            None => why.push((line, 1)),
        }
    }
    // A page's worth or two says why; a document's worth would bury the line.
    const SHOWN: usize = 4;
    if !why.is_empty() {
        said.push_str(": ");
        let lines: Vec<String> = why.iter().take(SHOWN).map(|(l, count)| if *count > 1 { format!("{l} ({count} matches)") } else { l.clone() }).collect();
        said.push_str(&lines.join("; "));
        let hidden: usize = why.iter().skip(SHOWN).map(|(_, count)| count).sum();
        if hidden > 0 {
            said.push_str(&format!("; and {hidden} more refused"));
        }
    }
    let mut warnings = Vec::new();
    for f in answer.get("fallbacks").and_then(serde_json::Value::as_array).into_iter().flatten() {
        let page = n(f, "page");
        let chars = f.get("characters").and_then(serde_json::Value::as_str).unwrap_or_default();
        let font = f.get("font").and_then(serde_json::Value::as_str).unwrap_or("another font");
        warnings.push(format!("page {page}: {chars} set in {font} (the run's font lacks {})", if chars.chars().count() == 1 { "it" } else { "them" }));
    }
    (said, warnings)
}

fn block_lines(core: &reader_core::Document, page: usize, n: usize, allow_line_only: bool) -> Result<Vec<[f64; 4]>, Fail> {
    let cancel = reader_core::CancelToken::new();
    let pass = reader_export::Pass::sample(core, &cancel).map_err(Fail::from)?;
    let found = reader_export::text_blocks(core, page, &pass, &cancel).map_err(Fail::from)?;
    let b = n.checked_sub(1).and_then(|i| found.get(i)).ok_or_else(|| Fail::usage(format!("page {} has {} blocks; there's no block {n}", page + 1, found.len())))?;
    if !allow_line_only
        && let Some(why) = b.line_only()
    {
        return Err(Fail::usage(why));
    }
    Ok(b.lines.iter().map(|l| [l.rect.x0 as f64, l.rect.y0 as f64, l.rect.x1 as f64, l.rect.y1 as f64]).collect())
}

fn fallback_warnings(s: &reader_ops::edit::text::Setting) -> Vec<String> {
    s.fallbacks
        .iter()
        .map(|f| format!("{} set in {} (the run's font lacks {})", f.chars.iter().collect::<String>(), f.font, if f.chars.len() == 1 { "it" } else { "them" }))
        .collect()
}

fn round_rect(r: [f64; 4]) -> [f64; 4] {
    r.map(|v| (v * 100.0).round() / 100.0)
}

fn parse_width(s: &str) -> Result<[f64; 2], Fail> {
    let mut parts = s.split(',');
    let x0 = parts.next().and_then(|v| v.trim().parse::<f64>().ok());
    let x1 = parts.next().and_then(|v| v.trim().parse::<f64>().ok());
    match (x0, x1, parts.next()) {
        (Some(x0), Some(x1), None) if x0.is_finite() && x1.is_finite() && x1 > x0 => Ok([x0, x1]),
        _ => Err(Fail::usage("--width takes X0,X1 in page points, with X1 greater than X0")),
    }
}

fn parse_pair_1based(s: &str, what: &str) -> Result<(usize, usize), Fail> {
    let mut parts = s.split(',');
    let a = parts.next().and_then(|v| v.trim().parse::<usize>().ok());
    let b = parts.next().and_then(|v| v.trim().parse::<usize>().ok());
    match (a, b, parts.next()) {
        (Some(a), Some(b), None) if a > 0 && b > 0 => Ok((a, b)),
        _ => Err(Fail::usage(format!("{what} takes two 1-based numbers, comma-separated (for example 2,3)"))),
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("target").required(true).args(["run", "block"])))]
pub struct MoveTextArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The run of text: its place among the page's runs, 1-based, as runs lists them.
    #[arg(short, long)]
    pub run: Option<usize>,
    /// The block of text: its place among the page's blocks, 1-based, as blocks lists them.
    #[arg(short, long)]
    pub block: Option<usize>,
    /// Horizontal offset in points, positive right.
    #[arg(long, allow_negative_numbers = true, default_value_t = 0.0)]
    pub dx: f64,
    /// Vertical offset in points, positive down.
    #[arg(long, allow_negative_numbers = true, default_value_t = 0.0)]
    pub dy: f64,
}

pub fn move_text(a: &MoveTextArgs, g: &Global) -> Result<(), Fail> {
    use reader_ops::edit::text::TextTarget;
    let delta = [a.dx, a.dy];
    if delta == [0.0; 2] || !delta.iter().all(|v| v.is_finite()) {
        return Err(Fail::usage("provide a nonzero, finite offset with --dx or --dy"));
    }
    edit_each("move-text", &a.files, g, |input, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let target = match (a.run, a.block) {
            (Some(n), None) if n > 0 => TextTarget::Run(n - 1),
            (None, Some(n)) => TextTarget::Block(block_lines(input.doc()?, page, n, true)?),
            _ => return Err(Fail::usage("specify a 1-based run or block number")),
        };
        let res = doc.apply(Op::MoveText { page, target, delta }).map_err(Fail::from)?;
        let reader_ops::edit::OpResult::Placed { rect, .. } = res else {
            return Err(Fail::usage("not a text move"));
        };
        let details = serde_json::json!({
            "page": a.page,
            "run": a.run,
            "block": a.block,
            "dx": a.dx,
            "dy": a.dy,
            "rect": round_rect(rect),
        });
        Ok((SaveOptions::default(), details, Vec::new()))
    })
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("target").required(true).args(["run", "block", "match_text"])))]
#[command(group(ArgGroup::new("action").required(true).args(["text", "delete", "width"])))]
pub struct EditTextArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The run of text: its place among the page's runs, 1-based, as runs lists them.
    #[arg(short, long, conflicts_with_all = ["block", "match_text"])]
    pub run: Option<usize>,
    /// Or a block of text, set anew as a paragraph: its place among the page's blocks, 1-based, as
    /// blocks lists them.
    #[arg(short, long, conflicts_with_all = ["run", "match_text"])]
    pub block: Option<usize>,
    /// Or the run by its exact text on the page (all of it, as runs shows it). When several runs
    /// say it, pick one with --occurrence or take them all with --all.
    #[arg(long = "match", value_name = "TEXT", allow_hyphen_values = true)]
    pub match_text: Option<String>,
    /// With --match: the run matching it, 1-based (2 is the second).
    #[arg(long, value_name = "N", requires = "match_text", conflicts_with = "all")]
    pub occurrence: Option<usize>,
    /// With --match: every run on the page matching it.
    #[arg(long, requires = "match_text", conflicts_with = "occurrence")]
    pub all: bool,
    /// What it says after.
    #[arg(long, allow_hyphen_values = true)]
    pub text: Option<String>,
    /// Remove the run or block instead of setting it.
    #[arg(long)]
    pub delete: bool,
    /// Reflow the block to this width in page points: X0,X1 from the page's left edge.
    #[arg(long, value_name = "X0,X1", requires = "block")]
    pub width: Option<String>,
    /// Set the run in this standard font or system family instead of its own (a new face for a
    /// line whose font can't set the text).
    #[arg(long, conflicts_with = "block")]
    pub font: Option<String>,
    /// Or in this TTF, OTF or collection (embedded, subsetted to the text).
    #[arg(long, value_name = "PATH", conflicts_with = "block")]
    pub font_file: Option<String>,
    /// The face's index in a collection (0 is the first).
    #[arg(long, default_value_t = 0)]
    pub font_index: u32,
    /// Override the run's font size, in points.
    #[arg(long, conflicts_with_all = ["block", "delete"])]
    pub size: Option<f64>,
    /// Override the run's text colour: a name (black, red...) or #rrggbb.
    #[arg(long, conflicts_with_all = ["block", "delete"])]
    pub color: Option<String>,
    /// A block left a line or more shorter: close up the space below it too, where the editor
    /// would offer to.
    #[arg(long, requires = "block")]
    pub close_up: bool,
    /// A block grown past the room it can make below it: set over what's below (never off the
    /// page).
    #[arg(long, requires = "block", conflicts_with = "fit")]
    pub overlap: bool,
    /// A block grown past the room it can make below it: set as little smaller as fits it (half a
    /// point at a time, a tenth at most).
    #[arg(long, requires = "block")]
    pub fit: bool,
}

pub fn edit_text(a: &EditTextArgs, g: &Global) -> Result<(), Fail> {
    use reader_ops::edit::text::TextTarget;
    enum Action<'a> {
        Set(&'a str),
        Delete,
        Width(&'a str),
    }
    edit_each("edit-text", &a.files, g, |input, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let action = match (a.text.as_deref(), a.delete, a.width.as_deref()) {
            (Some(t), false, None) => Action::Set(t),
            (None, true, None) => Action::Delete,
            (None, false, Some(w)) => Action::Width(w),
            _ => return Err(Fail::usage("give one of --text, --delete or --width")),
        };
        if let Some(n) = a.block {
            match action {
                Action::Delete => {
                    let lines = block_lines(input.doc()?, page, n, true)?;
                    let reader_ops::edit::OpResult::Text(s) = doc.apply(Op::DeleteText { page, target: TextTarget::Block(lines) }).map_err(Fail::from)? else {
                        return Err(Fail::usage("not a text edit"));
                    };
                    let details = serde_json::json!({"page": a.page, "block": n, "deleted": true, "fallbacks": s.fallbacks});
                    return Ok((SaveOptions::default(), details, fallback_warnings(&s)));
                }
                Action::Width(w) => {
                    let lines = block_lines(input.doc()?, page, n, false)?;
                    let x = parse_width(w)?;
                    let text = reader_ops::edit::text::block_text(doc, page, &lines).map_err(Fail::from)?;
                    use reader_ops::edit::text::{Editing, Grow, Search};
                    let grow = if a.overlap {
                        Grow::Overlap
                    } else if a.fit {
                        let mut e = Editing::block(doc, page, &lines, 1.0).map_err(Fail::from)?;
                        e.set_width(x).map_err(Fail::from)?;
                        match e.fit(&text, Search::Full).map_err(Fail::from)? {
                            Some((f, _)) if f < 1.0 => Grow::Fit(f),
                            Some(_) => Grow::Push,
                            None => return Err(Fail::usage("It doesn't fit, even a tenth smaller.")),
                        }
                    } else {
                        Grow::Push
                    };
                    let res = doc.apply(Op::ReflowText { page, lines: lines.clone(), x, grow }).map_err(Fail::from)?;
                    let reader_ops::edit::OpResult::Placed { rect, lines: now, setting: s } = res else {
                        return Err(Fail::usage("not a text edit"));
                    };
                    let closed = match (&s.close_up, a.close_up) {
                        (Some(c), true) => doc.apply(Op::CloseUp { page, lines: c.lines.clone(), by: c.by, leading: c.leading }).map(|_| c.by).map_err(Fail::from).map(Some)?,
                        _ => None,
                    };
                    let details = serde_json::json!({
                        "page": a.page,
                        "block": n,
                        "width": x,
                        "rect": round_rect(rect),
                        "lines": now.iter().map(|l| round_rect(*l)).collect::<Vec<_>>(),
                        "fallbacks": s.fallbacks,
                        "close_up": s.close_up.as_ref().map(|c| c.by),
                        "closed_up": closed,
                        "grow": grow,
                    });
                    return Ok((SaveOptions::default(), details, fallback_warnings(&s)));
                }
                Action::Set(t) => {
                    let lines = block_lines(input.doc()?, page, n, false)?;
                    let from = reader_ops::edit::text::block_text(doc, page, &lines).map_err(Fail::from)?;
                    use reader_ops::edit::text::{Editing, Grow, Search};
                    let grow = if a.overlap {
                        Grow::Overlap
                    } else if a.fit {
                        match Editing::block(doc, page, &lines, 1.0).and_then(|mut e| e.fit(t, Search::Full)).map_err(Fail::from)? {
                            Some((f, _)) if f < 1.0 => Grow::Fit(f),
                            Some(_) => Grow::Push,
                            None => return Err(Fail::usage("It doesn't fit, even a tenth smaller.")),
                        }
                    } else {
                        Grow::Push
                    };
                    let reader_ops::edit::OpResult::Text(s) = doc.apply(Op::EditBlock { page, lines, text: t.to_string(), grow }).map_err(Fail::from)? else {
                        return Err(Fail::usage("not a text edit"));
                    };
                    let closed = match (&s.close_up, a.close_up) {
                        (Some(c), true) => doc.apply(Op::CloseUp { page, lines: c.lines.clone(), by: c.by, leading: c.leading }).map(|_| c.by).map_err(Fail::from).map(Some)?,
                        _ => None,
                    };
                    let details = serde_json::json!({"page": a.page, "block": n, "from": from, "to": t, "fallbacks": s.fallbacks, "close_up": s.close_up.as_ref().map(|c| c.by), "closed_up": closed, "grow": grow});
                    return Ok((SaveOptions::default(), details, fallback_warnings(&s)));
                }
            }
        }
        if a.width.is_some() {
            return Err(Fail::usage("--width needs --block"));
        }
        let runs = reader_ops::edit::text::runs(doc, page).map_err(Fail::from)?;
        // The runs to set: --run's, or the ones --match names (its --occurrence'th, every one with
        // --all, else the only one), by their place in the page's runs (0-based, as the ops take it).
        let (targets, from) = if let Some(t) = a.match_text.as_deref() {
            if t.is_empty() {
                return Err(Fail::usage("--match can't be empty: give a run's exact text, as runs shows it"));
            }
            let found: Vec<usize> = runs.iter().filter(|r| r.text == t).map(|r| r.index).collect();
            if found.is_empty() {
                return Err(Fail::usage(format!("no text run on page {} matches {t:?}; runs lists the page's text", a.page)));
            }
            let picked = match (a.occurrence, a.all) {
                (Some(0), _) => return Err(Fail::usage("--occurrence is 1-based: 1 is the first match")),
                (Some(n), _) => {
                    let index = n.checked_sub(1).and_then(|i| found.get(i)).copied().ok_or_else(|| Fail::usage(format!("page {} has {} runs matching {t:?}; --occurrence takes 1 to {}", a.page, found.len(), found.len())))?;
                    vec![index]
                }
                (None, true) => found,
                (None, false) if found.len() == 1 => found,
                (None, false) => {
                    let nums: Vec<String> = found.iter().map(|i| (i + 1).to_string()).collect();
                    return Err(Fail::usage(format!("page {} has {} runs matching {t:?} (runs {}); pass --occurrence N (1-{}) or --all", a.page, found.len(), nums.join(", "), found.len())));
                }
            };
            (picked, t.to_string())
        } else {
            let n = a.run.unwrap_or(0);
            let run = n.checked_sub(1).and_then(|i| runs.get(i)).ok_or_else(|| Fail::usage(format!("page {} has {} runs; there's no run {n} (1-based, as runs lists them)", a.page, runs.len())))?;
            (vec![run.index], run.text.clone())
        };
        // From the last run up: an edit adds operators for the text it sets, which would move every
        // run after it; deleting down from the last likewise keeps the remaining indexes stable.
        let mut order = targets.clone();
        order.sort_unstable_by(|a, b| b.cmp(a));
        let delete = a.delete;
        let (text, font, color) = match action {
            Action::Delete => (String::new(), None, None),
            Action::Set(t) => {
                let font = match (&a.font, &a.font_file) {
                    (None, None) => None,
                    _ => Some(crate::cmd::draw::font_from(&a.font, &a.font_file, a.font_index)?),
                };
                let color = match &a.color {
                    Some(c) => {
                        let rgba = crate::cmd::render::parse_color(c)?;
                        if rgba[3] == 0 {
                            return Err(Fail::usage("text colour can't be transparent: leave --color out to keep the run's colour"));
                        }
                        Some([rgba[0] as f64 / 255.0, rgba[1] as f64 / 255.0, rgba[2] as f64 / 255.0])
                    }
                    None => None,
                };
                (t.to_string(), font, color)
            }
            Action::Width(_) => return Err(Fail::usage("--width needs --block")),
        };
        let mut settings = Vec::new();
        for &index in &order {
            let res = if delete {
                doc.apply(Op::DeleteText { page, target: TextTarget::Run(index) }).map_err(Fail::from)?
            } else {
                doc.apply(Op::EditText { page, index, text: text.clone(), font: font.clone(), size: a.size, color }).map_err(Fail::from)?
            };
            let reader_ops::edit::OpResult::Text(s) = res else {
                return Err(Fail::usage("not a text edit"));
            };
            settings.push(s);
        }
        // One run keeps the report it had; --all names every run it set or deleted.
        let details = if a.all {
            let runs: Vec<usize> = order.iter().rev().map(|i| i + 1).collect();
            let all_fallbacks: Vec<_> = settings.iter().flat_map(|s| s.fallbacks.iter().cloned()).collect();
            if delete {
                serde_json::json!({"page": a.page, "runs": runs, "deleted": runs.len(), "from": from, "fallbacks": all_fallbacks})
            } else {
                serde_json::json!({"page": a.page, "runs": runs, "edited": runs.len(), "from": from, "to": text, "fallbacks": all_fallbacks})
            }
        } else if delete {
            serde_json::json!({"page": a.page, "run": order[0] + 1, "deleted": true, "from": from, "fallbacks": settings[0].fallbacks})
        } else {
            serde_json::json!({"page": a.page, "run": order[0] + 1, "from": from, "to": text, "fallbacks": settings[0].fallbacks})
        };
        let warnings: Vec<String> = settings.iter().flat_map(fallback_warnings).collect();
        Ok((SaveOptions::default(), details, warnings))
    })
}

enum TableAction {
    Cell { row: usize, col: usize, text: String },
    AddRow(usize),
    DeleteRow(usize),
    AddCol(usize),
    DeleteCol(usize),
    Delete,
}

fn table_geom_in(g: &reader_export::TableGeom) -> reader_ops::edit::table::TableGeomIn {
    use reader_ops::edit::table::{TableGeomIn, TableKind, TableSpan};
    TableGeomIn {
        rect: g.rect,
        xs: g.xs.clone(),
        ys: g.ys.clone(),
        spans: g.spans.iter().map(|s| TableSpan { row: s.row, col: s.col, rows: s.rows, cols: s.cols }).collect(),
        kind: match g.method {
            reader_export::TableMethod::Lattice => TableKind::Lattice,
            reader_export::TableMethod::Hybrid => TableKind::Hybrid,
            reader_export::TableMethod::Stream => TableKind::Stream,
        },
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("action").required(true).args(["cell", "add_row", "delete_row", "add_col", "delete_col", "delete"])))]
pub struct EditTableArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The table on the page, 1-based among the tables found there.
    #[arg(short, long, default_value_t = 1)]
    pub table: usize,
    /// Set a cell's text: 1-based ROW,COL (requires --text; an empty string clears it).
    #[arg(long, value_name = "ROW,COL", requires = "text")]
    pub cell: Option<String>,
    /// The cell's new text with --cell.
    #[arg(long, requires = "cell", allow_hyphen_values = true)]
    pub text: Option<String>,
    /// Add a row at this 1-based position (rows + 1 appends below the last row).
    #[arg(long, value_name = "AT")]
    pub add_row: Option<usize>,
    /// Delete this 1-based row.
    #[arg(long, value_name = "ROW")]
    pub delete_row: Option<usize>,
    /// Add a column at this 1-based position (cols + 1 appends after the last column).
    #[arg(long, value_name = "AT")]
    pub add_col: Option<usize>,
    /// Delete this 1-based column.
    #[arg(long, value_name = "COL")]
    pub delete_col: Option<usize>,
    /// Delete the whole table.
    #[arg(long)]
    pub delete: bool,
}

pub fn edit_table(a: &EditTableArgs, g: &Global) -> Result<(), Fail> {
    use reader_ops::edit::table::TableChange;
    let action = if let Some(c) = &a.cell {
        let (row, col) = parse_pair_1based(c, "--cell")?;
        let text = a.text.clone().ok_or_else(|| Fail::usage("--cell needs --text TEXT (use --text \"\" to clear the cell)"))?;
        TableAction::Cell { row, col, text }
    } else if let Some(at) = a.add_row {
        TableAction::AddRow(at)
    } else if let Some(row) = a.delete_row {
        TableAction::DeleteRow(row)
    } else if let Some(at) = a.add_col {
        TableAction::AddCol(at)
    } else if let Some(col) = a.delete_col {
        TableAction::DeleteCol(col)
    } else if a.delete {
        TableAction::Delete
    } else {
        return Err(Fail::usage("give one of --cell, --add-row, --delete-row, --add-col, --delete-col or --delete"));
    };
    edit_each("edit-table", &a.files, g, |input, doc| {
        let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
        let core = input.doc()?;
        let cancel = reader_core::CancelToken::new();
        let found = reader_export::page_tables(core, page, &cancel).map_err(Fail::from)?;
        let geom = a.table.checked_sub(1).and_then(|i| found.get(i)).ok_or_else(|| Fail::usage(format!("page {} has {} tables; tables are numbered 1-based, so there's no table {}", a.page, found.len(), a.table)))?;
        let geom = table_geom_in(geom);
        let rows = geom.ys.len().saturating_sub(1);
        let cols = geom.xs.len().saturating_sub(1);
        match &action {
            TableAction::Cell { row, col, .. } => {
                if *row == 0 || *col == 0 || *row > rows || *col > cols {
                    return Err(Fail::usage(format!("page {} table {} has {} rows and {} columns; cells are given 1-based as ROW,COL", a.page, a.table, rows, cols)));
                }
            }
            TableAction::AddRow(at) => {
                if *at == 0 || *at > rows + 1 {
                    return Err(Fail::usage(format!("--add-row takes 1 to {} on page {} table {}: 1 inserts above row 1, {} appends below the last row", rows + 1, a.page, a.table, rows + 1)));
                }
            }
            TableAction::DeleteRow(row) => {
                if *row == 0 || *row > rows {
                    return Err(Fail::usage(format!("--delete-row takes 1 to {} on page {} table {}", rows, a.page, a.table)));
                }
            }
            TableAction::AddCol(at) => {
                if *at == 0 || *at > cols + 1 {
                    return Err(Fail::usage(format!("--add-col takes 1 to {} on page {} table {}: 1 inserts before column 1, {} appends after the last column", cols + 1, a.page, a.table, cols + 1)));
                }
            }
            TableAction::DeleteCol(col) => {
                if *col == 0 || *col > cols {
                    return Err(Fail::usage(format!("--delete-col takes 1 to {} on page {} table {}", cols, a.page, a.table)));
                }
            }
            TableAction::Delete => {}
        }
        let op = match &action {
            TableAction::Cell { row, col, text } => Op::EditCell { page, table: geom, row: row - 1, col: col - 1, text: text.clone() },
            TableAction::AddRow(at) => Op::EditTable { page, table: geom, change: TableChange::AddRow { at: at - 1 } },
            TableAction::DeleteRow(row) => Op::EditTable { page, table: geom, change: TableChange::DeleteRow { row: row - 1 } },
            TableAction::AddCol(at) => Op::EditTable { page, table: geom, change: TableChange::AddColumn { at: at - 1 } },
            TableAction::DeleteCol(col) => Op::EditTable { page, table: geom, change: TableChange::DeleteColumn { col: col - 1 } },
            TableAction::Delete => Op::EditTable { page, table: geom, change: TableChange::DeleteTable },
        };
        let res = doc.apply(op).map_err(Fail::from)?;
        let reader_ops::edit::OpResult::Table { table, setting } = res else {
            return Err(Fail::usage("not a table edit"));
        };
        let (name, extra): (&str, Vec<(&str, serde_json::Value)>) = match &action {
            TableAction::Cell { row, col, text } => ("edit-cell", vec![("row", (*row).into()), ("col", (*col).into()), ("text", text.clone().into())]),
            TableAction::AddRow(at) => ("add-row", vec![("at", (*at).into())]),
            TableAction::DeleteRow(row) => ("delete-row", vec![("row", (*row).into())]),
            TableAction::AddCol(at) => ("add-column", vec![("at", (*at).into())]),
            TableAction::DeleteCol(col) => ("delete-column", vec![("col", (*col).into())]),
            TableAction::Delete => ("delete-table", vec![]),
        };
        let mut details = serde_json::Map::new();
        details.insert("page".into(), a.page.into());
        details.insert("table".into(), a.table.into());
        details.insert("action".into(), name.into());
        for (k, v) in extra {
            details.insert(k.into(), v);
        }
        if let Some(t) = &table {
            details.insert("rows".into(), t.rows.into());
            details.insert("cols".into(), t.cols.into());
        }
        details.insert("fallbacks".into(), serde_json::to_value(&setting.fallbacks).unwrap_or(serde_json::Value::Null));
        let details = serde_json::Value::Object(details);
        Ok((SaveOptions::default(), details, fallback_warnings(&setting)))
    })
}
