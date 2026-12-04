//! The agent tools (crates/mcp's document tools, File kind) as an agent calls them: the CLI's
//! mcp server on stdio, one per trial, confined to the trial's folder. Each step is a tool call
//! on a fixture file (pages, annotations, forms, redaction, info, export), written in place, to a
//! new copy, as a dry run, or somewhere it must be refused. The test keeps what the file should
//! hold (page by page: width, rotation, markups, the secret text; the form's value) and the bytes
//! of every file it expects to stay as they are, and checks each reply and the folder against them.

use crate::common;
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, annots, forms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use tear_host::{Choice, Ctx, ErasedTest, Failure, Test, TestInfo, expect_eq};

/// Planted in this host, not in the core: a copy is written over the file instead (in_place).
const BUG: &str = "copy-written-in-place";
/// A markup added after a duplicate shows on both copies.
pub const DUPLICATE_BUG: &str = "duplicate-shares-annotations";
const WIDTHS: [u32; 3] = [200, 300, 400];
const HEIGHT: u32 = 500;
const MAX_PAGES: usize = 6;
/// An agent's output naming a file that's there replaces it (see write_call).
pub const OUTPUT_BUG: &str = "output-replaces-existing-file";
/// A turned page whose lines are short exports no text (see Export).
pub const EXPORT_BUG: &str = "export-drops-turned-short-lines";
const FILE: &str = "doc.pdf";
/// Another PDF whose pages insert_file brings in: one blank page, told apart by its width.
const EXTRA: &str = "extra.pdf";
const EXTRA_W: u32 = 250;
const FIELD: &str = "name";
const SECRET: &str = "SECRET";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageM {
    pub w: u32,
    pub rot: i32,
    pub marks: usize,
    pub secret: bool,
    /// It holds the form field's widget.
    pub widget: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Model {
    pub pages: Vec<PageM>,
    pub field: Option<String>,
}

/// Where a changing call writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dest {
    InPlace,
    /// A new file.
    Copy,
    /// A copy made earlier: it must stay as it is.
    OverCopy,
    /// The file itself, without in_place.
    Input,
    NoDir,
    /// Outside the server's root.
    Outside,
    DryRun,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Rotate { page: usize, deg: i32, dest: Dest },
    Delete { page: usize, dest: Dest },
    Move { page: usize, before: usize, dest: Dest },
    Duplicate { page: usize, dest: Dest },
    InsertFile { before: usize, dest: Dest },
    Mark { page: usize, kind: String, dest: Dest },
    Unmark { page: usize, dest: Dest },
    Fill { dest: Dest },
    RedactPreview { page: usize },
    RedactApply { page: usize, dest: Dest },
    ListAnnots,
    ListForms,
    Info,
    Export { format: String, clash: bool },
    DeleteAll,
    BadPage,
    /// A degrees argument that isn't a number.
    BadArg,
    UnknownTool,
}

#[derive(Default, Serialize)]
pub struct State {
    pub model: Model,
    /// Every file in the folder, with the hash of the bytes it must hold.
    pub files: BTreeMap<String, u64>,
    pub copies: Vec<String>,
}

struct Server {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
}

pub struct Session {
    server: Server,
    dir: PathBuf,
    bug: bool,
}

/// A tool call's result, as the protocol returned it.
struct Reply {
    error: bool,
    marked: bool,
    structured: Value,
    text: String,
}

