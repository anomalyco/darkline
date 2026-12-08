//! Editing the outline: `outline get` prints it as JSON for `outline set` to write back (changed
//! by hand or by a script), `outline generate` makes one from the headings. All three go
//! through reader-ops' outline (`Op::SetOutline`), as the app's sidebar does.

use super::edit::{EditFiles, edit_each, open};
use crate::Global;
use crate::input::Docs;
use crate::out::{Fail, line, note, print_json, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_core::outline::GenerateFrom;
use reader_core::CancelToken;
use reader_ops::edit::outline::{self, Entry, Target, View};
use reader_ops::edit::{EditDoc, Op, SaveOptions};
use reader_ops::pdf::Obj;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Subcommand, Debug)]
pub enum OutlineAction {
    /// The outline as JSON (`reader.bookmarks/1`), the form `outline set` takes.
    Get(GetArgs),
    /// Replace the outline with a JSON tree (`reader.bookmarks/1` or its `entries`): an entry with
    /// `page` goes there (`top`, `left`, `zoom` optional), one with `uri` opens it, and one
    /// with the `id` `get` printed keeps that entry's own target and style when unchanged.
    Set(SetArgs),
    /// Make an outline from the contents pages' links, or from the document's headings (its
    /// tagged structure, else lines set larger or bolder than the text, numbered like "2.1").
    /// Without -o or --in-place it prints the tree for review (`reader.bookmarks/1`, ready for
    /// `outline set`).
    Generate(GenerateArgs),
}

#[derive(Args, Debug)]
pub struct GetArgs {
    #[command(flatten)]
    pub docs: Docs,
}

#[derive(Args, Debug)]
pub struct SetArgs {
    /// The tree: a JSON file, or `-` for stdin.
    #[arg(long, value_name = "JSON")]
    pub from: String,
    #[command(flatten)]
    pub files: EditFiles,
}

#[derive(Args, Debug)]
pub struct GenerateArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Replace an outline the document already has (else that is refused).
    #[arg(long)]
    pub replace: bool,
    /// `toc`: the contents pages' links; `headings`: the headings; `auto`: the contents pages
    /// when they're clearly there, else the headings.
    #[arg(long, value_enum, default_value = "auto")]
    pub from: From,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum From {
    Auto,
    Toc,
    Headings,
}

impl From {
    fn core(self) -> GenerateFrom {
        match self {
            From::Auto => GenerateFrom::Auto,
            From::Toc => GenerateFrom::Toc,
            From::Headings => GenerateFrom::Headings,
        }
    }
}

/// One entry. Pages are 1-based; `top` and `left` are page-space points from the displayed
/// top-left.
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug, Default)]
pub struct Bookmark {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// A named destination (`/Dest (name)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dest: Option<String>,
    /// What it does when it isn't a page or a link (`Named`, `Launch`, `GoToR`...), kept from the
    /// entry `id` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    /// Shown with its children open.
    #[serde(default)]
    pub open: bool,
    /// `/F` bit 2: set in bold.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    /// `/F` bit 1: set in italics.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// `/C`: `#rrggbb`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The entry's object in the file (`set` keeps its target and style by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Bookmark>,
}

/// `reader.bookmarks/1`
#[derive(Serialize, JsonSchema)]
pub struct BookmarksDoc {
    schema: String,
    file: String,
    count: usize,
    /// For a generated outline: `toc` (the contents pages' links), `tagged` (the structure's
    /// headings) or `text` (lines that look like headings).
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    entries: Vec<Bookmark>,
}

fn hex(c: [f64; 3]) -> String {
    let v = c.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    format!("#{:02x}{:02x}{:02x}", v[0], v[1], v[2])
}

