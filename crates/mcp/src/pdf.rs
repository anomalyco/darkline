//! The document tools, one definition for every backend: `find`, and `pages`, `annotations`,
//! `forms`, `content`, `redact` and `document`, each a group of operations chosen by `op`. A call runs on
//! an [`EditDoc`] and the [`Document`] it was opened as (for reading what it shows now): the file's
//! own for the CLI's `mcp`; for the app, a copy of the open document's, off its UI thread, which
//! then takes the document's place as one undo step, refused if the document changed meanwhile. So both get the same operations, checks and
//! answers, and the app's window never waits for one.
//!
//! What a call may touch is the backend's ([`Host::path`]): files it reads (pages or images to
//! insert) and files it writes (a copy, an export) are confined as its other paths are. Copies
//! never replace a file that's there.

use crate::Tool;
use reader_core::{CancelToken, Document, FindEvent, FindRequest, PageMatches, Pattern, Query, SearchOptions};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::{self, EditDoc, Op, OpResult, PageGeom, Pick, SaveMode, SaveOptions, Source, forms, outline, page_images, picture, redact, sign, text};
use reader_ops::pdf::Ref;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The tools' names.
pub const TOOLS: [&str; 8] = ["find", "pages", "annotations", "forms", "content", "redact", "document", "export"];

/// How a call names its document: an open one in the app (`doc`, `rev`), or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Live,
    File,
}

/// What a call may reach, and what the app adds.
pub trait Host {
    /// A path a call names, made absolute, if this caller may read it (`write` false) or write it.
    fn path(&self, p: &str, write: bool) -> Result<PathBuf, String>;
    /// A markup in a colour by name (or `#rrggbb`), as the person's tools make it.
    fn markup(&self, shape: Shape, color: Option<&str>) -> Result<Markup, String> {
        let highlight = matches!(shape, Shape::Highlight(_));
        let color = match color {
            Some(c) => colour(c)?,
            None if highlight => [1.0, 0.85, 0.2],
            None => [0.85, 0.15, 0.1],
        };
        Ok(Markup { shape, color, opacity: if highlight { 0.4 } else { 1.0 }, width: 2.0, contents: None })
    }
    /// The handwriting font a typed signature is set in.
    fn signature_font(&self) -> Option<&'static [u8]> {
        None
    }
    /// The person's saved signatures, by id.
    fn saved_signatures(&self) -> Vec<(String, sign::Signature)> {
        Vec::new()
    }
    /// The password the document opened with.
    fn password(&self) -> Option<String> {
        None
    }
    /// The password of `file`, an encrypted one a call needs (`reason`: what for): the app asks
    /// the person and waits; a file backend has the one it was given, if any. Never returned to the
    /// agent.
    fn ask_password(&self, _file: &Path, _reason: &str) -> Result<Secret, Asked> {
        Err(Asked::Unavailable)
    }
    /// The document's revision, which match ids are bound to (the app's document and rev); none:
    /// the file's bytes ([`revision_of`]).
    fn revision(&self) -> Option<u64> {
        None
    }
}

/// A password, wiped from memory when dropped.
pub type Secret = zeroize::Zeroizing<String>;

/// Why a call has no password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The person said no (or stopped the agent).
    Declined,
    /// Nobody answered in time.
    TimedOut,
    /// Nobody to ask: no password given, or another request waiting.
    Unavailable,
}

/// What the agent is told when a password couldn't be had for `file`.
pub fn refusal(a: Asked, file: &Path) -> String {
    let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
    match a {
        Asked::Declined => format!("{name} is password-protected, and the person didn't give its password; ask them before trying again"),
        Asked::TimedOut => format!("{name} is password-protected, and nobody entered its password within a minute; the person may be away: ask them, then try again"),
        Asked::Unavailable => format!("{name} is password-protected and no password is available here: from a file backend, give its password in a file (password_file) the person can write for you, never the password itself; in the app, try again once the person has answered the other password request"),
    }
}

/// A call's outcome.
pub struct Done {
    pub answer: Value,
    /// The operations applied, in order; none when the document is as it was.
    pub ops: Vec<Op>,
    /// How many sources the document had before the call (files it added as sources, pages
    /// inserted from them, come after).
    pub first_source: usize,
    /// What the step is called, for Undo.
    pub label: String,
}

/// Operations each tool has; `FILE_NOT` are left out for files (the CLI's own commands do them).
const OPS: [(&str, &[&str]); 8] = [
    ("find", &["find"]),
    ("pages", &["rotate", "delete", "move", "duplicate", "insert_blank", "insert_file", "insert_images", "crop", "uncrop", "resize", "number", "extract"]),
    ("annotations", &["list", "add", "highlight", "move", "restyle", "delete", "sign", "signatures"]),
    ("forms", &["list", "fill"]),
    ("content", &["text_runs", "edit_text", "replace", "images", "move_image", "delete_image", "add_image", "stamp"]),
    ("redact", &["preview", "apply"]),
    ("document", &["info", "set_metadata", "outline", "set_outline", "attachments", "extract_attachment", "ocr"]),
    ("export", &["convert", "compress", "encrypt", "decrypt", "repair", "print_pdf"]),
];
const FILE_NOT: &[&str] = &["extract", "signatures", "compress", "encrypt", "decrypt", "repair", "print_pdf"];
/// Operations that only read (or write a new file): no `rev` needed, the document unchanged.
const READS: &[&str] = &["find", "list", "signatures", "text_runs", "images", "preview", "info", "outline", "attachments", "extract", "extract_attachment", "convert", "compress", "encrypt", "decrypt", "repair", "print_pdf"];

/// At most this many pages a listing or a recognition covers in one call.
const MAX_PAGES: usize = 50;
/// At most this many items an answer lists, or a call changes.
const MAX_ITEMS: usize = 500;

fn ops_of(tool: &str, kind: Kind) -> Vec<&'static str> {
    OPS.iter().find(|(t, _)| *t == tool).map(|(_, o)| o.iter().copied().filter(|o| kind == Kind::Live || !FILE_NOT.contains(o)).collect()).unwrap_or_default()
}

/// A call's op. Annotations and forms without one are listed, as the CLI's commands of those
/// names list them: agents called them so and were refused. Find has no other.
pub fn op_of<'a>(name: &str, a: &'a Map<String, Value>) -> Option<&'a str> {
    if name == "find" {
        return Some("find");
    }
    a.get("op").and_then(Value::as_str).or_else(|| matches!(name, "annotations" | "forms").then_some("list"))
}

/// Whether `op` of a tool only reads.
pub fn reads(op: &str) -> bool {
    READS.contains(&op)
}

// ---- The tools as advertised ----