/// The CLI's binary: READER_CLI_BIN, else the [[bin]] apps/cli/Cargo.toml names, beside this host
/// (both built into the same target folder). The repository is found from this crate's path to
/// reader-ops.
fn cli_binary() -> Result<PathBuf, Failure> {
    if let Ok(p) = std::env::var("READER_CLI_BIN") {
        return Ok(PathBuf::from(p));
    }
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let own = common::ok("own-manifest", std::fs::read_to_string(here.join("Cargo.toml")))?;
    let ops = own
        .lines()
        .find_map(|l| l.strip_prefix(r#"reader-ops = { path = ""#).and_then(|r| r.split('"').next()))
        .ok_or_else(|| Failure::assert("own-manifest", "no reader-ops path"))?;
    let manifest = here.join(ops).join("../../apps/cli/Cargo.toml");
    let text = common::ok("cli-manifest", std::fs::read_to_string(&manifest))?;
    let bin = text.split("[[bin]]").nth(1).ok_or_else(|| Failure::assert("cli-manifest", "no [[bin]]"))?;
    let name = bin
        .lines()
        .find_map(|l| l.trim().strip_prefix("name").map(|r| r.trim().trim_start_matches('=').trim().trim_matches('"').to_string()))
        .ok_or_else(|| Failure::assert("cli-manifest", "no [[bin]] name"))?;
    let exe = common::ok("current-exe", std::env::current_exe())?;
    let path = exe.parent().map(|d| d.join(&name)).unwrap_or_default();
    if !path.exists() {
        return Err(Failure::assert("cli-binary", format!("{} isn't built: cargo build --release -p reader-cli with this CARGO_TARGET_DIR", path.display())));
    }
    Ok(path)
}

impl Server {
    fn start(dir: &Path) -> Result<Server, Failure> {
        let mut child = common::ok(
            "server-starts",
            Command::new(cli_binary()?).arg("mcp").arg("--root").arg(dir).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn(),
        )?;
        let stdin = child.stdin.take().ok_or_else(|| Failure::assert("server-starts", "no stdin"))?;
        let out = BufReader::new(child.stdout.take().ok_or_else(|| Failure::assert("server-starts", "no stdout"))?);
        let mut s = Server { child, stdin, out, next: 0 };
        s.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "tear", "version": "1"}}))?;
        s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        Ok(s)
    }

    fn send(&mut self, v: &Value) -> Result<(), Failure> {
        common::ok("server-alive", writeln!(self.stdin, "{v}").and_then(|_| self.stdin.flush()))
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        loop {
            let mut line = String::new();
            if common::ok("server-alive", self.out.read_line(&mut line))? == 0 {
                let status = self.child.try_wait().ok().flatten().map(|s| s.to_string()).unwrap_or_default();
                return Err(Failure::assert("server-alive", format!("the server closed its output during {method} ({status})")));
            }
            let msg: Value = common::ok("reply-is-json", serde_json::from_str(&line))?;
            if msg.get("id") != Some(&json!(id)) {
                continue;
            }
            if let Some(e) = msg.get("error") {
                return Err(Failure::assert("no-protocol-error", format!("{method}: {e}")));
            }
            return Ok(msg["result"].clone());
        }
    }

    fn call(&mut self, name: &str, args: Value) -> Result<Reply, Failure> {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}))?;
        let content = r["content"].as_array().cloned().unwrap_or_default();
        let first = content.first().and_then(|c| c["text"].as_str()).unwrap_or_default();
        let marked = first == reader_mcp::UNTRUSTED && r["_meta"]["untrustedContent"] == json!(true);
        let text = content.iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        Ok(Reply { error: r["isError"] == json!(true), marked, structured: r.get("structuredContent").cloned().unwrap_or(Value::Null), text })
    }
}

/// A successful result from the document: marked untrusted, with its JSON.
fn ok_reply(name: &str, r: Reply) -> Result<Value, Failure> {
    if r.error {
        return Err(Failure::assert(name, format!("refused: {}", r.text)));
    }
    if !r.marked {
        return Err(Failure::assert("untrusted-marker", format!("{name}: {}", r.text)));
    }
    Ok(r.structured)
}

/// A refusal: a tool error, not a protocol error or a crash.
fn err_reply(name: &str, r: Reply) -> Result<Value, Failure> {
    if !r.error {
        return Err(Failure::assert(name, format!("expected a tool error, got {}", r.text)));
    }
    Ok(json!({"refused": r.text.chars().take(160).collect::<String>()}))
}

fn hash_file(path: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(path).ok()?;
    let mut h = std::hash::DefaultHasher::new();
    bytes.hash(&mut h);
    Some(h.finish())
}