fn color_of(s: &str) -> Result<[f64; 3], Fail> {
    let named = match s.to_ascii_lowercase().as_str() {
        "black" => Some([0.0, 0.0, 0.0]),
        "white" => Some([1.0, 1.0, 1.0]),
        "gray" | "grey" => Some([0.5, 0.5, 0.5]),
        "red" => Some([1.0, 0.0, 0.0]),
        "green" => Some([0.0, 0.6, 0.0]),
        "blue" => Some([0.0, 0.0, 1.0]),
        _ => None,
    };
    if let Some(c) = named {
        return Ok(c);
    }
    if let Some(h) = s.strip_prefix('#')
        && h.len() == 6
    {
        let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).map(|v| v as f64 / 255.0).map_err(|_| Fail::usage(format!("--color `{s}` is not #rrggbb")));
        return Ok([c(0)?, c(2)?, c(4)?]);
    }
    Err(Fail::usage(format!("`{s}` is not #rrggbb or a colour name")))
}

fn bookmark(e: &Entry) -> Bookmark {
    let mut b = Bookmark { title: e.title.clone(), open: e.open, bold: e.bold(), italic: e.italic(), color: e.color().map(hex), id: e.id.filter(|r| r.src == 0 && !r.is_new()).map(|r| r.num), children: e.children.iter().map(bookmark).collect(), ..Default::default() };
    match &e.target {
        Target::None => {}
        Target::Page(v) => {
            (b.page, b.top, b.left, b.zoom) = (Some(v.page + 1), v.top, v.left, v.zoom);
        }
        Target::Uri(u) => b.uri = Some(u.clone()),
        Target::Named(n) => b.dest = Some(n.clone()),
        Target::Kept { key, value, page, top } => {
            (b.page, b.top) = (page.map(|p| p + 1), *top);
            if page.is_none() {
                let kind = match value {
                    Obj::Dict(a) if key == b"A" => a.name(b"S").map(|s| String::from_utf8_lossy(s).into_owned()),
                    _ => None,
                };
                b.action = Some(kind.unwrap_or_else(|| "GoTo".into()));
            }
        }
    }
    b
}

fn doc_of(name: &str, entries: &[Entry], source: Option<String>) -> BookmarksDoc {
    BookmarksDoc { schema: schema("bookmarks"), file: name.to_string(), count: outline::flatten(entries).len(), source, entries: entries.iter().map(bookmark).collect() }
}

/// An entry from JSON: the original's target and style where `id` names one and the target is
/// the same.
fn entry(b: &Bookmark, orig: &HashMap<u32, &Entry>, pages: usize) -> Result<Entry, Fail> {
    let was = b.id.and_then(|id| orig.get(&id).copied());
    let target = if let Some(p) = b.page {
        if p == 0 || p > pages {
            return Err(Fail::usage(format!("\"{}\": page {p} is not in the document (1-{pages})", b.title)));
        }
        let same = |t: &Target| t.page() == Some(p - 1) && match (t.top(), b.top) {
            (Some(a), Some(c)) => (a - c).abs() < 0.5,
            (a, c) => a.is_none() && c.is_none(),
        } && b.left.is_none() && b.zoom.is_none();
        match was.map(|w| &w.target) {
            Some(t @ Target::Kept { .. }) if same(t) => t.clone(),
            _ => Target::Page(View { page: p - 1, left: b.left, top: b.top, zoom: b.zoom }),
        }
    } else if let Some(u) = &b.uri {
        Target::Uri(u.clone())
    } else if let Some(n) = &b.dest {
        Target::Named(n.clone())
    } else {
        match was.map(|w| &w.target) {
            Some(t @ Target::Kept { page: None, .. }) => t.clone(),
            _ => Target::None,
        }
    };
    let children = b.children.iter().map(|c| entry(c, orig, pages)).collect::<Result<_, _>>()?;
    let mut e = Entry { title: b.title.clone(), target, open: b.open, children, style: was.map(|w| w.style.clone()).unwrap_or_default(), id: None };
    let color = b.color.as_deref().map(color_of).transpose()?;
    e.set_style(Some(b.bold), Some(b.italic), color);
    Ok(e)
}