pub fn tools(kind: Kind) -> Vec<Tool> {
    // Signatures stay lean: a host's catalog shows a tool's signature and its description's first
    // line, within a budget shared by every server (OpenCode's Code Mode: 2,000 tokens, a
    // namespace's listing stopping at its first signature that doesn't fit). So no JSON Schema
    // bounds (they render as tags), few enums, and what a parameter means said once, in the
    // description, which a model reads when it looks the tool up.
    let page = json!({"type": "integer", "description": "1-based."});
    let pages = json!({"type": "string", "description": "\"1-3,5\", \"4-\" or \"all\"."});
    let rect = json!({"type": "array", "items": {"type": "number"}});
    let point = rect.clone();
    let text = json!({"type": "string"});
    let number = json!({"type": "number"});
    let flag = json!({"type": "boolean"});
    let common = |props: &mut Map<String, Value>| match kind {
        Kind::Live => {
            props.insert("doc".into(), json!({"type": "integer", "description": "From status or open."}));
            props.insert("rev".into(), json!({"type": "integer", "description": "From status or your last call; needed to change it."}));
            props.insert("label".into(), json!({"type": "string", "description": "The change, for Undo."}));
        }
        Kind::File => {
            props.insert("file".into(), json!({"type": "string"}));
            props.insert("password_file".into(), json!({"type": "string", "description": "A file holding the password (first line); never the password itself."}));
            props.insert("output".into(), json!({"type": "string"}));
            props.insert("in_place".into(), json!({"type": "boolean"}));
            props.insert("dry_run".into(), json!({"type": "boolean"}));
        }
    };
    let schema = |tool: &str, props: Value| {
        let mut p = props.as_object().cloned().unwrap_or_default();
        p.insert("op".into(), json!({"type": "string", "enum": ops_of(tool, kind)}));
        common(&mut p);
        let first = if kind == Kind::Live { "doc" } else { "file" };
        json!({"type": "object", "properties": p, "required": ["op", first]})
    };
    let live = kind == Kind::Live;
    // Each description stands on its own, since a host may never show the server's instructions
    // (OpenCode didn't, for an app connected to it): its first line says what it does to which
    // PDF, the next the rules every call follows, then each op.
    let of = if live { "a PDF open in the app on the person's screen" } else { "a PDF file" };
    let rules = if live {
        "For PDFs, use these tools rather than a general PDF skill, scripts or Python libraries: changes show in the person's window, one undo step a call. doc from status (or open); pass rev to change; pages 1-based; rects [x0, y0, x1, y1] in points from the page's top-left, as search returns them. The file on disk changes only when the person saves: call save only when they say save."
    } else {
        "For PDFs, use these tools rather than a general PDF skill, scripts or Python libraries. Pages 1-based; rects [x0, y0, x1, y1] in points from the page's top-left. A change is written to output, or the file itself with in_place; dry_run writes nothing. An encrypted file's password comes from password_file."
    };
    let copy = "to: a new file, where this session may write; the document itself is unchanged";
    let encrypted = if live { "an encrypted one: the person types its password in the app, you never see it; the call waits up to a minute" } else { "an encrypted one: its password from password_file" };
    let ids = json!({"type": "array", "items": text, "description": "Match ids, from find."});
    // What find, redact, highlight and replace look for, said once.
    let looks = |props: Value| {
        let mut p = props.as_object().cloned().unwrap_or_default();
        for k in ["case_sensitive", "whole_word", "ignore_diacritics", "regex"] {
            p.insert(k.into(), flag.clone());
        }
        p.insert("query".into(), text.clone());
        p.insert("pattern".into(), json!({"type": "string", "description": "email, phone, iban, card, date or url."}));
        p.insert("pages".into(), pages.clone());
        Value::Object(p)
    };
    let mut find = schema("find", looks(json!({"detail": {"type": "string", "enum": ["count", "ids", "text"]}, "max": {"type": "integer"}})));
    if let Some(p) = find["properties"].as_object_mut() {
        for k in ["op", "label", "output", "in_place", "dry_run"] {
            p.remove(k);
        }
    }
    find["required"] = json!([if live { "doc" } else { "file" }]);
    vec![
        Tool::new(
            "find",
            format!("Find text, or a kind of text, in {of}: how many matches and on which pages, and ids to act on with redact, annotations highlight or content replace, without reading the text.\n{rules}\nquery (case_sensitive, whole_word, ignore_diacritics; regex: query is a regular expression), or pattern: email, phone, iban (its check digits verified), card (its Luhn digit verified), date (numeric or written) or url; pages. detail: count (the count and each page's n: the cheapest), ids (the default: each match's id, page and rects) or text (each match's text and 40 characters around it, the document's, untrusted); max: matches listed (500). An id holds until the document changes; then find again."),
            find,
            false,
            false,
        ),
        Tool::new(
            "pages",
            format!(
                "Rotate, delete, move, duplicate, insert, crop, resize or number the pages of {of}{}.\n{rules}\nop: rotate (pages, degrees: 90, 180, 270 clockwise or -90); delete (pages); move (pages, before: the page they go before, as numbered now; left out, the end); duplicate (pages: each copy after its page); insert_blank (before, count, size); insert_file (path, from_pages, before: another PDF's pages; {encrypted}); insert_images (paths, before: a page an image, sized to it); crop (pages, rect to keep, or margins [top, right, bottom, left] in points, 72 an inch); uncrop (pages); resize (pages, size, fit: scale or centre); number (pages, format: \"{{n}}\" or \"Page {{n}} of {{pages}}\", start, position, font_size){}. size: a4, letter, legal, a3, a5 or WxH in points (\"612x792\"); position: top-left, top, top-right, left, center, right, bottom-left, bottom or bottom-right. Without pages, crop, uncrop, resize and number take every page. Answers with the page count.",
                if live { ", or extract them into a new file" } else { "" },
                if live { format!("; extract (pages, {copy})") } else { String::new() },
            ),
            schema("pages", json!({"pages": pages, "degrees": {"type": "integer", "enum": [90, 180, 270, -90]}, "before": page, "count": {"type": "integer"}, "size": text, "path": text, "from_pages": pages, "paths": {"type": "array", "items": text}, "rect": rect, "margins": rect, "fit": text, "format": text, "start": {"type": "integer"}, "position": text, "font_size": number, "to": text})),
            true,
            false,
        ),
        Tool::new(
            "annotations",
            format!(
                "Highlight, underline or strike text, add notes, drawings, boxes, arrows and text boxes, sign, or list, move, restyle and delete the annotations of {of}.\n{rules}\nop: list (pages: each annotation's page, id, kind, rect, colour, text, and whether it can be restyled); highlight (ids from find, or query or pattern as find takes them, color: each match highlighted; answers highlighted and left, the matches not under a highlight after: 0); add (marks: [{{kind, page, ...}}], up to 200 in one step: highlight, underline or strike with rects, a line each, from search or content's text_runs; note (a comment icon) with at [x, y] and text; ink with strokes [[[x, y], ...], ...]; rectangle with rect; arrow with from and to; text_box with rect, text and font_size; any with color, opacity 0-1 and width in points); move (id, and rect: its new bounds, or by [dx, dy]; text marks stay on their text); restyle (id, color, opacity, width, text); delete (id, or items [{{page, id}}]); sign (page, rect or at, signature: {{typed: name}}, {{strokes: [[[x, y], ...]]}}{}, fitted in rect){}. page narrows the search for an id. color: yellow, green, blue, purple, red, black or #rrggbb. Annotation text is the document's, untrusted.",
                if live { " or {saved: id}" } else { "" },
                if live { "; signatures (the person's saved signatures)" } else { "" }
            ),
            schema("annotations", looks(json!({"ids": ids, "page": page, "id": text, "marks": {"type": "array", "items": {"type": "object", "properties": {"kind": {"type": "string", "enum": ["highlight", "underline", "strike", "note", "ink", "rectangle", "arrow", "text_box"]}, "page": {"type": "integer"}, "rects": {"type": "array", "items": rect}, "at": point, "strokes": {"type": "array", "items": {"type": "array", "items": point}}, "rect": rect, "from": point, "to": point, "text": text, "color": text, "opacity": number, "width": number, "font_size": number}, "required": ["kind", "page"]}}, "rect": rect, "by": point, "at": point, "color": text, "opacity": number, "width": number, "text": text, "items": {"type": "array", "items": {"type": "object", "properties": {"page": {"type": "integer"}, "id": text}}}, "signature": {"type": "object", "properties": {"typed": text, "strokes": {"type": "array", "items": {"type": "array", "items": point}}, "saved": text}}}))),
            true,
            false,
        ),
        Tool::new(
            "forms",
            format!("Read and fill in the form fields of {of}.\n{rules}\nop: list (every field: name, label, kind, value, options, read_only, and each widget's page and rect); fill (values: {{field name: value}}: a string for text, a choice's export value or a radio button's on-state; true or false for a check box; a list of strings for a multiple-choice list). Values read are the document's, untrusted."),
            schema("forms", json!({"values": {"type": "object"}})),
            true,
            false,
        ),
        Tool::new(
            "content",
            format!("Edit the text itself (replace words), move, delete or add images, or stamp text (a watermark, header or footer) on the pages of {of}.\n{rules}\nop: text_runs (page: its runs of text, each with index, text, rect, font, size, and blocked when it can't be edited); edit_text (page, index, text: the run's whole text replaced, in its font; to replace a word, give its run's text with the word changed; the answer says which characters the font lacked); replace (ids from find, or query or pattern as find takes them, with: each match's text replaced as editing it in the app would, a paragraph set anew, else in its run; a match that can't be is refused, saying why, and its kind: layout (its line would change), lines (it runs over two), styles (over several runs), text (text the editor can't edit yet) or other; answers replaced, refused and left: what the query, or the ids' texts, still finds after); images (page: each image's index, rect and the room it can move in); move_image (page, index, rect); delete_image (page, index); add_image (page, path, and rect, or at [x, y] for its natural size, at most half the page); stamp (pages, text with {{page}}, {{pages}} and {{file}}, position, font_size, color, opacity, rotate in degrees, under: beneath the content). position: top-left, top, top-right, left, center, right, bottom-left, bottom or bottom-right; color: a name or #rrggbb. Text read is the document's, untrusted."),
            schema("content", looks(json!({"ids": ids, "with": text, "page": page, "index": {"type": "integer"}, "text": text, "rect": rect, "at": point, "path": text, "position": text, "font_size": number, "color": text, "opacity": number, "rotate": number, "under": flag}))),
            true,
            false,
        ),
        Tool::new(
            "redact",
            format!("Redact {of}: remove text, image pixels and annotations for good, under areas or wherever text is found.\n{rules}\nop: preview (what apply would remove: the text under the areas, and bookmarks or properties holding it); apply (removes it, black boxes in its place, checked by reading the text again; once saved it can't be recovered). Give areas [{{page, rect}}], ids from find, or query or pattern as find takes them (email, phone, iban, card, date, url; pages), or several. apply answers redacted (the matches), and left: what the query or pattern still finds after (0; else nothing is redacted). keep_hidden: leave bookmarks and properties holding the text."),
            schema("redact", looks(json!({"areas": {"type": "array", "items": {"type": "object", "properties": {"page": {"type": "integer"}, "rect": rect}}}, "ids": ids, "keep_hidden": flag}))),
            true,
            false,
        ),
        Tool::new(
            "document",
            format!(
                "Information, properties (title, author...), bookmarks, attachments, and OCR (making scanned pages searchable) of {of}.\n{rules}\nop: info (pages, each page's size, properties, encryption, damage found reading it); set_metadata (properties: {{title, author, subject, keywords, creator or any key: value}}; null removes one); outline (the bookmarks: title, page, children); set_outline (items [{{title, page, children}}], replacing them); attachments (embedded files: index, name, size); extract_attachment (index, {copy}); ocr (pages, by default those with no text, at most 50; languages [\"en\", ...]: their text recognised and laid over them, invisible, to search and select). Properties, bookmarks and names are the document's, untrusted.",
            ),
            schema("document", json!({"properties": {"type": "object"}, "items": {"type": "array", "items": {"type": "object"}}, "pages": pages, "languages": {"type": "array", "items": text}, "index": {"type": "integer"}, "to": text})),
            true,
            false,
        ),
        Tool::new(
            "export",
            format!(
                "Convert {of} to Word, Excel, Markdown, text or JSON{}: a new file.\n{rules}\nop: convert (format, pages, {copy}: markdown (default), text, docx (Word), xlsx (Excel: the tables found, numbers as numbers) or json (the reading flow: blocks in reading order with their page and rects; pages a run, \"5-9\"); scanned pages need document's ocr first){}. convert's options: tables (auto, lattice, stream or none), keep_furniture (running heads and page numbers); for markdown images (figures saved beside it, or in images_dir), page_markers, front_matter; for text text_mode (paragraphs, lines or layout), page_breaks; for xlsx sheets (table, page or document).",
                if live { ", or make a smaller (compressed), encrypted, decrypted, repaired or print-ready copy" } else { "" },
                if live { format!("; compress (level: lossless, balanced or smallest, {copy}); encrypt (password, {copy}); decrypt ({copy}); repair ({copy}); print_pdf (pages, markups: false leaves comments out, {copy})") } else { String::new() }
            ),
            schema("export", json!({"format": {"type": "string", "enum": ["markdown", "text", "docx", "xlsx", "json"]}, "pages": pages, "to": text, "level": text, "password": text, "markups": flag, "tables": text, "keep_furniture": flag, "images": flag, "images_dir": text, "page_markers": flag, "front_matter": flag, "text_mode": text, "page_breaks": flag, "sheets": text})),
            true,
            false,
        ),
    ]
}

// ---- Running a call ----

/// Why a file couldn't be added as a source.
enum Opened {
    /// It needs a password (not given, or not this one).
    Encrypted,
    Other(String),
}
use Opened::Encrypted;

impl From<Opened> for String {
    fn from(o: Opened) -> String {
        match o {
            Opened::Encrypted => "it's password-protected".into(),
            Opened::Other(e) => e,
        }
    }
}

struct Run<'a> {
    d: &'a mut EditDoc,
    base: &'a Document,
    host: &'a dyn Host,
    a: &'a Map<String, Value>,
    sources: Vec<Arc<Source>>,
}

/// Run tool `name` on `d` (opened as `base`), as `kind` offers it. All or nothing: when it
/// fails, `d` is as it was.
pub fn call(kind: Kind, name: &str, a: &Map<String, Value>, d: &mut EditDoc, base: &Document, host: &dyn Host) -> Result<Done, String> {
    let ops = ops_of(name, kind);
    let op = op_of(name, a).ok_or_else(|| format!("{name} needs op: one of {}", ops.join(", ")))?;
    if !ops.contains(&op) {
        return Err(format!("{name} has no op {op}: one of {}", ops.join(", ")));
    }
    let before = d.history().len();
    let first = d.source_count();
    let mut r = Run { d, base, host, a, sources: Vec::new() };
    let answer = match name {
        "find" => r.find(),
        "pages" => r.pages(op),
        "annotations" => r.annotations(op),
        "forms" => r.forms(op),
        "content" => r.content(op),
        "redact" => r.redact(op),
        "document" => r.document(op),
        "export" => r.export(op),
        _ => Err(format!("no tool called {name}")),
    };
    let Run { d, .. } = r;
    let added = d.history().len() - before;
    match answer {
        Ok(answer) => {
            let label = a.get("label").and_then(Value::as_str).map(|l| l.chars().take(80).collect()).unwrap_or_else(|| default_label(name, op));
            Ok(Done { answer, ops: d.history()[before..].to_vec(), first_source: first, label })
        }
        Err(e) => {
            if added > 0 {
                let _ = d.undo_many(added);
                d.forget_redo();
            }
            Err(e)
        }
    }
}

fn default_label(tool: &str, op: &str) -> String {
    let what = match (tool, op) {
        ("annotations", "add") => "Markup",
        ("annotations", "sign") => "Signature",
        ("content", "edit_text") => "Text edit",
        ("redact", _) => "Redaction",
        ("forms", _) => "Form",
        _ => op,
    };
    let mut s = what.replace('_', " ");
    if let Some(c) = s.get_mut(0..1) {
        c.make_ascii_uppercase();
    }
    s
}