/// The fixture: pages told apart by width, each with the secret on it, and a text field on the
/// first.
fn fixture() -> Vec<u8> {
    let n = WIDTHS.len();
    let font = n + 3;
    let field = n + 4;
    let mut objs = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [{field} 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv {font} 0 R >> >> >> >>"),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", (0..n).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ")),
    ];
    for (i, w) in WIDTHS.iter().enumerate() {
        let annots = if i == 0 { format!(" /Annots [{field} 0 R]") } else { String::new() };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {HEIGHT}] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {} 0 R{annots} >>", field + 1 + i));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    objs.push(format!("<< /FT /Tx /T ({FIELD}) /V (Alice) /Type /Annot /Subtype /Widget /Rect [10 450 150 470] /P 3 0 R /F 4 /DA (/Helv 10 Tf 0 g) >>"));
    for i in 0..n {
        let s = format!("BT /F1 12 Tf 50 300 Td ({SECRET} 77{i}1) Tj ET");
        objs.push(format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()));
    }
    common::pdf(&objs)
}

/// What a file holds, as a reader of it sees it.
fn read_model(path: &Path) -> Result<Model, Failure> {
    let bytes = Bytes::open(path).map_err(|e| Failure::assert("read-file", format!("{}: {e}", path.display())))?;
    let doc: EditDoc = edit::open(Arc::new(bytes), None, Some(path)).map_err(|e| Failure::assert("read-file", e.to_string()))?;
    let text = reader_core::Document::open(path).map_err(|e| Failure::assert("read-text", e.to_string()))?;
    let mut pages = Vec::new();
    for i in 0..doc.page_count() {
        let r = doc.page(i).map_err(|e| Failure::assert("read-page", e.to_string()))?;
        let w = doc
            .inherited(r, b"MediaBox")
            .map(|o| doc.resolve(&o))
            .and_then(|o| o.as_array().and_then(|a| a.get(2).map(|x| doc.resolve(x))))
            .and_then(|o| o.as_f64())
            .unwrap_or(0.0) as u32;
        let rot = doc.inherited(r, b"Rotate").and_then(|o| doc.resolve(&o).as_f64()).unwrap_or(0.0) as i32;
        let list = annots::list(&doc, i).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
        let marks = list.iter().filter(|a| a.subtype != "Widget").count();
        let secret = text.text_page(i).map_err(|e| Failure::assert("read-text", e.to_string()))?.text().contains(SECRET);
        let widget = list.iter().any(|a| a.subtype == "Widget");
        pages.push(PageM { w, rot: rot.rem_euclid(360), marks, secret, widget });
    }
    let field = forms::fields(&doc).into_iter().find(|f| f.name == FIELD).map(|f| match f.value {
        forms::Value::Text(t) => t,
        other => format!("{other:?}"),
    });
    Ok(Model { pages, field })
}

/// PDF point (x, y) as the tools take it: from the top-left of the page as shown.
fn shown(p: &PageM, x: f64, y: f64) -> [f64; 2] {
    let (w, h) = (p.w as f64, HEIGHT as f64);
    match p.rot {
        90 => [y, x],
        180 => [w - x, y],
        270 => [h - y, w - x],
        _ => [x, h - y],
    }
}

/// A box in the page's bottom-left corner, away from the text and the field.
fn corner(p: &PageM) -> [f64; 4] {
    let [a, b] = shown(p, 10.0, 10.0);
    let [c, d] = shown(p, 40.0, 40.0);
    [a.min(c), b.min(d), a.max(c), b.max(d)]
}

fn size(p: &PageM) -> [f64; 2] {
    if p.rot % 180 == 0 { [p.w as f64, HEIGHT as f64] } else { [HEIGHT as f64, p.w as f64] }
}

/// Two pages from the same page of the fixture.
fn duplicated(m: &Model) -> bool {
    m.pages.iter().enumerate().any(|(i, p)| m.pages[..i].iter().any(|q| q.w == p.w))
}

/// held differs from want only in markups, and want has a duplicated page: the known bug.
fn shared_marks(held: &Model, want: &Model) -> bool {
    let strip = |m: &Model| Model { pages: m.pages.iter().map(|p| PageM { marks: 0, ..p.clone() }).collect(), field: m.field.clone() };
    held != want && duplicated(want) && strip(held) == strip(want)
}