fn read_tree(from: &str) -> Result<Vec<Bookmark>, Fail> {
    crate::confine::read(from)?;
    let text = if from == "-" {
        std::io::read_to_string(std::io::stdin()).map_err(|e| Fail::usage(format!("reading stdin: {e}")))?
    } else {
        std::fs::read_to_string(from).map_err(|e| Fail::usage(format!("{from}: {e}")))?
    };
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| Fail::usage(format!("{from}: not JSON: {e}")))?;
    let entries = if v.is_array() { v } else { v.get("entries").cloned().ok_or_else(|| Fail::usage(format!("{from}: no \"entries\" (give reader.bookmarks/1 or an array of entries)")))? };
    serde_json::from_value(entries).map_err(|e| Fail::usage(format!("{from}: {e}")))
}

pub fn run(a: &OutlineAction, g: &Global) -> Result<(), Fail> {
    match a {
        OutlineAction::Get(a) => a.docs.each(true, |input| {
            let d = open(input, a.docs.password.get()?)?;
            print_json(&doc_of(&input.name, &outline::read(&d), None))
        }),
        OutlineAction::Set(a) => {
            let tree = read_tree(&a.from)?;
            edit_each("outline set", &a.files, g, |_, d| {
                let items = from_json(d, &tree)?;
                d.apply(Op::SetOutline { items }).map_err(Fail::from)?;
                Ok((SaveOptions::default(), serde_json::json!({ "count": outline::flatten(&outline::read(d)).len() }), vec![]))
            })
        }
        OutlineAction::Generate(a) => {
            let w = &a.files.write;
            if w.output.is_none() && !w.in_place && !w.dry_run {
                return crate::input::each_file(&a.files.files, a.files.password.get()?, g.json, |input| {
                    let made = input.doc()?.generate_outline(a.from.core(), &CancelToken::new()).map_err(Fail::from)?;
                    let entries = outline::from_items(&made.items);
                    let doc = doc_of(&input.name, &entries, Some(source_name(made.source)));
                    if g.json {
                        return print_json(&doc);
                    }
                    if entries.is_empty() {
                        note(format!("{}: {}", input.name, nothing_found(a.from)));
                    }
                    for (depth, e) in outline::flatten(&entries) {
                        let page = e.target.page().map(|p| format!("  p.{}", p + 1)).unwrap_or_default();
                        line(format!("{}{}{page}", "  ".repeat(depth), e.title))?;
                    }
                    Ok(())
                });
            }
            edit_each("outline generate", &a.files, g, |input, d| {
                if !a.replace && !outline::read(d).is_empty() {
                    return Err(Fail::usage("the document has an outline: --replace replaces it"));
                }
                let made = input.doc()?.generate_outline(a.from.core(), &CancelToken::new()).map_err(Fail::from)?;
                if made.items.is_empty() {
                    return Err(Fail::from(reader_core::Error::new(reader_core::ErrorKind::Unsupported, nothing_found(a.from))));
                }
                let items = outline::from_items(&made.items);
                let n = outline::flatten(&items).len();
                d.apply(Op::SetOutline { items }).map_err(Fail::from)?;
                Ok((SaveOptions::default(), serde_json::json!({ "count": n, "source": source_name(made.source) }), vec![]))
            })
        }
    }
}

fn nothing_found(from: From) -> &'static str {
    match from {
        From::Toc => "found no contents pages with links to make an outline from",
        _ => "found no headings to make an outline from",
    }
}

fn source_name(s: reader_core::outline::OutlineSource) -> String {
    match s {
        reader_core::outline::OutlineSource::Tagged => "tagged".into(),
        reader_core::outline::OutlineSource::Text => "text".into(),
        reader_core::outline::OutlineSource::Toc => "toc".into(),
    }
}

fn from_json(d: &EditDoc, tree: &[Bookmark]) -> Result<Vec<Entry>, Fail> {
    let current = outline::read(d);
    let orig: HashMap<u32, &Entry> = outline::flatten(&current).into_iter().filter_map(|(_, e)| Some((e.id?.num, e))).collect();
    tree.iter().map(|b| entry(b, &orig, d.page_count())).collect()
}