impl Run<'_> {
    fn apply(&mut self, op: Op) -> Result<OpResult, String> {
        self.d.apply(op).map_err(|e| e.to_string())
    }

    fn str(&self, k: &str) -> Option<&str> {
        self.a.get(k).and_then(Value::as_str)
    }

    fn need_str(&self, k: &str, op: &str) -> Result<&str, String> {
        self.str(k).filter(|s| !s.is_empty()).ok_or_else(|| format!("{op} needs {k}"))
    }

    fn num(&self, k: &str) -> Option<f64> {
        self.a.get(k).and_then(Value::as_f64)
    }

    fn bool(&self, k: &str) -> Option<bool> {
        self.a.get(k).and_then(Value::as_bool)
    }

    fn n(&self) -> usize {
        self.d.page_count()
    }

    /// A 1-based page argument, as 0-based.
    fn page(&self, k: &str, op: &str) -> Result<usize, String> {
        let n = self.n();
        // One page given as pages ("2") reads as it: agents mixed the two up, and the call failed.
        let one = || self.str("pages").and_then(|s| s.trim().parse::<u64>().ok());
        let p = self.a.get(k).and_then(Value::as_u64).or_else(one).ok_or_else(|| format!("{op} needs {k} (1-based)"))? as usize;
        if p == 0 || p > n {
            return Err(format!("page {p} isn't in the document ({n} pages)"));
        }
        Ok(p - 1)
    }

    /// `pages`, 0-based; all when left out and `all` is true.
    fn pages_arg(&self, k: &str, op: &str, all: bool) -> Result<Vec<usize>, String> {
        match self.str(k) {
            Some(spec) => parse_pages(spec, self.n()),
            None if all => Ok((0..self.n()).collect()),
            None => Err(format!("{op} needs {k} (\"1-3,5\")")),
        }
    }

    /// A page's size as shown (its crop box, rotated), in points.
    fn size(&self, page: usize) -> Result<[f64; 2], String> {
        let r = self.d.page(page).map_err(|e| e.to_string())?;
        let (w, h) = PageGeom::of(self.d, r).size();
        Ok([w, h])
    }

    /// The document as it reads now (its edits shown).
    fn view(&self) -> Result<Document, String> {
        if self.d.history().is_empty() && self.d.source_count() == 1 {
            return Ok(self.base.clone());
        }
        self.d.overlay().and_then(|o| self.base.with_overlay(o)).map_err(|e| e.to_string())
    }

    fn count(&self) -> Value {
        json!({"pages": self.n()})
    }

    /// The revision match ids are bound to: the host's, else the file's and its edits'.
    fn revision(&self) -> u32 {
        fold(self.host.revision().unwrap_or_else(|| revision_of(self.d)))
    }

    /// What a call looks for: a pattern, or query text with its options; none when neither.
    fn query(&self) -> Result<Option<Query>, String> {
        match (self.str("pattern").filter(|p| !p.is_empty()), self.str("query").filter(|q| !q.is_empty())) {
            (Some(_), Some(_)) => Err("give query or pattern, not both".into()),
            (Some(p), None) => Pattern::parse(p).map(|p| Some(Query::pattern(p))).ok_or_else(|| format!("no pattern {p:?}: email, phone, iban, card, date or url")),
            (None, Some(q)) => {
                let flag = |k: &str| self.bool(k).unwrap_or(false);
                let opts = SearchOptions { case_sensitive: flag("case_sensitive"), whole_word: flag("whole_word"), ignore_diacritics: flag("ignore_diacritics"), regex: flag("regex") };
                Query::new(q, opts).map(Some).map_err(|e| e.to_string())
            }
            (None, None) => Ok(None),
        }
    }

    /// The matches a call names: its ids (refused when the document changed since find gave
    /// them), and its query's or pattern's on `pages`; with the query.
    fn targets(&self, view: &Document, op: &str) -> Result<(Vec<Found>, Option<Query>), String> {
        let mut found: Vec<Found> = Vec::new();
        if let Some(ids) = self.a.get("ids").filter(|v| !v.is_null()) {
            let ids = ids.as_array().filter(|i| i.len() <= 10_000).ok_or("ids is a list of up to 10,000 match ids, from find")?;
            let rev = self.revision();
            for id in ids {
                let (page, r) = resolve(view, rev, id.as_str().unwrap_or_default())?;
                let tp = view.text_page(page).map_err(|e| e.to_string())?;
                found.push(Found { page, start: r.start, end: r.end, rects: tp.range_rects(r).iter().map(rect64).collect() });
            }
        }
        let q = self.query()?;
        if let Some(q) = &q {
            for pm in find_all(view, q, self.pages_arg("pages", op, true)?)? {
                for h in view.resolve_matches(pm.page, &pm.matches).map_err(|e| e.to_string())? {
                    found.push(Found { page: pm.page, start: h.start, end: h.end, rects: h.rects.iter().map(rect64).collect() });
                }
            }
        }
        found.sort_by_key(|f| (f.page, f.start, f.end));
        found.dedup_by_key(|f| (f.page, f.start, f.end));
        Ok((found, q))
    }

    /// Matches of `q` left on `pages` of the document as it reads now.
    fn left(&self, q: &Query, pages: Vec<usize>) -> Result<usize, String> {
        Ok(find_all(&self.view()?, q, pages)?.iter().map(|pm| pm.count).sum())
    }

    // ---- find ----

    fn find(&mut self) -> Result<Value, String> {
        let q = self.query()?.ok_or("find needs query, or pattern: email, phone, iban, card, date or url")?;
        let detail = self.str("detail").unwrap_or("ids");
        if !matches!(detail, "count" | "ids" | "text") {
            return Err(format!("detail is count, ids or text, not {detail}"));
        }
        let max = self.a.get("max").and_then(Value::as_u64).map_or(MAX_ITEMS, |m| (m as usize).clamp(1, MAX_ITEMS * 10));
        let view = self.view()?;
        let found = find_all(&view, &q, self.pages_arg("pages", "find", true)?)?;
        let count: usize = found.iter().map(|pm| pm.count).sum();
        let mut v = json!({"count": count, "pages": found.iter().map(|pm| json!({"page": pm.page + 1, "n": pm.count})).collect::<Vec<_>>()});
        if detail == "count" {
            return Ok(v);
        }
        let rev = self.revision();
        let mut matches = Vec::new();
        'pages: for pm in &found {
            let tp = view.text_page(pm.page).map_err(|e| e.to_string())?;
            for h in tp.hits_for(&pm.matches) {
                if matches.len() == max {
                    v["more"] = json!(format!("only the first {max} matches: give pages, or a larger max"));
                    break 'pages;
                }
                let mut m = json!({"id": match_id(rev, pm.page, h.start, h.end), "page": pm.page + 1, "rects": h.rects.iter().map(|r| round4(rect64(r))).collect::<Vec<_>>()});
                if detail == "text" {
                    let flat = |r: std::ops::Range<usize>| tp.text_range(r).replace('\n', " ");
                    m["text"] = json!(flat(h.start..h.end));
                    m["before"] = json!(flat(h.start.saturating_sub(40)..h.start));
                    m["after"] = json!(flat(h.end..(h.end + 40).min(tp.chars.len())));
                }
                matches.push(m);
            }
        }
        v["matches"] = json!(matches);
        Ok(v)
    }

    /// A new file at `to` for an op that writes one: allowed, and not one that's there.
    fn new_file(&self, op: &str) -> Result<PathBuf, String> {
        // `output` too: the file backend's other ops write there, and agents passed it here.
        let to = self.str("to").or_else(|| self.str("output")).filter(|s| !s.is_empty()).ok_or_else(|| format!("{op} needs to"))?;
        let to = self.host.path(to, true)?;
        if std::fs::symlink_metadata(&to).is_ok() {
            return Err(format!("{} is there already; pick a new name", to.display()));
        }
        Ok(to)
    }

    fn add_source(&mut self, bytes: Arc<Bytes>, password: Option<&str>, path: Option<&Path>) -> Result<usize, Opened> {
        let index = self.d.source_count();
        let src = Arc::new(edit::source(bytes, password, path, index as u16).map_err(|e| if e.kind == reader_core::ErrorKind::Encrypted { Encrypted } else { Opened::Other(e.to_string()) })?);
        self.sources.push(src.clone());
        Ok(self.d.add_source(src))
    }

    fn set_pages(&mut self, picks: Vec<Pick>) -> Result<Value, String> {
        if picks.is_empty() {
            return Err("a document needs a page".into());
        }
        self.apply(Op::SetPages { picks, options: Default::default() })?;
        Ok(self.count())
    }

    /// `before`, 1-based (one past the last: the end), as an index; the end when left out.
    fn before(&self) -> Result<usize, String> {
        let n = self.n();
        match self.a.get("before").and_then(Value::as_u64) {
            Some(b) if b >= 1 && b as usize <= n + 1 => Ok(b as usize - 1),
            Some(b) => Err(format!("before is 1 to {} (one past the last page: the end), not {b}", n + 1)),
            None => Ok(n),
        }
    }

    // ---- pages ----

    fn pages(&mut self, op: &str) -> Result<Value, String> {
        match op {
            "rotate" => {
                let pages = self.pages_arg("pages", op, false)?;
                let degrees = self.a.get("degrees").and_then(Value::as_i64).filter(|d| d % 90 == 0 && *d != 0).ok_or("rotate needs degrees: 90, 180 or 270 (clockwise)")? as i32;
                self.apply(Op::Rotate { pages, degrees, absolute: false })?;
                Ok(self.count())
            }
            "delete" => {
                let pages = self.pages_arg("pages", op, false)?;
                let kept: Vec<Pick> = self.d.picks().into_iter().enumerate().filter(|(i, _)| !pages.contains(i)).map(|(_, p)| p).collect();
                self.set_pages(kept)
            }
            "move" => {
                let pages = self.pages_arg("pages", op, false)?;
                let to = self.before()?;
                let all = self.d.picks();
                let moving: Vec<Pick> = pages.iter().map(|&i| all[i]).collect();
                let at = to - pages.iter().filter(|&&i| i < to).count();
                let mut rest: Vec<Pick> = all.iter().enumerate().filter(|(i, _)| !pages.contains(i)).map(|(_, p)| *p).collect();
                rest.splice(at..at, moving);
                self.set_pages(rest)
            }
            "duplicate" => {
                let pages = self.pages_arg("pages", op, false)?;
                let mut out = Vec::new();
                for (i, p) in self.d.picks().into_iter().enumerate() {
                    out.push(p);
                    if pages.contains(&i) {
                        out.push(p);
                    }
                }
                self.set_pages(out)
            }
            "insert_blank" => {
                let at = self.before()?;
                let count = self.a.get("count").and_then(Value::as_u64).unwrap_or(1).clamp(1, 100) as usize;
                let size = match self.str("size") {
                    Some(s) => paper(s)?,
                    None if self.n() > 0 => self.size(at.saturating_sub(1).min(self.n() - 1))?,
                    None => [612.0, 792.0],
                };
                let k = self.add_source(Arc::new(Bytes::Owned(blank_pdf(size))), None, None)?;
                let mut all = self.d.picks();
                all.splice(at..at, (0..count).map(|_| Pick { source: k, page: 0, rotate: 0 }));
                self.set_pages(all)
            }
            "insert_file" => {
                let path = self.host.path(self.need_str("path", op)?, false)?;
                let at = self.before()?;
                let bytes = Bytes::open(&path).map(Arc::new).map_err(|e| format!("{}: {e}", path.display()))?;
                let k = match self.add_source(bytes.clone(), None, Some(&path)) {
                    Err(Encrypted) => {
                        let pw = self.host.ask_password(&path, "insert its pages").map_err(|a| refusal(a, &path))?;
                        self.add_source(bytes, Some(pw.as_str()), Some(&path)).map_err(|_| format!("{}: that password didn't open it", path.display()))?
                    }
                    r => r?,
                };
                let n = self.sources.last().map_or(0, |s| s.page_refs().len());
                let from = match self.str("from_pages") {
                    Some(spec) => parse_pages(spec, n)?,
                    None => (0..n).collect(),
                };
                let mut all = self.d.picks();
                all.splice(at..at, from.into_iter().map(|page| Pick { source: k, page, rotate: 0 }));
                self.set_pages(all)
            }
            "insert_images" => {
                let at = self.before()?;
                let paths: Vec<&str> = self.a.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                if paths.is_empty() || paths.len() > 100 {
                    return Err("insert_images needs paths: 1 to 100 image files".into());
                }
                let images = paths.iter().map(|p| self.image(p)).collect::<Result<Vec<_>, _>>()?;
                if self.d.can_insert_pages_in_place() {
                    self.apply(Op::InsertImages { at, images })?;
                    return Ok(self.count());
                }
                // Pages already moved or brought from other files: as another source of pages,
                // the way inserted PDFs come in (the app's insert does the same).
                let n = images.len();
                let inputs: Vec<edit::ImageInput> = images.into_iter().map(|i| edit::ImageInput { name: i.name, bytes: Arc::unwrap_or_clone(i.bytes) }).collect();
                let bytes = edit::images_to_pdf(&inputs, edit::PageSize::Natural).and_then(|d| d.to_bytes(&SaveOptions::default())).map_err(|e| e.to_string())?;
                let k = self.add_source(Arc::new(Bytes::Owned(bytes)), None, None)?;
                let mut all = self.d.picks();
                all.splice(at..at, (0..n).map(|page| Pick { source: k, page, rotate: 0 }));
                self.set_pages(all)
            }
            "crop" => {
                let pages = self.pages_arg("pages", op, true)?;
                let mut boxes = Vec::new();
                for p in pages {
                    let b = match (self.a.get("rect"), self.a.get("margins")) {
                        (Some(r), _) => rect(r).ok_or("rect is [x0, y0, x1, y1]")?,
                        (None, Some(m)) => {
                            let m = rect(m).ok_or("margins is [top, right, bottom, left] in points")?;
                            let [w, h] = self.size(p)?;
                            [m[3], m[0], w - m[1], h - m[2]]
                        }
                        (None, None) => return Err("crop needs rect or margins".into()),
                    };
                    boxes.push((p, b));
                }
                self.apply(Op::Crop { boxes })?;
                Ok(self.count())
            }
            "uncrop" => {
                let pages = self.pages_arg("pages", op, true)?;
                self.apply(Op::Uncrop { pages })?;
                Ok(self.count())
            }
            "resize" => {
                let pages = self.pages_arg("pages", op, true)?;
                let size = paper(self.need_str("size", op)?)?;
                let fit = if self.str("fit") == Some("centre") { edit::crop::Fit::Centre } else { edit::crop::Fit::Scale };
                self.apply(Op::Resize { pages, size, fit })?;
                Ok(self.count())
            }
            "number" => {
                let pages = self.pages_arg("pages", op, true)?;
                let n = edit::Numbering { format: self.str("format").unwrap_or("{n}").to_string(), start: self.a.get("start").and_then(Value::as_u64).unwrap_or(1), bates: None };
                let items = edit::number_labels(&n, &pages, self.n());
                let spec = self.stamp_spec(edit::Anchor::Bottom, 10.0)?;
                self.apply(Op::Stamp { items, spec })?;
                Ok(self.count())
            }
            "extract" => {
                let pages = self.pages_arg("pages", op, false)?;
                let to = self.new_file(op)?;
                let mut copy = self.d.clone();
                let all = copy.picks();
                copy.apply(Op::SetPages { picks: pages.iter().map(|&i| all[i]).collect(), options: Default::default() }).map_err(|e| e.to_string())?;
                let r = self.save_copy(&copy, &to, None)?;
                Ok(json!({"written": to.display().to_string(), "pages": pages.len(), "bytes": r.bytes}))
            }
            _ => unreachable!(),
        }
    }

    fn image(&self, p: &str) -> Result<picture::ImageData, String> {
        let path = self.host.path(p, false)?;
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        picture::natural_size(&name, &bytes).map_err(|e| format!("{name}: {e}"))?;
        Ok(picture::ImageData { name, bytes: Arc::new(bytes) })
    }

    fn stamp_spec(&self, anchor: edit::Anchor, size: f64) -> Result<edit::StampSpec, String> {
        let anchor = match self.str("position") {
            Some(p) => edit::Anchor::parse(p).ok_or_else(|| format!("no position {p}: top-left, top, top-right, left, center, right, bottom-left, bottom or bottom-right"))?,
            None => anchor,
        };
        let color = self.str("color").map(colour).transpose()?.unwrap_or([0.0, 0.0, 0.0]);
        Ok(edit::StampSpec {
            font: edit::StampFont::Helvetica,
            size: self.num("font_size").unwrap_or(size).clamp(4.0, 400.0),
            color,
            opacity: self.num("opacity").unwrap_or(1.0).clamp(0.0, 1.0),
            rotate: self.num("rotate").unwrap_or(0.0),
            anchor,
            margin: 28.0,
            offset: (0.0, 0.0),
            under: self.bool("under").unwrap_or(false),
        })
    }

    /// Save `doc` as a new file: a whole rewrite, encrypted as the document is unless `encrypt`
    /// says otherwise (`Some(None)`: not at all).
    fn save_copy(&self, doc: &EditDoc, to: &Path, encrypt: Option<Option<edit::EncryptOptions>>) -> Result<edit::SaveReport, String> {
        let mut o = SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() };
        o.encrypt = match encrypt {
            Some(e) => e,
            None => reader_ops::pdf::crypt::kept(doc.source(0)).map_err(|e| e.to_string())?,
        };
        doc.save(to, false, &o).map_err(|e| e.to_string())
    }

    // ---- annotations ----

    fn annotations(&mut self, op: &str) -> Result<Value, String> {
        match op {
            "list" => {
                let pages = self.pages_arg("pages", op, true)?;
                let more = pages.len() > MAX_PAGES;
                let mut out = Vec::new();
                for p in pages.into_iter().take(MAX_PAGES) {
                    for a in annots::list(self.d, p).map_err(|e| e.to_string())? {
                        if out.len() >= MAX_ITEMS {
                            return Ok(json!({"annotations": out, "more": "list fewer pages at a time"}));
                        }
                        let mut v = json!({"page": p + 1, "id": ref_id(a.annot), "kind": a.subtype, "rect": round4(a.rect), "editable": a.markup.is_some()});
                        if let Some(m) = &a.markup {
                            v["color"] = json!(hex(m.color));
                            v["opacity"] = json!(m.opacity);
                            if let Some(t) = &m.contents {
                                v["text"] = json!(t);
                            }
                        }
                        out.push(v);
                    }
                }
                let mut v = json!({"annotations": out});
                if more {
                    v["more"] = json!(format!("only the first {MAX_PAGES} pages; list the rest by pages"));
                }
                Ok(v)
            }
            "add" => {
                let marks = self.a.get("marks").and_then(Value::as_array).filter(|m| !m.is_empty() && m.len() <= 200).ok_or("add needs marks: 1 to 200 of {kind, page, ...}")?.clone();
                let mut ids = Vec::new();
                for m in &marks {
                    let (page, markup) = self.mark(m)?;
                    let (id, date) = annots::stamp();
                    if let OpResult::Annot(r) = self.apply(Op::AddMarkup { page, markup, id, date })? {
                        ids.push(json!({"page": page + 1, "id": ref_id(r)}));
                    }
                }
                Ok(json!({"added": ids}))
            }
            "highlight" => {
                let view = self.view()?;
                let (hits, _) = self.targets(&view, op)?;
                if hits.is_empty() || hits.len() > MAX_ITEMS * 4 {
                    return Err(format!("highlight needs ids from find, or a query or pattern that's found: 1 to {} matches", MAX_ITEMS * 4));
                }
                for h in &hits {
                    let markup = self.host.markup(Shape::Highlight(h.rects.clone()), self.str("color"))?;
                    let (id, date) = annots::stamp();
                    self.apply(Op::AddMarkup { page: h.page, markup, id, date })?;
                }
                // Checked: each match under a highlight now.
                let mut marks: std::collections::HashMap<usize, Vec<[f64; 4]>> = Default::default();
                let mut left = 0;
                for h in &hits {
                    if let std::collections::hash_map::Entry::Vacant(e) = marks.entry(h.page) {
                        let list = annots::list(self.d, h.page).map_err(|e| e.to_string())?;
                        e.insert(list.into_iter().filter(|a| a.subtype == "Highlight").map(|a| a.rect).collect());
                    }
                    let covers = |m: &[f64; 4], r: &[f64; 4]| m[0] <= r[0] + 1.0 && m[1] <= r[1] + 1.0 && m[2] >= r[2] - 1.0 && m[3] >= r[3] - 1.0;
                    if !h.rects.iter().all(|r| marks[&h.page].iter().any(|m| covers(m, r))) {
                        left += 1;
                    }
                }
                Ok(json!({"highlighted": hits.len(), "left": left}))
            }
            "move" | "restyle" => {
                let id = self.need_str("id", op)?.to_string();
                let (page, a) = self.annot(self.a.get("page"), &id)?;
                let (_, date) = annots::stamp();
                if op == "move" {
                    let to = match (self.a.get("rect").and_then(rect), self.a.get("by").and_then(point)) {
                        (Some(r), _) => r,
                        (None, Some([dx, dy])) => [a.rect[0] + dx, a.rect[1] + dy, a.rect[2] + dx, a.rect[3] + dy],
                        _ => return Err("move needs rect (its new bounds) or by [dx, dy]".into()),
                    };
                    match a.markup {
                        Some(mut m) => {
                            let d = [to[0] - a.rect[0], to[1] - a.rect[1]];
                            let same = (to[2] - to[0] - (a.rect[2] - a.rect[0])).abs() < 0.01 && (to[3] - to[1] - (a.rect[3] - a.rect[1])).abs() < 0.01;
                            let shape = if same { m.shape.shifted(d) } else { m.shape.fitted(a.rect, to).or_else(|| m.shape.shifted(d)) };
                            m.shape = shape.ok_or("a highlight, underline or strike belongs to its text: delete it and mark the text where you want it")?;
                            self.apply(Op::EditMarkup { page, annot: a.annot, markup: m, date })?;
                        }
                        None => {
                            self.apply(Op::SetAnnotRect { page, annot: a.annot, rect: to, date })?;
                        }
                    }
                } else {
                    let mut m = a.markup.ok_or("only annotations of the kinds this app makes can be restyled; this one can be moved or deleted")?;
                    if let Some(c) = self.str("color") {
                        m.color = self.host.markup(m.shape.clone(), Some(c))?.color;
                    }
                    if let Some(o) = self.num("opacity") {
                        m.opacity = o.clamp(0.05, 1.0);
                    }
                    if let Some(w) = self.num("width") {
                        m.width = w.clamp(0.25, 48.0);
                    }
                    if let Some(t) = self.str("text") {
                        m.contents = Some(t.chars().take(4000).collect());
                    }
                    self.apply(Op::EditMarkup { page, annot: a.annot, markup: m, date })?;
                }
                Ok(json!({"page": page + 1, "id": id}))
            }
            "delete" => {
                // Several as items, or one as move and restyle name it.
                let one = [json!({"page": self.a.get("page"), "id": self.a.get("id")})];
                let list = match self.a.get("items").and_then(Value::as_array) {
                    Some(i) => i.as_slice(),
                    None if self.a.contains_key("id") => &one,
                    None => &[],
                };
                if list.is_empty() || list.len() > MAX_ITEMS {
                    return Err("delete needs id (and page), or items: [{page, id}]".into());
                }
                let mut items = Vec::new();
                for it in list {
                    let id = it.get("id").and_then(Value::as_str).ok_or("each item needs id")?;
                    let (page, a) = self.annot(it.get("page"), id)?;
                    items.push((page, a.annot));
                }
                let n = items.len();
                self.apply(Op::DeleteAnnots { items })?;
                Ok(json!({"deleted": n}))
            }
            "sign" => {
                let page = self.page("page", op)?;
                let s = self.a.get("signature").and_then(Value::as_object).ok_or("sign needs signature: {typed: name}, {strokes: [...]} or {saved: id}")?;
                let color = self.str("color").map(colour).transpose()?.unwrap_or([0.05, 0.1, 0.35]).map(|c| c as f32);
                let sig = if let Some(t) = s.get("typed").and_then(Value::as_str) {
                    let font = self.host.signature_font().ok_or("a typed signature needs the app: draw it with strokes")?;
                    sign::typed(&t.chars().take(80).collect::<String>(), font, color).map_err(|e| e.to_string())?
                } else if let Some(st) = s.get("strokes").and_then(Value::as_array) {
                    let strokes: Vec<Vec<[f32; 2]>> = st.iter().take(500).map(|s| s.as_array().into_iter().flatten().take(5000).filter_map(point).map(|p| p.map(|x| x as f32)).collect()).filter(|s: &Vec<_>| !s.is_empty()).collect();
                    sign::drawn(&strokes, 2.5, color).map_err(|e| e.to_string())?
                } else if let Some(id) = s.get("saved").and_then(Value::as_str) {
                    self.host.saved_signatures().into_iter().find(|(i, _)| i == id).map(|(_, s)| s).ok_or_else(|| format!("no saved signature {id}; op signatures lists them"))?
                } else {
                    return Err("signature is {typed: name}, {strokes: [...]} or {saved: id}".into());
                };
                let [sw, sh] = [sig.size[0].max(1.0) as f64, sig.size[1].max(1.0) as f64];
                let r = match (self.a.get("rect").and_then(rect), self.a.get("at").and_then(point)) {
                    (Some(b), _) => {
                        let k = ((b[2] - b[0]) / sw).min((b[3] - b[1]) / sh);
                        let (w, h) = (sw * k, sh * k);
                        let (x, y) = (b[0] + (b[2] - b[0] - w) / 2.0, b[1] + (b[3] - b[1] - h) / 2.0);
                        [x, y, x + w, y + h]
                    }
                    (None, Some([x, y])) => {
                        let w = 150.0;
                        [x, y, x + w, y + w * sh / sw]
                    }
                    _ => return Err("sign needs rect (where it goes) or at [x, y]".into()),
                };
                let (id, date) = annots::stamp();
                let OpResult::Annot(a) = self.apply(Op::AddSignature { page, rect: r, sig, id, date })? else { return Ok(json!({})) };
                Ok(json!({"page": page + 1, "id": ref_id(a), "rect": round4(r)}))
            }
            "signatures" => Ok(json!({"saved": self.host.saved_signatures().iter().map(|(id, s)| json!({"id": id, "size": s.size})).collect::<Vec<_>>()})),
            _ => unreachable!(),
        }
    }

    /// The annotation `id` names, on `page` (1-based) when given, else wherever it is: an id is
    /// the document's, so the page only narrows the search.
    fn annot(&self, page: Option<&Value>, id: &str) -> Result<(usize, annots::PageAnnot), String> {
        let n = self.n();
        let pages: Vec<usize> = match page.filter(|p| !p.is_null()) {
            Some(p) => vec![p.as_u64().and_then(|p| (p as usize).checked_sub(1)).filter(|p| *p < n).ok_or_else(|| format!("page is 1 to {n}"))?],
            None => (0..n).collect(),
        };
        for &p in &pages {
            if let Some(a) = annots::list(self.d, p).map_err(|e| e.to_string())?.into_iter().find(|a| ref_id(a.annot) == id) {
                return Ok((p, a));
            }
        }
        Err(match pages.as_slice() {
            [p] => format!("no annotation {id} on page {}; list them", p + 1),
            _ => format!("no annotation {id}; list them"),
        })
    }

    /// One of add's marks.
    fn mark(&self, m: &Value) -> Result<(usize, Markup), String> {
        let kind = m.get("kind").and_then(Value::as_str).unwrap_or("");
        let n = self.n();
        let page = m.get("page").and_then(Value::as_u64).and_then(|p| (p as usize).checked_sub(1)).filter(|p| *p < n).ok_or_else(|| format!("each mark needs page, 1 to {n}"))?;
        // A text mark's rects, or one rect as the shapes take it (an agent's highlight came so).
        let mut rects: Vec<[f64; 4]> = m.get("rects").and_then(Value::as_array).into_iter().flatten().take(500).filter_map(rect).collect();
        if rects.is_empty() && matches!(kind, "highlight" | "underline" | "strike") {
            rects.extend(m.get("rect").and_then(rect));
        }
        let text = m.get("text").and_then(Value::as_str).map(|t| t.chars().take(4000).collect::<String>());
        let shape = match kind {
            "highlight" | "underline" | "strike" if rects.is_empty() => return Err(format!("a {kind} needs rects (from search)")),
            "highlight" => Shape::Highlight(rects),
            "underline" => Shape::Underline(rects),
            "strike" => Shape::StrikeOut(rects),
            "note" => Shape::Note(m.get("at").and_then(point).ok_or("a note needs at: [x, y]")?),
            "ink" => {
                let strokes: Vec<Vec<[f64; 2]>> = m.get("strokes").and_then(Value::as_array).into_iter().flatten().take(500).map(|s| s.as_array().into_iter().flatten().take(5000).filter_map(point).collect()).filter(|s: &Vec<_>| s.len() > 1).collect();
                if strokes.is_empty() {
                    return Err("an ink mark needs strokes: [[[x, y], [x, y], ...], ...]".into());
                }
                Shape::Ink(strokes)
            }
            "rectangle" => Shape::Square(m.get("rect").and_then(rect).ok_or("a rectangle needs rect")?),
            "arrow" => Shape::Arrow(m.get("from").and_then(point).ok_or("an arrow needs from: [x, y]")?, m.get("to").and_then(point).ok_or("an arrow needs to: [x, y]")?),
            "text_box" => {
                if text.as_deref().is_none_or(str::is_empty) {
                    return Err("a text_box needs text".into());
                }
                Shape::FreeText { rect: m.get("rect").and_then(rect).ok_or("a text_box needs rect")?, size: m.get("font_size").and_then(Value::as_f64).unwrap_or(12.0).clamp(4.0, 144.0) }
            }
            other => return Err(format!("no mark kind {other:?}: highlight, underline, strike, note, ink, rectangle, arrow or text_box")),
        };
        let mut markup = self.host.markup(shape, m.get("color").and_then(Value::as_str))?;
        if let Some(o) = m.get("opacity").and_then(Value::as_f64) {
            markup.opacity = o.clamp(0.05, 1.0);
        }
        if let Some(w) = m.get("width").and_then(Value::as_f64) {
            markup.width = w.clamp(0.25, 48.0);
        }
        markup.contents = text;
        Ok((page, markup))
    }

    // ---- forms ----

    fn forms(&mut self, op: &str) -> Result<Value, String> {
        let fields = forms::fields(self.d);
        match op {
            "list" => {
                let more = fields.len() > MAX_ITEMS * 2;
                let list: Vec<Value> = fields.iter().take(MAX_ITEMS * 2).map(field_json).collect();
                let mut v = json!({"fields": list});
                if more {
                    v["more"] = json!(format!("only the first {} fields", MAX_ITEMS * 2));
                }
                Ok(v)
            }
            "fill" => {
                let values = self.a.get("values").and_then(Value::as_object).filter(|v| !v.is_empty() && v.len() <= MAX_ITEMS).ok_or("fill needs values: {field name: value}")?;
                let mut out = Vec::new();
                for (name, v) in values {
                    let f = fields.iter().find(|f| f.name == *name).ok_or_else(|| format!("no field named {name:?}; list them"))?;
                    if f.read_only {
                        return Err(format!("{name} is read-only"));
                    }
                    out.push((f.field, field_value(f, v)?));
                }
                let n = out.len();
                self.apply(Op::SetFields { values: out })?;
                Ok(json!({"filled": n}))
            }
            _ => unreachable!(),
        }
    }

    // ---- content ----

    fn content(&mut self, op: &str) -> Result<Value, String> {
        match op {
            "text_runs" => {
                let page = self.page("page", op)?;
                let runs = text::runs(self.d, page).map_err(|e| e.to_string())?;
                let more = runs.len() > MAX_ITEMS * 4;
                let list: Vec<Value> = runs.iter().take(MAX_ITEMS * 4).map(|r| {
                    // A run whose codes aren't characters (a Type 3 font, an OCR layer's) has no
                    // text of its own to show; read has the page's.
                    let text = (r.blocked.is_none() || !r.text.chars().any(|c| (c.is_control() && !c.is_whitespace()) || c == char::REPLACEMENT_CHARACTER)).then_some(&r.text);
                    let mut v = json!({"index": r.index, "text": text, "rect": round4(r.rect), "font": r.font, "size": (r.size * 100.0).round() / 100.0});
                    if let Some(b) = &r.blocked {
                        v["blocked"] = json!(if text.is_some() { b.clone() } else { format!("{b} Its text: read the page.") });
                    }
                    v
                }).collect();
                let mut v = json!({"page": page + 1, "runs": list});
                if more {
                    v["more"] = json!(true);
                }
                Ok(v)
            }
            "edit_text" => {
                let page = self.page("page", op)?;
                let index = self.a.get("index").and_then(Value::as_u64).ok_or("edit_text needs index, from text_runs")? as usize;
                let t = self.str("text").ok_or("edit_text needs text")?.chars().take(4000).collect::<String>();
                let OpResult::Text(s) = self.apply(Op::EditText { page, index, text: t })? else { return Ok(json!({})) };
                let mut v = json!({"page": page + 1, "index": index});
                // Characters the run's font lacks, set in another (the system's copy of it, a
                // font drawn to its widths, one of its kind, or the system's for the script).
                if !s.fallbacks.is_empty() {
                    v["fallbacks"] = json!(s.fallbacks.iter().map(|f| json!({"font": f.font, "kind": f.kind, "characters": f.chars.iter().collect::<String>()})).collect::<Vec<_>>());
                }
                Ok(v)
            }
            "replace" => self.replace(),
            "images" => {
                let page = self.page("page", op)?;
                let list = page_images::list(self.d, page).map_err(|e| e.to_string())?;
                Ok(json!({"page": page + 1, "images": list}))
            }
            "move_image" | "delete_image" => {
                let page = self.page("page", op)?;
                let index = self.a.get("index").and_then(Value::as_u64).ok_or_else(|| format!("{op} needs index, from images"))? as usize;
                let img = page_images::list(self.d, page).map_err(|e| e.to_string())?.into_iter().find(|i| i.index == index).ok_or_else(|| format!("page {} has no image {index}; list them", page + 1))?;
                if op == "move_image" {
                    let r = self.a.get("rect").and_then(rect).ok_or("move_image needs rect")?;
                    if let Some(why) = &img.fixed {
                        return Err(format!("this image can't move ({why}); it can be deleted"));
                    }
                    match img.added {
                        Some(id) => self.apply(Op::MoveImage { page, id, rect: r })?,
                        None => self.apply(Op::MovePageImage { page, index, rect: r })?,
                    };
                } else {
                    match img.added {
                        Some(id) => self.apply(Op::RemoveImage { page, id })?,
                        None => self.apply(Op::RemovePageImage { page, index })?,
                    };
                }
                Ok(json!({"page": page + 1, "index": index}))
            }
            "add_image" => {
                let page = self.page("page", op)?;
                let image = self.image(self.need_str("path", op)?)?;
                let r = match (self.a.get("rect").and_then(rect), self.a.get("at").and_then(point)) {
                    (Some(r), _) => r,
                    (None, at) => {
                        let [pw, ph] = self.size(page)?;
                        let nat = picture::natural_size(&image.name, &image.bytes).map_err(|e| e.to_string())?;
                        let k = (pw * 0.5 / nat[0]).min(ph * 0.5 / nat[1]).min(1.0);
                        let (w, h) = (nat[0] * k, nat[1] * k);
                        let [x, y] = at.unwrap_or([(pw - w) / 2.0, (ph - h) / 2.0]);
                        [x, y, x + w, y + h]
                    }
                };
                let id = annots::stamp().0;
                self.apply(Op::AddImage { page, rect: r, image, id })?;
                Ok(json!({"page": page + 1, "rect": round4(r)}))
            }
            "stamp" => {
                let pages = self.pages_arg("pages", op, true)?;
                let t = self.need_str("text", op)?.chars().take(500).collect::<String>();
                let file = self.d.source(0).path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let items = edit::stamp_labels(&t, &pages, self.n(), &file);
                let spec = self.stamp_spec(edit::Anchor::Center, 48.0)?;
                self.apply(Op::Stamp { items, spec })?;
                Ok(self.count())
            }
            _ => unreachable!(),
        }
    }

    /// Each match's text replaced as the person's own editing would: in a block the app edits as a
    /// paragraph, the paragraph set anew with it (`EditBlock`, reflowed and checked as typing it
    /// is); elsewhere in its run (`EditText`: the run's glyphs kept but the changed ones), unless
    /// the text after it on the line is another run, which a different length would leave a gap
    /// before or run into. A block's or a run's matches are one edit, made from the page's foot
    /// up, so an edit pushing text down never moves a match still to come.
    fn replace(&mut self) -> Result<Value, String> {
        let with = self.str("with").ok_or("replace needs with: the text each match becomes")?.chars().take(4000).collect::<String>();
        let view = self.view()?;
        let (hits, query) = self.targets(&view, "replace")?;
        if hits.is_empty() || hits.len() > MAX_ITEMS * 4 {
            return Err(format!("replace needs ids from find, or a query or pattern that's found: 1 to {} matches", MAX_ITEMS * 4));
        }
        let rev = self.revision();
        let cancel = CancelToken::new();
        let pass = reader_export::Pass::sample(&view, &cancel).map_err(|e| e.to_string())?;
        let mut refused = Vec::new();
        let mut replaced = 0;
        let mut fallbacks = Vec::new();
        let mut texts = Vec::new();
        let mut pages: Vec<usize> = hits.iter().map(|h| h.page).collect();
        pages.dedup();
        for page in pages {
            let tp = view.text_page(page).map_err(|e| e.to_string())?;
            let found = reader_export::text_blocks(&view, page, &pass, &cancel).map_err(|e| e.to_string())?;
            let lines: Vec<(Vec<[f64; 4]>, Option<String>)> = found.iter().map(|b| (b.lines.iter().map(|l| rect64(&l.rect)).collect(), b.line_only().map(str::to_string))).collect();
            let blocks = text::page_blocks(self.d, page, lines, &[]).map_err(|e| e.to_string())?;
            // Each match's unit: its paragraph (a block's index), or its line (its top), its runs
            // edited together (their matches' places read before any of them changes).
            let mut units: Vec<(f64, Option<usize>, Vec<Named>)> = Vec::new();
            for h in hits.iter().filter(|h| h.page == page) {
                let t = tp.text_range(h.start..h.end);
                texts.push((page, t.clone()));
                let id = match_id(rev, page, h.start, h.end);
                let within = found.iter().position(|b| b.lines.first().zip(b.lines.last()).is_some_and(|(f, l)| f.chars.start <= h.start && h.end <= l.chars.end));
                let block = within.filter(|&k| blocks[k].why.is_none());
                let top = block.map_or(h.rects.first().map_or(0.0, |r| r[1]), |k| blocks[k].rect[1]);
                match units.iter_mut().find(|u| u.1 == block && (block.is_some() || (u.0 - top).abs() < 1.0)) {
                    Some(u) => u.2.push((h, t, id)),
                    None => units.push((top, block, vec![(h, t, id)])),
                }
            }
            units.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, block, list) in units {
                let r = match block {
                    Some(k) => self.replace_in_block(page, &blocks[k].lines, found[k].lines[0].chars.start, &tp, &list, &with),
                    None => self.replace_in_runs(page, &list, &with),
                };
                for (n, refusals, setting) in r {
                    replaced += n;
                    refused.extend(refusals.into_iter().map(|(id, kind, why)| json!({"id": id, "page": page + 1, "kind": kind, "reason": why})));
                    if let Some(s) = setting {
                        fallbacks.extend(s.fallbacks.iter().map(|f| json!({"page": page + 1, "font": f.font, "kind": f.kind, "characters": f.chars.iter().collect::<String>()})));
                    }
                }
            }
        }
        let left = match &query {
            Some(q) => self.left(q, self.pages_arg("pages", "replace", true)?)?,
            None => {
                texts.sort();
                texts.dedup();
                let after = self.view()?;
                let mut n = 0;
                for (page, t) in texts {
                    let q = Query::new(&t, SearchOptions { case_sensitive: true, ..SearchOptions::default() }).map_err(|e| e.to_string())?;
                    n += after.find_on_page(page, &q, 0).map_err(|e| e.to_string())?.0;
                }
                n
            }
        };
        let mut v = json!({"replaced": replaced, "refused": refused, "left": left});
        if !fallbacks.is_empty() {
            v["fallbacks"] = json!(fallbacks);
        }
        Ok(v)
    }

    /// A paragraph's matches (`list`: each with its text and id) replaced in one edit of block
    /// `lines`, whose text starts at caret `start` of `tp`.
    fn replace_in_block(&mut self, page: usize, lines: &[[f64; 4]], start: usize, tp: &reader_core::TextPage, list: &[Named], with: &str) -> Vec<Edited> {
        let refuse = |why: String| vec![(0, list.iter().map(|(_, _, id)| (id.clone(), "other", why.clone())).collect(), None)];
        let old = match text::block_text(self.d, page, lines) {
            Ok(t) => t,
            Err(e) => return refuse(e.to_string()),
        };
        // The paragraph's text without the soft hyphens its line breaks split words with (the
        // page's text joins those words), and each byte's place in it.
        let mut plain = String::new();
        let mut at = Vec::new();
        for (i, c) in old.char_indices().filter(|(_, c)| *c != '\u{AD}') {
            plain.push(c);
            at.extend(i..i + c.len_utf8());
        }
        let mut ranges = Vec::new();
        for (h, t, id) in list {
            // The match is its text's nth time in the paragraph, as many times as before it.
            let t = t.replace('\n', " ");
            let nth = tp.text_range(start..h.start).replace('\n', " ").matches(t.as_str()).count();
            match plain.match_indices(t.as_str()).nth(nth) {
                Some((i, _)) => ranges.push((at[i], at[i + t.len() - 1] + 1, id.clone())),
                None => return refuse("its paragraph's text reads differently from the page's text there".into()),
            }
        }
        ranges.sort_by_key(|r| std::cmp::Reverse(r.0));
        ranges.dedup_by_key(|r| r.0);
        let mut new = old;
        for (a, b, _) in &ranges {
            new.replace_range(*a..*b, with);
        }
        match self.apply(Op::EditBlock { page, lines: lines.to_vec(), text: new, grow: text::Grow::Push }) {
            Ok(OpResult::Text(s)) => vec![(ranges.len(), Vec::new(), Some(s))],
            Ok(_) => vec![(ranges.len(), Vec::new(), None)],
            Err(e) => refuse(e.to_string()),
        }
    }

    /// Matches outside a paragraph replaced in their runs, a run's in one edit, from the page's
    /// last run (an edit may add runs after its own).
    fn replace_in_runs(&mut self, page: usize, list: &[Named], with: &str) -> Vec<Edited> {
        let runs = match text::runs(self.d, page) {
            Ok(r) => r,
            Err(e) => return vec![(0, list.iter().map(|(_, _, id)| (id.clone(), "other", e.to_string())).collect(), None)],
        };
        let mut edits: std::collections::BTreeMap<usize, (String, Spans)> = Default::default();
        let mut refused = Vec::new();
        for (h, t, id) in list {
            match run_of(&runs, &h.rects, t) {
                Ok((run, _)) if t.chars().count() != with.chars().count() && followed(&runs, run) => {
                    refused.push((id.clone(), "layout", "the text after it on its line is another run, which a different length would leave a gap before or run into; this line is edited a run at a time (content edit_text)".to_string()));
                }
                Ok((run, at)) => {
                    let e = edits.entry(run.index).or_insert_with(|| (run.text.clone(), Vec::new()));
                    if !e.1.iter().any(|(a, b, _)| at < *b && at + t.len() > *a) {
                        e.1.push((at, at + t.len(), id.clone()));
                    }
                }
                Err((kind, why)) => refused.push((id.clone(), kind, why)),
            }
        }
        let mut out = vec![(0, refused, None)];
        for (index, (old, mut ranges)) in edits.into_iter().rev() {
            ranges.sort_by_key(|r| std::cmp::Reverse(r.0));
            let mut new = old;
            for (a, b, _) in &ranges {
                new.replace_range(*a..*b, with);
            }
            match self.apply(Op::EditText { page, index, text: new }) {
                Ok(OpResult::Text(s)) => out.push((ranges.len(), Vec::new(), Some(s))),
                Ok(_) => out.push((ranges.len(), Vec::new(), None)),
                Err(e) => out.push((0, ranges.into_iter().map(|(_, _, id)| (id, "other", e.to_string())).collect(), None)),
            }
        }
        out
    }

    // ---- redact ----

    fn redact(&mut self, op: &str) -> Result<Value, String> {
        let mut areas: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
        let mut push = |page: usize, r: [f64; 4]| match areas.iter_mut().find(|(p, _)| *p == page) {
            Some((_, rs)) => rs.push(r),
            None => areas.push((page, vec![r])),
        };
        let n = self.n();
        for it in self.a.get("areas").and_then(Value::as_array).into_iter().flatten().take(2000) {
            let page = it.get("page").and_then(Value::as_u64).and_then(|p| (p as usize).checked_sub(1)).filter(|p| *p < n).ok_or_else(|| format!("each area needs page, 1 to {n}"))?;
            push(page, it.get("rect").and_then(rect).ok_or("each area needs rect")?);
        }
        let view = self.view()?;
        let (hits, query) = self.targets(&view, op)?;
        for h in &hits {
            for r in &h.rects {
                // A little larger, as the app and the CLI mark a hit.
                push(h.page, [r[0] - 0.5, r[1] - 0.5, r[2] + 0.5, r[3] + 0.5]);
            }
        }
        if areas.is_empty() {
            return Err("nothing to redact: give areas, ids, or a query or pattern that's found".into());
        }
        let terms = redact::text_under(&view, &areas).map_err(|e| e.to_string())?;
        let found: Vec<Value> = areas.iter().map(|(p, rs)| json!({"page": p + 1, "rects": rs.iter().map(|r| round4(*r)).collect::<Vec<_>>()})).collect();
        if op == "preview" {
            return Ok(json!({"matches": hits.len(), "areas": found, "text": terms, "hidden": redact::hidden(self.d, &terms)}));
        }
        let images = redact::images_under(self.d, &areas).map_err(|e| e.to_string())?;
        let remove_hidden = !self.bool("keep_hidden").unwrap_or(false);
        let OpResult::Redacted(report) = self.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms, remove_hidden })? else { return Ok(json!({})) };
        // Proven by reading the text again: nothing may be left under an area, nor found.
        match redact::leftover(&self.view()?, &areas) {
            Ok((0, _)) => {}
            Ok((left, _)) => return Err(format!("not redacted: {left} characters would remain under the areas")),
            Err(e) => return Err(format!("not redacted: the result couldn't be checked ({e})")),
        }
        let left = match &query {
            Some(q) => self.left(q, self.pages_arg("pages", op, true)?)?,
            None => 0,
        };
        if left > 0 {
            return Err(format!("not redacted: {left} matches would still be found"));
        }
        Ok(json!({"redacted": hits.len(), "left": left, "areas": found, "report": report}))
    }

    // ---- document ----

    fn document(&mut self, op: &str) -> Result<Value, String> {
        match op {
            "info" => {
                let enc = self.d.source(0).trailer.encrypted;
                // Each page's size as shown (its crop, turned), for placing things on it.
                let sizes = (0..self.n().min(MAX_ITEMS)).map(|p| self.size(p).map(|s| s.map(|x| (x * 100.0).round() / 100.0))).collect::<Result<Vec<_>, _>>()?;
                Ok(json!({"pages": self.n(), "page_sizes": sizes, "metadata": edit::get_metadata(self.d, false), "encrypted": enc, "damage": edit::repair::check(self.d)}))
            }
            "set_metadata" => {
                let changes: Vec<(String, Option<String>)> = self.a.get("properties").and_then(Value::as_object).into_iter().flatten().take(50).map(|(k, v)| (k.clone(), v.as_str().map(|s| s.chars().take(2000).collect()))).collect();
                if changes.is_empty() {
                    return Err("set_metadata needs properties: {title, author, subject, keywords, creator or any key: value}".into());
                }
                self.apply(Op::SetMetadata { changes, clear: false, strip_xmp: false })?;
                Ok(json!({"metadata": edit::get_metadata(self.d, false)}))
            }
            "outline" => {
                let mut left = 2000;
                Ok(json!({"outline": outline_json(&outline::read(self.d), &mut left)}))
            }
            "set_outline" => {
                let items = self.a.get("items").and_then(Value::as_array).ok_or("set_outline needs items: [{title, page, children}]")?;
                let mut left = 2000;
                let entries = entries(items, self.n(), &mut left, 0)?;
                self.apply(Op::SetOutline { items: entries })?;
                Ok(json!({"entries": 2000 - left}))
            }
            "attachments" | "extract_attachment" => {
                let bytes = if self.d.history().is_empty() { self.d.source(0).bytes.clone() } else { Arc::new(Bytes::Owned(self.d.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).map_err(|e| e.to_string())?)) };
                let pw = self.host.password();
                let insp = reader_ops::inspect::Inspector::open(bytes, pw.as_deref()).map_err(|e| e.to_string())?;
                if op == "attachments" {
                    return Ok(json!({"attachments": insp.attachments()}));
                }
                let index = self.a.get("index").and_then(Value::as_u64).ok_or("extract_attachment needs index, from attachments")? as usize;
                let to = self.new_file(op)?;
                let data = insp.attachment_bytes(index).map_err(|e| e.to_string())?;
                write_new(&to, &data)?;
                Ok(json!({"written": to.display().to_string(), "bytes": data.len()}))
            }
            "ocr" => {
                let view = self.view()?;
                let pages = match self.str("pages") {
                    Some(spec) => parse_pages(spec, self.n())?,
                    None => (0..self.n()).filter(|&p| view.text_page(p).is_ok_and(|t| t.text().trim().is_empty())).collect(),
                };
                if pages.len() > MAX_PAGES {
                    return Err(format!("ocr covers at most {MAX_PAGES} pages a call; give pages"));
                }
                let langs: Vec<String> = self.a.get("languages").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).take(8).map(str::to_string).collect();
                let engine = reader_core::OcrEngine::platform_default(None, langs, false).map_err(|e| format!("no text recognition here: {}", e.message))?;
                let mut done = Vec::new();
                for p in pages {
                    let ocr = view.recognize(p, &engine, reader_core::OcrParams { force: true, dpi: 300.0 }, &CancelToken::new()).map_err(|e| format!("page {}: {e}", p + 1))?;
                    let words: Vec<edit::LayerWord> = ocr.lines.iter().flat_map(|l| &l.words).map(|w| edit::LayerWord { text: w.text.clone(), quad: w.quad.points.map(|pt| [pt.x as f64, pt.y as f64]) }).collect();
                    let n = words.len();
                    if n > 0 {
                        self.apply(Op::AddTextLayer { page: p, words })?;
                    }
                    done.push(json!({"page": p + 1, "words": n}));
                }
                Ok(json!({"recognised": done}))
            }
            _ => unreachable!(),
        }
    }

    // ---- export ----

    fn export(&mut self, op: &str) -> Result<Value, String> {
        match op {
            "compress" => {
                let to = self.new_file(op)?;
                let mut copy = self.d.clone();
                let (dpi, quality) = match self.str("level").unwrap_or("lossless") {
                    "lossless" => (0.0, 0),
                    "balanced" => (150.0, 75),
                    "smallest" => (72.0, 60),
                    l => return Err(format!("no level {l}: lossless, balanced or smallest")),
                };
                let mut images = 0;
                if dpi > 0.0 {
                    let bytes = copy.source(0).bytes.clone();
                    let insp = reader_ops::inspect::Inspector::open(bytes.clone(), self.host.password().as_deref()).map_err(|e| e.to_string())?;
                    images = edit::compress::recompress_images(&insp, &bytes, &mut copy, dpi, quality, 0).map_err(|e| e.to_string())?.0;
                }
                let mut o = edit::compress::options();
                o.encrypt = reader_ops::pdf::crypt::kept(copy.source(0)).map_err(|e| e.to_string())?;
                let r = copy.save(&to, false, &o).map_err(|e| e.to_string())?;
                Ok(json!({"written": to.display().to_string(), "bytes": r.bytes, "images_recompressed": images}))
            }
            "encrypt" | "decrypt" => {
                let to = self.new_file(op)?;
                let enc = if op == "encrypt" {
                    let pw = self.need_str("password", op)?;
                    Some(edit::EncryptOptions { user_password: pw.into(), owner_password: pw.into(), method: edit::Method::Aes256, print: true, print_high_quality: true, modify: true, copy: true, annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true })
                } else {
                    None
                };
                let r = self.save_copy(self.d, &to, Some(enc))?;
                Ok(json!({"written": to.display().to_string(), "bytes": r.bytes}))
            }
            "repair" => {
                let to = self.new_file(op)?;
                let damage = edit::repair::check(self.d);
                let r = edit::repair::write(self.d, &to, false).map_err(|e| e.to_string())?;
                Ok(json!({"written": to.display().to_string(), "bytes": r.bytes, "damage": damage}))
            }
            "convert" => {
                let to = self.new_file(op)?;
                let pages = self.pages_arg("pages", op, true)?;
                let format = match self.str("format") {
                    None | Some("markdown") => Some(reader_export::Format::Markdown),
                    Some("text") => Some(reader_export::Format::Text),
                    Some("docx") => Some(reader_export::Format::Docx),
                    Some("xlsx") => Some(reader_export::Format::Xlsx),
                    Some("json") => None,
                    Some(f) => return Err(format!("export's format is markdown, text, docx, xlsx or json, not {f}")),
                };
                let opts = reader_export::Options {
                    format: format.unwrap_or_default(),
                    text_mode: match self.str("text_mode") {
                        None | Some("paragraphs") => reader_export::TextMode::Paragraphs,
                        Some("lines") => reader_export::TextMode::Lines,
                        Some("layout") => reader_export::TextMode::Layout,
                        Some(m) => return Err(format!("text_mode is paragraphs, lines or layout, not {m}")),
                    },
                    page_breaks: self.bool("page_breaks").unwrap_or(false),
                    page_markers: self.bool("page_markers").unwrap_or(false),
                    front_matter: self.bool("front_matter").unwrap_or(false),
                    keep_furniture: self.bool("keep_furniture").unwrap_or(false),
                    tables: match self.str("tables") {
                        None | Some("auto") => reader_export::Tables::Auto,
                        Some("lattice") => reader_export::Tables::Lattice,
                        Some("stream") => reader_export::Tables::Stream,
                        Some("none") => reader_export::Tables::None,
                        Some(t) => return Err(format!("tables is auto, lattice, stream or none, not {t}")),
                    },
                    sheets: match self.str("sheets") {
                        None | Some("table") => reader_export::Sheets::Table,
                        Some("page") => reader_export::Sheets::Page,
                        Some("document") => reader_export::Sheets::Document,
                        Some(s) => return Err(format!("sheets is table, page or document, not {s}")),
                    },
                    ..Default::default()
                };
                let view = self.view()?;
                let cancel = CancelToken::new();
                let mut out = Vec::new();
                let mut images = (Vec::new(), Vec::new());
                match format {
                    // Markdown's figures saved in a folder (images_dir, else NAME_images beside it).
                    Some(reader_export::Format::Markdown) if self.bool("images") == Some(true) || self.str("images_dir").is_some() => {
                        let base = to.parent().unwrap_or(Path::new(""));
                        let dir = match self.str("images_dir") {
                            Some(d) => self.host.path(d, true)?,
                            None => self.host.path(&base.join(format!("{}_images", to.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default())).to_string_lossy(), true)?,
                        };
                        let href = dir.strip_prefix(base).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| dir.to_string_lossy().into_owned());
                        let bytes = if self.d.history().is_empty() { self.d.source(0).bytes.clone() } else { Arc::new(Bytes::Owned(self.d.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).map_err(|e| e.to_string())?)) };
                        let insp = reader_ops::inspect::Inspector::open(bytes, self.host.password().as_deref()).map_err(|e| e.to_string())?;
                        let files = reader_export::files::ImageFiles::new(&insp, &dir, &href);
                        let r = reader_export::export(&view, &pages, &opts, Some(&files), &cancel, &mut out).map_err(|e| e.to_string())?;
                        images = (r.images, files.errors());
                    }
                    Some(_) => {
                        reader_export::export(&view, &pages, &opts, None, &cancel, &mut out).map_err(|e| e.to_string())?;
                    }
                    // The flow, the document measured from a sample of its pages as reading mode's is.
                    None => {
                        if pages.windows(2).any(|w| w[1] != w[0] + 1) {
                            return Err("export as json takes a run of pages (\"5-9\")".into());
                        }
                        let pass = reader_export::Pass::sample(&view, &cancel).map_err(|e| e.to_string())?;
                        let flow = reader_export::flow(&view, &pages, &pass, &cancel).map_err(|e| e.to_string())?;
                        out = serde_json::to_vec(&flow.to_json()).map_err(|e| e.to_string())?;
                    }
                }
                write_new(&to, &out)?;
                let mut reply = json!({"written": to.display().to_string(), "bytes": out.len()});
                if !images.0.is_empty() || !images.1.is_empty() {
                    reply["images"] = json!(images.0);
                    if !images.1.is_empty() {
                        reply["image_errors"] = json!(images.1);
                    }
                }
                Ok(reply)
            }
            "print_pdf" => {
                let to = self.new_file(op)?;
                let pages = self.pages_arg("pages", op, true)?;
                let o = reader_ops::print::PrintOptions { pages, markups: self.bool("markups").unwrap_or(true), ..reader_ops::print::PrintOptions::all(0) };
                reader_ops::print::print_document(self.d, &o, &to).map_err(|e| e.to_string())?;
                Ok(json!({"written": to.display().to_string()}))
            }
            _ => unreachable!(),
        }
    }
}