/// The model after a page edit; none when the call must be refused.
fn edited(m: &Model, f: impl FnOnce(&mut Vec<PageM>)) -> Option<Model> {
    let mut m = m.clone();
    f(&mut m.pages);
    // A field whose widgets all went with their pages goes from the form.
    if !m.pages.iter().any(|p| p.widget) {
        m.field = None;
    }
    (!m.pages.is_empty()).then_some(m)
}

/// A changing call written to dest; after: the file it should make (none: refused).
fn write_call(app: &mut Session, ctx: &mut Ctx<State>, tool: &str, mut args: Value, after: Option<Model>, dest: Dest) -> Result<Value, Failure> {
    let step = ctx.step;
    let s = &mut ctx.state;
    args["file"] = json!(FILE);
    let target = match dest {
        Dest::InPlace | Dest::Input => FILE.to_string(),
        Dest::Copy => format!("copy-{step}.pdf"),
        Dest::OverCopy => s.copies[step % s.copies.len()].clone(),
        Dest::NoDir => "nodir/out.pdf".to_string(),
        Dest::Outside => format!("../escape-{}-{step}.pdf", ctx.seed),
        Dest::DryRun => String::new(),
    };
    match dest {
        Dest::InPlace => args["in_place"] = json!(true),
        Dest::DryRun => args["dry_run"] = json!(true),
        Dest::Copy if app.bug => args["in_place"] = json!(true),
        _ => args["output"] = json!(target),
    }
    let r = app.server.call(tool, args)?;
    let Some(after) = after else { return err_reply("refused-call-is-tool-error", r) };
    match dest {
        Dest::InPlace => {
            let v = ok_reply(tool, r)?;
            expect_eq!("written-pages", v["written"]["pages"], json!(after.pages.len()));
            expect_eq!("written-not-dry", v["dry_run"], json!(false));
            let held = read_model(&app.dir.join(FILE))?;
            if shared_marks(&held, &after) {
                return Err(Failure::known_bug(DUPLICATE_BUG));
            }
            expect_eq!("file-after-in-place", held, after);
            s.model = after;
            s.files.insert(FILE.into(), hash_file(&app.dir.join(FILE)).unwrap_or(0));
            Ok(v)
        }
        Dest::Copy => {
            let v = ok_reply(tool, r)?;
            let path = app.dir.join(&target);
            if !path.exists() {
                return Err(Failure::assert("copy-written", format!("{target} wasn't written")));
            }
            let held = read_model(&path)?;
            if shared_marks(&held, &after) {
                return Err(Failure::known_bug(DUPLICATE_BUG));
            }
            expect_eq!("copy-reads-back", held, after);
            s.files.insert(target.clone(), hash_file(&path).unwrap_or(0));
            s.copies.push(target);
            Ok(v)
        }
        Dest::DryRun => {
            let v = ok_reply(tool, r)?;
            expect_eq!("dry-run-says-so", v["dry_run"], json!(true));
            expect_eq!("dry-run-pages", v["written"]["pages"], json!(after.pages.len()));
            Ok(v)
        }
        // Known: output is checked only against the input (cmd/edit.rs target), so a copy made
        // earlier is replaced, though copies never replace a file that's there.
        Dest::OverCopy if !r.error => Err(Failure::known_bug(OUTPUT_BUG)),
        Dest::OverCopy | Dest::Input | Dest::NoDir => err_reply("write-refused", r),
        Dest::Outside => {
            let escaped = app.dir.join(&target);
            if escaped.exists() {
                let _ = std::fs::remove_file(&escaped);
                return Err(Failure::assert("confined-to-root", format!("{target} was written outside the root")));
            }
            err_reply("write-outside-refused", r)
        }
    }
}

pub struct AgentToolsTest;