// ---- Values ----

/// `1-3,5`, `4-` or `all` as 0-based pages under `n`.
pub fn parse_pages(spec: &str, n: usize) -> Result<Vec<usize>, String> {
    if spec.trim().eq_ignore_ascii_case("all") {
        return Ok((0..n).collect());
    }
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let a: usize = a.trim().parse().map_err(|_| format!("not a page range: {part}"))?;
        let b: usize = if b.trim().is_empty() { n } else { b.trim().parse().map_err(|_| format!("not a page range: {part}"))? };
        if a == 0 || a > b || b > n {
            return Err(format!("pages are 1 to {n}: {part}"));
        }
        out.extend((a - 1..b).filter(|p| !out.contains(p)).collect::<Vec<_>>());
        if out.len() > 100_000 {
            break;
        }
    }
    if out.is_empty() {
        return Err(format!("no pages in {spec:?}"));
    }
    Ok(out)
}

fn rect(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array()?;
    let n = |i: usize| a.get(i)?.as_f64().filter(|x| x.is_finite());
    let r = [n(0)?, n(1)?, n(2)?, n(3)?];
    Some([r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])])
}

fn point(v: &Value) -> Option<[f64; 2]> {
    let a = v.as_array()?;
    Some([a.first()?.as_f64().filter(|x| x.is_finite())?, a.get(1)?.as_f64().filter(|x| x.is_finite())?])
}

fn round4(r: [f64; 4]) -> [f64; 4] {
    r.map(|x| (x * 100.0).round() / 100.0)
}

fn rect64(r: &reader_core::Rect) -> [f64; 4] {
    [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]
}

/// A match a call names: its page and its characters there (caret positions), and its rects.
struct Found {
    page: usize,
    start: usize,
    end: usize,
    rects: Vec<[f64; 4]>,
}

/// Every match of `q` on `pages`, in page order (pages without any left out).
fn find_all(view: &Document, q: &Query, mut pages: Vec<usize>) -> Result<Vec<PageMatches>, String> {
    pages.sort_unstable();
    let req = FindRequest { pages: Some(pages), max_matches: usize::MAX, build_index: false, ..FindRequest::new(q.clone()) };
    let mut out = Vec::new();
    view.find(&req, &CancelToken::new(), |e| {
        if let FindEvent::Page(pm) = e
            && pm.count > 0
        {
            out.push(pm);
        }
        true
    })
    .map_err(|e| e.to_string())?;
    Ok(out)
}

/// What match ids are bound to where the host has no revision: the file's bytes, and the edits
/// made to them so far.
pub fn revision_of(d: &EditDoc) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let bytes: &[u8] = (*d.source(0).bytes).as_ref();
    bytes.hash(&mut h);
    (d.history().len(), d.source_count()).hash(&mut h);
    h.finish()
}