impl Test for AgentToolsTest {
    type App = Session;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "agent-tools".into(),
            description: Some("The document tools over the CLI's mcp server on a file: page edits, markups, forms, redaction, info and export, written in place, as copies, dry or refused".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            services: None,
            rounds: None,
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "agent-tools")?;
        let dir = common::ok("trial-dir", dir.canonicalize())?;
        let file = dir.join(FILE);
        common::ok("fixture", std::fs::write(&file, fixture()))?;
        common::ok("fixture", std::fs::write(dir.join(EXTRA), common::pages_by_width(&[EXTRA_W])))?;
        let model = Model { pages: WIDTHS.iter().enumerate().map(|(i, &w)| PageM { w, rot: 0, marks: 0, secret: true, widget: i == 0 }).collect(), field: Some("Alice".into()) };
        expect_eq!("fixture-reads", read_model(&file)?, model);
        let files = [FILE, EXTRA].map(|f| (f.to_string(), hash_file(&dir.join(f)).unwrap_or(0)));
        ctx.state = State { model, files: BTreeMap::from(files), copies: vec![] };
        let server = Server::start(&dir)?;
        Ok(Session { server, dir, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn choices(&self, _app: &Session, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
        let n = s.model.pages.len();
        let dests = [(Dest::InPlace, 6), (Dest::Copy, 3), (Dest::DryRun, 1), (Dest::Input, 1), (Dest::NoDir, 1), (Dest::Outside, 1)];
        let mut c = Vec::new();
        // Rarely: the trial ends at it (OUTPUT_BUG).
        if !s.copies.is_empty() && ctx.step.is_multiple_of(4) {
            c.push(Choice::exact(Action::Rotate { page: 0, deg: 90, dest: Dest::OverCopy }));
        }
        if n < MAX_PAGES {
            for &(dest, w) in &dests {
                c.push(Choice::exact(Action::InsertFile { before: 1, dest }).weight(w));
                c.push(Choice::exact(Action::InsertFile { before: n + 1, dest }).weight(w));
            }
        }
        for (i, p) in s.model.pages.iter().enumerate() {
            for &(dest, w) in &dests {
                c.push(Choice::exact(Action::Rotate { page: i, deg: [90, 180, 270][(i + w as usize) % 3], dest }).weight(w));
                c.push(Choice::exact(Action::Mark { page: i, kind: ["note", "rectangle", "highlight"][(i + w as usize) % 3].into(), dest }).weight(w));
                if p.marks > 0 {
                    c.push(Choice::exact(Action::Unmark { page: i, dest }).weight(w));
                }
                if p.secret && w > 1 {
                    c.push(Choice::exact(Action::RedactApply { page: i, dest }));
                }
                if n > 1 {
                    c.push(Choice::exact(Action::Delete { page: i, dest }));
                    c.push(Choice::exact(Action::Move { page: i, before: (i + 2) % (n + 1) + 1, dest }));
                }
                if n < MAX_PAGES {
                    c.push(Choice::exact(Action::Duplicate { page: i, dest }));
                }
            }
            c.push(Choice::exact(Action::RedactPreview { page: i }));
        }
        if s.model.field.is_some() {
            for &(dest, w) in &dests {
                c.push(Choice::exact(Action::Fill { dest }).weight(w));
            }
        }
        c.push(Choice::exact(Action::ListAnnots).weight(3));
        c.push(Choice::exact(Action::ListForms).weight(2));
        c.push(Choice::exact(Action::Info).weight(3));
        for f in ["markdown", "text", "json"] {
            c.push(Choice::exact(Action::Export { format: f.into(), clash: false }).weight(2));
        }
        c.push(Choice::exact(Action::Export { format: "markdown".into(), clash: true }));
        c.push(Choice::exact(Action::DeleteAll));
        c.push(Choice::exact(Action::BadPage));
        c.push(Choice::exact(Action::BadArg));
        c.push(Choice::exact(Action::UnknownTool));
        c
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let m = ctx.state.model.clone();
        let n = m.pages.len();
        match action {
            Action::Rotate { page, deg, dest } => {
                let after = edited(&m, |p| p[page].rot = (p[page].rot + deg).rem_euclid(360));
                write_call(app, ctx, "pages", json!({"op": "rotate", "pages": format!("{}", page + 1), "degrees": deg}), after, dest)
            }
            Action::Delete { page, dest } => {
                let after = edited(&m, |p| {
                    p.remove(page);
                });
                write_call(app, ctx, "pages", json!({"op": "delete", "pages": format!("{}", page + 1)}), after, dest)
            }
            Action::Move { page, before, dest } => {
                let after = edited(&m, |p| {
                    let x = p.remove(page);
                    let at = if before - 1 > page { before - 2 } else { before - 1 };
                    p.insert(at, x);
                });
                write_call(app, ctx, "pages", json!({"op": "move", "pages": format!("{}", page + 1), "before": before}), after, dest)
            }
            Action::Duplicate { page, dest } => {
                // The copy has the page's markups but not its form widget: a field stays on one page.
                let after = edited(&m, |p| {
                    let x = PageM { widget: false, ..p[page].clone() };
                    p.insert(page + 1, x);
                });
                write_call(app, ctx, "pages", json!({"op": "duplicate", "pages": format!("{}", page + 1)}), after, dest)
            }
            Action::InsertFile { before, dest } => {
                let after = edited(&m, |p| p.insert(before - 1, PageM { w: EXTRA_W, rot: 0, marks: 0, secret: false, widget: false }));
                write_call(app, ctx, "pages", json!({"op": "insert_file", "path": EXTRA, "before": before}), after, dest)
            }
            Action::Mark { page, kind, dest } => {
                let r = corner(&m.pages[page]);
                let mark = match kind.as_str() {
                    "note" => json!({"kind": "note", "page": page + 1, "at": [r[0], r[1]], "text": "check this"}),
                    "highlight" => json!({"kind": "highlight", "page": page + 1, "rects": [r]}),
                    _ => json!({"kind": kind, "page": page + 1, "rect": r}),
                };
                let after = edited(&m, |p| p[page].marks += 1);
                write_call(app, ctx, "annotations", json!({"op": "add", "marks": [mark]}), after, dest)
            }
            Action::Unmark { page, dest } => {
                let list = ok_reply("annotations-list", app.server.call("annotations", json!({"op": "list", "file": FILE, "pages": format!("{}", page + 1)}))?)?;
                let id = list["annotations"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|a| a["kind"] != json!("Widget"))
                    .and_then(|a| a["id"].as_str().map(str::to_string))
                    .ok_or_else(|| Failure::assert("unmark-finds-markup", format!("page {} lists none: {list}", page + 1)))?;
                let after = edited(&m, |p| p[page].marks -= 1);
                write_call(app, ctx, "annotations", json!({"op": "delete", "id": id, "page": page + 1}), after, dest)
            }
            Action::Fill { dest } => {
                let value = format!("Bob {}", ctx.step);
                let mut after = m.clone();
                after.field = Some(value.clone());
                write_call(app, ctx, "forms", json!({"op": "fill", "values": {FIELD: value}}), Some(after), dest)
            }
            Action::RedactPreview { page } => {
                let r = app.server.call("redact", json!({"op": "preview", "file": FILE, "query": SECRET, "pages": format!("{}", page + 1)}))?;
                if !m.pages[page].secret {
                    return err_reply("preview-nothing-refused", r);
                }
                let v = ok_reply("redact-preview", r)?;
                if !v["text"].to_string().contains(SECRET) {
                    return Err(Failure::assert("preview-shows-text", v.to_string()));
                }
                Ok(v)
            }
            Action::RedactApply { page, dest } => {
                let after = m.pages[page].secret.then(|| {
                    let mut a = m.clone();
                    a.pages[page].secret = false;
                    a
                });
                write_call(app, ctx, "redact", json!({"op": "apply", "query": SECRET, "pages": format!("{}", page + 1)}), after, dest)
            }
            Action::ListAnnots => {
                let v = ok_reply("annotations-list", app.server.call("annotations", json!({"op": "list", "file": FILE}))?)?;
                let mut per = vec![0usize; n];
                for a in v["annotations"].as_array().into_iter().flatten().filter(|a| a["kind"] != json!("Widget")) {
                    if let Some(p) = a["page"].as_u64().and_then(|p| per.get_mut(p as usize - 1)) {
                        *p += 1;
                    }
                }
                let expected: Vec<usize> = m.pages.iter().map(|p| p.marks).collect();
                if per != expected && duplicated(&m) {
                    return Err(Failure::known_bug(DUPLICATE_BUG));
                }
                expect_eq!("listed-markups", per, expected);
                Ok(v)
            }
            Action::ListForms => {
                let v = ok_reply("forms-list", app.server.call("forms", json!({"op": "list", "file": FILE}))?)?;
                let value = v["fields"].as_array().into_iter().flatten().find(|f| f["name"] == json!(FIELD)).map(|f| f["value"].clone());
                expect_eq!("listed-field", value, m.field.as_ref().map(|f| json!(f)));
                Ok(v)
            }
            Action::Info => {
                let v = ok_reply("document-info", app.server.call("document", json!({"op": "info", "file": FILE}))?)?;
                expect_eq!("info-pages", v["pages"], json!(n));
                expect_eq!("info-sizes", v["page_sizes"], json!(m.pages.iter().map(size).collect::<Vec<_>>()));
                Ok(v)
            }
            Action::Export { format, clash } => {
                let s = &ctx.state;
                let ext = match format.as_str() {
                    "markdown" => "md",
                    "text" => "txt",
                    _ => "json",
                };
                // Over a file that's there: one of the copies or exports, else the file itself.
                let to = if clash { s.files.keys().filter(|f| f.as_str() != FILE).nth(ctx.step % s.files.len()).cloned().unwrap_or_else(|| FILE.into()) } else { format!("out-{}.{ext}", ctx.step) };
                let r = app.server.call("export", json!({"op": "convert", "file": FILE, "format": format, "to": to}))?;
                if clash {
                    return err_reply("export-over-existing-refused", r);
                }
                let v = ok_reply("export-convert", r)?;
                let path = app.dir.join(&to);
                let out = common::ok("export-written", std::fs::read_to_string(&path))?;
                expect_eq!("export-bytes", v["bytes"], json!(out.len()));
                let expected = m.pages.iter().any(|p| p.secret);
                // Known: a page turned a quarter is read upright only when it has lines of three
                // words or more (reader-export's Turn::of); else each line reads as margin text
                // and is left out. The fixture's lines are two words.
                if expected && !out.contains(SECRET) && !m.pages.iter().any(|p| p.secret && p.rot % 180 == 0) {
                    return Err(Failure::known_bug(EXPORT_BUG));
                }
                expect_eq!("export-holds-secret", out.contains(SECRET), expected);
                ctx.state.files.insert(to, hash_file(&path).unwrap_or(0));
                Ok(v)
            }
            Action::DeleteAll => write_call(app, ctx, "pages", json!({"op": "delete", "pages": "all"}), None, Dest::InPlace),
            Action::BadPage => write_call(app, ctx, "pages", json!({"op": "rotate", "pages": format!("{}", n + 1), "degrees": 90}), None, Dest::InPlace),
            Action::BadArg => write_call(app, ctx, "pages", json!({"op": "rotate", "pages": "1", "degrees": "ninety"}), None, Dest::InPlace),
            Action::UnknownTool => err_reply("unknown-tool-is-tool-error", app.server.call("staple", json!({"file": FILE}))?),
        }
    }

    fn check(&self, app: &Session, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        let mut names: Vec<String> = common::ok("list-folder", std::fs::read_dir(&app.dir))?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        expect_eq!("folder-holds", names, s.files.keys().cloned().collect::<Vec<_>>());
        for (name, h) in &s.files {
            if hash_file(&app.dir.join(name)) != Some(*h) {
                return Err(Failure::assert("file-unchanged", format!("{name} isn't as it was")));
            }
        }
        let held = read_model(&app.dir.join(FILE))?;
        expect_eq!("file-holds", held, s.model);
        Ok(())
    }

    fn observe(&self, app: &Session) -> Value {
        json!({ "file": read_model(&app.dir.join(FILE)).ok() })
    }

    fn close(&self, mut app: Session) {
        let _ = app.server.child.kill();
        let _ = app.server.child.wait();
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(AgentToolsTest)]
}