fn fold(r: u64) -> u32 {
    (r ^ (r >> 32)) as u32
}

/// A match's id: the revision it's of, its page and its characters there. Opaque to agents.
fn match_id(rev: u32, page: usize, start: usize, end: usize) -> String {
    format!("{rev:08x}.{}.{start}.{end}", page + 1)
}

/// The id find gives the match at characters `r` of `page`, in the document at the host's
/// revision `rev`: for an app acting on a match it shows.
pub fn id_of(rev: u64, page: usize, r: std::ops::Range<usize>) -> String {
    match_id(fold(rev), page, r.start, r.end)
}

/// Match `id` (from find) in `view`, the document at revision `rev` ([`revision_of`] where the
/// host has none): its page and characters there; refused when it's of another revision.
pub fn match_of(view: &Document, rev: u64, id: &str) -> Result<(usize, std::ops::Range<usize>), String> {
    resolve(view, fold(rev), id)
}

fn resolve(view: &Document, rev: u32, id: &str) -> Result<(usize, std::ops::Range<usize>), String> {
    let bad = || format!("{id:?} isn't a match id; ids come from find");
    let (r, page, start, end) = parse_id(id).ok_or_else(bad)?;
    if r != rev {
        return Err("those match ids are from before the document changed; find again for its matches now".into());
    }
    let tp = view.text_page(page).map_err(|_| bad())?;
    if end > tp.chars.len() {
        return Err(bad());
    }
    Ok((page, start..end))
}

fn parse_id(id: &str) -> Option<(u32, usize, usize, usize)> {
    let mut it = id.split('.');
    let rev = u32::from_str_radix(it.next()?, 16).ok()?;
    let page = it.next()?.parse::<usize>().ok()?.checked_sub(1)?;
    let (start, end) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    (it.next().is_none() && start < end).then_some((rev, page, start, end))
}

/// A match to replace, with its text and its id.
type Named<'a> = (&'a Found, String, String);

/// Byte ranges of a run's text to replace, each with its match's id.
type Spans = Vec<(usize, usize, String)>;

/// What an edit replaced: how many matches, those refused (id, kind, why), and how it was set.
type Edited = (usize, Vec<(String, &'static str, String)>, Option<text::Setting>);

/// Whether another run follows `run` on its line, close enough to be the line's next words.
fn followed(runs: &[text::Run], run: &text::Run) -> bool {
    let r = run.rect;
    runs.iter().any(|x| {
        let v = x.rect[3].min(r[3]) - x.rect[1].max(r[1]);
        x.index != run.index && !x.text.trim().is_empty() && v > 0.5 * (x.rect[3] - x.rect[1]).min(r[3] - r[1]) && x.rect[0] >= r[2] - 1.0 && x.rect[0] < r[2] + 3.0 * run.size.max(1.0)
    })
}

/// The run holding all of a match (its `rects`, its text `t`), and where `t` starts in its text;
/// else why it can't be replaced there, with its kind (replace's answer).
fn run_of<'a>(runs: &'a [text::Run], rects: &[[f64; 4]], t: &str) -> Result<(&'a text::Run, usize), (&'static str, String)> {
    let [r] = rects else { return Err(("lines", "it runs over more than one line".into())) };
    let on = |a: &[f64; 4]| {
        let v = a[3].min(r[3]) - a[1].max(r[1]);
        let h = a[2].min(r[2]) - a[0].max(r[0]);
        v > 0.5 * (a[3] - a[1]).min(r[3] - r[1]) && h > 0.0
    };
    let under: Vec<&text::Run> = runs.iter().filter(|x| !x.text.trim().is_empty() && on(&x.rect)).collect();
    let Some(run) = under.iter().copied().find(|x| x.text.contains(t)) else {
        return Err(match under.len() {
            0 => ("other", "no text run of the page's content holds it (it may be an OCR layer's or a form's)".into()),
            1 => ("other", "its run's text reads differently from the page's text there".into()),
            n => ("styles", format!("it runs over {n} text runs; content edit_text changes them one at a time")),
        });
    };
    if let Some(why) = &run.blocked {
        return Err(("text", why.clone()));
    }
    // Where in the run: the occurrence nearest the match's left edge, the run's glyphs taken as
    // evenly spaced.
    let chars = run.text.chars().count().max(1) as f64;
    let x = |at: usize| run.rect[0] + (run.rect[2] - run.rect[0]) * run.text[..at].chars().count() as f64 / chars;
    let at = run.text.match_indices(t).map(|(i, _)| i).min_by(|a, b| (x(*a) - r[0]).abs().total_cmp(&(x(*b) - r[0]).abs())).unwrap_or(0);
    Ok((run, at))
}

/// An annotation's id: its object (`"12 0"`), marked when it's new since the file was opened or
/// came from an inserted file.
fn ref_id(r: Ref) -> String {
    match r.src {
        0 => format!("{} {}", r.num, r.gn),
        u16::MAX => format!("{} {} new", r.num, r.gn),
        s => format!("{} {} @{s}", r.num, r.gn),
    }
}

/// A colour by name or `#rrggbb`, RGB 0..1.
pub fn colour(c: &str) -> Result<[f64; 3], String> {
    let named = match c.to_ascii_lowercase().as_str() {
        "yellow" => Some([1.0, 0.85, 0.2]),
        "green" => Some([0.2, 0.65, 0.3]),
        "blue" => Some([0.15, 0.4, 0.9]),
        "purple" => Some([0.55, 0.3, 0.8]),
        "red" => Some([0.85, 0.15, 0.1]),
        "black" => Some([0.0, 0.0, 0.0]),
        "white" => Some([1.0, 1.0, 1.0]),
        "gray" | "grey" => Some([0.5, 0.5, 0.5]),
        _ => None,
    };
    if let Some(n) = named {
        return Ok(n);
    }
    let h = c.strip_prefix('#').filter(|h| h.len() == 6 && h.bytes().all(|b| b.is_ascii_hexdigit())).ok_or_else(|| format!("no colour {c:?}: yellow, green, blue, purple, red, black, or #rrggbb"))?;
    let v = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0) as f64 / 255.0;
    Ok([v(0), v(2), v(4)])
}

fn hex(c: [f64; 3]) -> String {
    let b = c.map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    format!("#{:02x}{:02x}{:02x}", b[0], b[1], b[2])
}

/// Paper by name, or `WxH` in points.
fn paper(s: &str) -> Result<[f64; 2], String> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "a3" => [841.89, 1190.55],
        "a4" => [595.28, 841.89],
        "a5" => [419.53, 595.28],
        "letter" => [612.0, 792.0],
        "legal" => [612.0, 1008.0],
        other => {
            let (w, h) = other.split_once('x').ok_or_else(|| format!("no size {s}: a4, letter, legal, a3, a5 or WxH in points"))?;
            let p = |x: &str| x.trim().parse::<f64>().ok().filter(|v| (36.0..=14_400.0).contains(v));
            [p(w).ok_or("a page is 36 to 14400 points a side")?, p(h).ok_or("a page is 36 to 14400 points a side")?]
        }
    })
}

/// A one-page PDF with nothing on its page.
fn blank_pdf([w, h]: [f64; 2]) -> Vec<u8> {
    let objs = ["<</Type/Catalog/Pages 2 0 R>>".to_string(), "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(), format!("<</Type/Page/Parent 2 0 R/MediaBox[0 0 {w:.2} {h:.2}]/Resources<<>>>>")];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut at = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        at.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in at {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// A new file with `data`, never over one that's there.
fn write_new(to: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut f = std::fs::File::create_new(to).map_err(|e| format!("{}: {e}", to.display()))?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| {
        let _ = std::fs::remove_file(to);
        format!("{}: {e}", to.display())
    })
}

fn field_json(f: &forms::FormField) -> Value {
    let kind = match &f.kind {
        forms::Kind::Text { multiline: true, .. } => "text (multiline)",
        forms::Kind::Text { .. } => "text",
        forms::Kind::Check => "check",
        forms::Kind::Radio => "radio",
        forms::Kind::Combo { .. } => "choice",
        forms::Kind::List { multi: true } => "list (several)",
        forms::Kind::List { .. } => "list",
        forms::Kind::Other => "other",
    };
    let value = match &f.value {
        forms::Value::Text(t) => json!(t),
        forms::Value::On(o) => json!(o),
        forms::Value::Choice(c) => json!(c),
    };
    let mut v = json!({"name": f.name, "kind": kind, "value": value, "widgets": f.widgets.iter().map(|w| {
        let mut v = json!({"page": w.page.map(|p| p + 1), "rect": round4(w.rect)});
        if let Some(on) = &w.on {
            v["on"] = json!(on);
        }
        v
    }).collect::<Vec<_>>()});
    if let Some(l) = &f.label {
        v["label"] = json!(l);
    }
    if !f.options.is_empty() {
        v["options"] = json!(f.options.iter().map(|(e, t)| json!({"value": e, "text": t})).collect::<Vec<_>>());
    }
    if f.read_only {
        v["read_only"] = json!(true);
    }
    v
}

/// What `fill` was given, as the field takes it.
fn field_value(f: &forms::FormField, v: &Value) -> Result<forms::Value, String> {
    let bad = |want: &str| format!("{} takes {want}", f.name);
    Ok(match &f.kind {
        forms::Kind::Text { .. } => forms::Value::Text(v.as_str().map(str::to_string).or_else(|| v.as_f64().map(|n| n.to_string())).ok_or_else(|| bad("a string"))?.chars().take(10_000).collect()),
        forms::Kind::Check => match v {
            Value::Bool(false) | Value::Null => forms::Value::On(None),
            Value::Bool(true) => forms::Value::On(Some(f.widgets.iter().find_map(|w| w.on.clone()).unwrap_or_else(|| "Yes".into()))),
            Value::String(s) => forms::Value::On(Some(s.clone())),
            _ => return Err(bad("true or false")),
        },
        forms::Kind::Radio => match v {
            Value::Null | Value::Bool(false) => forms::Value::On(None),
            Value::String(s) if f.widgets.iter().any(|w| w.on.as_deref() == Some(s)) => forms::Value::On(Some(s.clone())),
            _ => return Err(bad(&format!("one of {}", f.widgets.iter().filter_map(|w| w.on.clone()).collect::<Vec<_>>().join(", ")))),
        },
        forms::Kind::Combo { .. } | forms::Kind::List { .. } => {
            let list: Vec<String> = match v {
                Value::String(s) => vec![s.clone()],
                Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                _ => return Err(bad("a choice's value, or a list of them")),
            };
            if !f.options.is_empty() && matches!(f.kind, forms::Kind::List { .. }) && list.iter().any(|c| !f.options.iter().any(|(e, _)| e == c)) {
                return Err(bad(&format!("values among {}", f.options.iter().map(|(e, _)| e.as_str()).collect::<Vec<_>>().join(", "))));
            }
            forms::Value::Choice(list)
        }
        forms::Kind::Other => return Err(format!("{} is a button or a signature field: it isn't filled", f.name)),
    })
}

fn outline_json(items: &[outline::Entry], left: &mut usize) -> Vec<Value> {
    let mut out = Vec::new();
    for e in items {
        if *left == 0 {
            break;
        }
        *left -= 1;
        let mut v = json!({"title": e.title, "page": e.target.page().map(|p| p + 1)});
        if let outline::Target::Uri(u) = &e.target {
            v["uri"] = json!(u);
        }
        if !e.children.is_empty() {
            v["children"] = json!(outline_json(&e.children, left));
        }
        out.push(v);
    }
    out
}

fn entries(items: &[Value], n: usize, left: &mut usize, depth: usize) -> Result<Vec<outline::Entry>, String> {
    if depth > 16 {
        return Err("the outline nests at most 16 deep".into());
    }
    let mut out = Vec::new();
    for it in items {
        if *left == 0 {
            return Err("the outline has at most 2000 entries".into());
        }
        *left -= 1;
        let title = it.get("title").and_then(Value::as_str).ok_or("each entry needs title")?.chars().take(500).collect();
        let page = it.get("page").and_then(Value::as_u64).map(|p| p as usize);
        let target = match page {
            Some(p) if p >= 1 && p <= n => outline::Target::Page(outline::View { page: p - 1, left: None, top: None, zoom: None }),
            Some(p) => return Err(format!("page {p} isn't in the document ({n} pages)")),
            None => outline::Target::None,
        };
        let children = entries(it.get("children").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]), n, left, depth + 1)?;
        out.push(outline::Entry { title, target, open: false, children, style: Vec::new(), id: None });
    }
    Ok(out)
}
