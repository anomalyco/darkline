//! Direct-dictionary `/Annots` entries (inline `<< ... >>` dicts in `/Annots [...]`, reversed
//! `/Rect [x0 y1 x1 y0]`, UTF-16BE hex `/JS < FEFF... >` with spaces, and leading `null` /
//! dangling entries): checked across core `Document::links`, `Inspector::annotation_counts`,
//! `edit::links::list`, `edit::annots::list_all`, `edit::crop::expand_pages`, `edit::redact`,
//! and the real MCP server (`annotations` `list_links` and `list`).

use crate::common;
use reader_core::{Document, LinkTarget};
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, SaveMode, SaveOptions, annots, crop, links, redact};
use reader_ops::inspect::Inspector;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

const BUG: &str = "drop-direct-dict-annots";
const HOST: &str = "direct";
const PAGE_W: f64 = 500.0;
const PAGE_H: f64 = 600.0;
const SECRET: &str = "INLINE_SECRET";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DirectSpec {
    direct_links: usize,
    indirect_links: usize,
    direct_note: bool,
    prefix_noise: bool,
}

fn spec_for_seed(seed: u64) -> DirectSpec {
    DirectSpec {
        direct_links: 1 + (seed as usize % 3),
        indirect_links: (seed as usize / 3) % 3,
        direct_note: (seed / 9).is_multiple_of(2),
        prefix_noise: !(seed / 18).is_multiple_of(3),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct State {
    inited: bool,
    direct_links: usize,
    indirect_links: usize,
    direct_note: bool,
    margin_left: f64,
    margin_top: f64,
    redacted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    CoreLinks,
    InspectCounts,
    EditListLinks,
    EditListAll,
    McpListLinks,
    McpListAnnots,
    AddLink,
    ExpandMargins,
    RedactSecret,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Reply {
    ok: bool,
    detail: String,
    count: usize,
    direct_count: usize,
    first_x0: Option<f64>,
    first_y0: Option<f64>,
    secret_scrubbed: bool,
}

struct McpChild {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpChild {
    fn start(dir: &Path) -> Result<Self, Failure> {
        let bin = crate::agent_tools::cli_binary()?;
        let mut child = Command::new(&bin)
            .args(["mcp", "--root"])
            .arg(dir)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Failure::assert("spawn-mcp", format!("{}: {e}", bin.display())))?;
        let stdin = child.stdin.take().ok_or_else(|| Failure::assert("mcp-stdin", "no stdin"))?;
        let stdout = BufReader::new(child.stdout.take().ok_or_else(|| Failure::assert("mcp-stdout", "no stdout"))?);
        let mut s = Self { child, stdin, stdout, next_id: 1 };
        let _ = s.call_raw("initialize", json!({"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "tear", "version": "1"}}))?;
        Ok(s)
    }

    fn call_raw(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        writeln!(self.stdin, "{line}").map_err(|e| Failure::assert("mcp-write", e.to_string()))?;
        self.stdin.flush().map_err(|e| Failure::assert("mcp-flush", e.to_string()))?;
        let mut resp = String::new();
        self.stdout.read_line(&mut resp).map_err(|e| Failure::assert("mcp-read", e.to_string()))?;
        let v: Value = serde_json::from_str(&resp).map_err(|e| Failure::assert("mcp-json", format!("{e}: {resp}")))?;
        if let Some(err) = v.get("error") {
            return Err(Failure::assert("mcp-rpc-error", format!("{method}: {err}")));
        }
        Ok(v["result"].clone())
    }

    fn tool(&mut self, name: &str, args: Value) -> Result<Value, Failure> {
        let r = self.call_raw("tools/call", json!({"name": name, "arguments": args}))?;
        if r["isError"] == json!(true) {
            return Err(Failure::assert("mcp-tool-error", r.to_string()));
        }
        Ok(r["structuredContent"].clone())
    }
}

impl Drop for McpChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Session {
    dir: PathBuf,
    file: PathBuf,
    mcp: McpChild,
    bug: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn utf16be_hex(s: &str) -> String {
    let mut out = String::from(" FEFF");
    for u in s.encode_utf16() {
        out.push_str(&format!("{u:04X}"));
    }
    out.push(' ');
    out
}

fn build_fixture(spec: &DirectSpec) -> Vec<u8> {
    let mut annots_entries = Vec::new();
    if spec.prefix_noise {
        annots_entries.push("null".to_string());
        annots_entries.push("999 0 R".to_string());
    }
    for i in 0..spec.direct_links {
        let x0 = 40.0 + i as f64 * 30.0;
        let x1 = x0 + 20.0;
        // Reversed user-space Y: y0 > y1 -> page-space y0 = 600 - 500 = 100, y1 = 600 - 480 = 120.
        let js = utf16be_hex(&format!("var id = {i};"));
        annots_entries.push(format!(
            "<</Type /Annot /Subtype /Link /Rect [{x0:.2} 500.00 {x1:.2} 480.00] /Border [0 0 0] /A << /Type /Action /S /JavaScript /JS <{js}> >> >>"
        ));
    }
    if spec.direct_note {
        annots_entries.push(format!(
            "<</Type /Annot /Subtype /Text /Rect [20 200 44 224] /Contents ({SECRET} note) >>"
        ));
    }
    let first_indirect = 5usize;
    for i in 0..spec.indirect_links {
        annots_entries.push(format!("{} 0 R", first_indirect + i));
    }
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}] /Contents 4 0 R /Annots [{}] >>",
            annots_entries.join(" ")
        ),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
    ];
    for i in 0..spec.indirect_links {
        let y0 = 300.0 + i as f64 * 25.0;
        objs.push(format!(
            "<< /Type /Annot /Subtype /Link /Rect [300 {y0:.2} 380 {:.2}] /A << /S /URI /URI (https://example.org/p/{i}) >> >>",
            y0 + 18.0
        ));
    }
    common::pdf(&objs)
}

fn open_edit(path: &Path) -> Result<EditDoc, Failure> {
    let bytes = Bytes::open(path).map_err(|e| Failure::assert("open-edit", e.to_string()))?;
    edit::open(Arc::new(bytes), None, Some(path)).map_err(|e| Failure::assert("open-edit", e.to_string()))
}

struct DirectHost;

impl Host for DirectHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let spec = spec_for_seed(ctx.seed);
        let dir = common::trial_dir(ctx, "direct-annots")?;
        let dir = common::ok("trial-dir", dir.canonicalize())?;
        let file = dir.join("doc.pdf");
        common::ok("write-fixture", std::fs::write(&file, build_fixture(&spec)))?;
        let mcp = McpChild::start(&dir)?;
        Ok(Session { dir, file, mcp, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let reply = match action {
            Action::CoreLinks => {
                let doc = Document::open(&app.file).map_err(|e| Failure::assert("doc-open", e.to_string()))?;
                let mut found = doc.links(0);
                if app.bug {
                    found.retain(|l| !matches!(l.target, LinkTarget::JavaScript(_)));
                }
                let normalized = found.iter().all(|l| l.rect[0] < l.rect[2] && l.rect[1] < l.rect[3]);
                let direct = found.iter().filter(|l| matches!(l.target, LinkTarget::JavaScript(_))).count();
                let first = found.first().map(|l| (l.rect[0] as f64, l.rect[1] as f64));
                Reply { ok: normalized, detail: format!("core links={}", found.len()), count: found.len(), direct_count: direct, first_x0: first.map(|p| p.0), first_y0: first.map(|p| p.1), secret_scrubbed: false }
            }
            Action::InspectCounts => {
                let bytes = Bytes::open(&app.file).map_err(|e| Failure::assert("insp-open", e.to_string()))?;
                let insp = Inspector::open(Arc::new(bytes), None).map_err(|e| Failure::assert("insp-open", e.to_string()))?;
                let counts = insp.annotation_counts();
                let total: usize = counts.iter().map(|c| c.count).sum();
                let link_count = counts.iter().find(|c| c.subtype == "Link").map(|c| c.count).unwrap_or(0);
                Reply { ok: true, detail: format!("{counts:?}"), count: total, direct_count: link_count, first_x0: None, first_y0: None, secret_scrubbed: false }
            }
            Action::EditListLinks => {
                let d = open_edit(&app.file)?;
                let mut list = links::list(&d, 0).map_err(|e| Failure::assert("links-list", e.to_string()))?;
                if app.bug {
                    list.retain(|l| l.annot.is_some());
                }
                let direct = list.iter().filter(|l| l.annot.is_none()).count();
                let first = list.first().map(|l| (l.rect[0], l.rect[1]));
                let normalized = list.iter().all(|l| l.rect[0] < l.rect[2] && l.rect[1] < l.rect[3]);
                Reply { ok: normalized, detail: format!("edit links={}", list.len()), count: list.len(), direct_count: direct, first_x0: first.map(|p| p.0), first_y0: first.map(|p| p.1), secret_scrubbed: false }
            }
            Action::EditListAll => {
                let d = open_edit(&app.file)?;
                let mut list = annots::list_all(&d, 0).map_err(|e| Failure::assert("annots-list-all", e.to_string()))?;
                if app.bug {
                    list.retain(|a| a.annot.is_some());
                }
                let direct = list.iter().filter(|a| a.annot.is_none()).count();
                Reply { ok: true, detail: format!("edit annots={}", list.len()), count: list.len(), direct_count: direct, first_x0: None, first_y0: None, secret_scrubbed: false }
            }
            Action::McpListLinks => {
                let v = app.mcp.tool("annotations", json!({"op": "list_links", "file": "doc.pdf"}))?;
                let mut arr = v["links"].as_array().cloned().unwrap_or_default();
                if app.bug {
                    arr.retain(|l| l.get("id").is_some());
                }
                let direct = arr.iter().filter(|l| l.get("id").is_none()).count();
                let first = arr.first().and_then(|l| l["rect"].as_array()).and_then(|r| Some((r.first()?.as_f64()?, r.get(1)?.as_f64()?)));
                Reply { ok: true, detail: v.to_string(), count: arr.len(), direct_count: direct, first_x0: first.map(|p| p.0), first_y0: first.map(|p| p.1), secret_scrubbed: false }
            }
            Action::McpListAnnots => {
                let v = app.mcp.tool("annotations", json!({"op": "list", "file": "doc.pdf"}))?;
                let mut arr = v["annotations"].as_array().cloned().unwrap_or_default();
                if app.bug {
                    arr.retain(|a| a.get("id").is_some());
                }
                let direct = arr.iter().filter(|a| a.get("id").is_none()).count();
                Reply { ok: true, detail: v.to_string(), count: arr.len(), direct_count: direct, first_x0: None, first_y0: None, secret_scrubbed: false }
            }
            Action::AddLink => {
                let _ = app.mcp.tool("annotations", json!({
                    "op": "add_link",
                    "file": "doc.pdf",
                    "in_place": true,
                    "page": 1,
                    "rect": [10.0, 20.0, 80.0, 35.0],
                    "uri": "https://example.org/added"
                }))?;
                Reply { ok: true, detail: "added".into(), count: 1, direct_count: 0, first_x0: None, first_y0: None, secret_scrubbed: false }
            }
            Action::ExpandMargins => {
                let mut d = open_edit(&app.file)?;
                crop::expand_pages(&mut d, &[0], [10.0, 0.0, 0.0, 15.0], false).map_err(|e| Failure::assert("expand", e.to_string()))?;
                d.save(&app.file, false, &SaveOptions::default()).map_err(|e| Failure::assert("save-expand", e.to_string()))?;
                Reply { ok: true, detail: "expanded".into(), count: 0, direct_count: 0, first_x0: None, first_y0: None, secret_scrubbed: false }
            }
            Action::RedactSecret => {
                let mut d = open_edit(&app.file)?;
                let _ = redact::redact(&mut d, &[], &[], None, &[SECRET.into()], true).map_err(|e| Failure::assert("redact", e.to_string()))?;
                let bytes = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).map_err(|e| Failure::assert("redact-save", e.to_string()))?;
                std::fs::write(&app.file, &bytes).map_err(|e| Failure::assert("redact-write", e.to_string()))?;
                let scrubbed = !bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes());
                Reply { ok: scrubbed, detail: format!("scrubbed={scrubbed}"), count: 0, direct_count: 0, first_x0: None, first_y0: None, secret_scrubbed: scrubbed }
            }
        };
        Ok(reply)
    }
}

struct DirectAnnotsTest;

fn ensure_init(w: &mut World<'_, State>) {
    if !w.state.inited {
        let spec = spec_for_seed(w.seed);
        w.state.direct_links = spec.direct_links;
        w.state.indirect_links = spec.indirect_links;
        w.state.direct_note = spec.direct_note;
        w.state.inited = true;
    }
}

impl Test for DirectAnnotsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "direct-annots".into(),
            description: Some("Direct-dictionary /Annots entries with reversed /Rect, UTF-16BE hex /JS, and null/dangling entries across core, inspector, editor, crop, redact, and MCP".into()),
            max_steps: Some(14),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, DirectHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let spec = spec_for_seed(w.seed);
        let direct_note = if w.state.inited { w.state.direct_note } else { spec.direct_note };
        let mut c = vec![
            Choice::exact(Action::CoreLinks).weight(3),
            Choice::exact(Action::InspectCounts).weight(2),
            Choice::exact(Action::EditListLinks).weight(3),
            Choice::exact(Action::EditListAll).weight(3),
            Choice::exact(Action::McpListLinks).weight(4),
            Choice::exact(Action::McpListAnnots).weight(4),
            Choice::exact(Action::AddLink).weight(2),
            Choice::exact(Action::ExpandMargins).weight(2),
        ];
        if direct_note && !w.state.redacted {
            c.push(Choice::exact(Action::RedactSecret).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        ensure_init(w);
        match action {
            Action::AddLink => w.state.indirect_links += 1,
            Action::ExpandMargins => {
                w.state.margin_left += 15.0;
                w.state.margin_top += 10.0;
            }
            Action::RedactSecret => w.state.redacted = true,
            _ => {}
        }
        let _ = w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        ensure_init(w);
        let r: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let action: Action = serde_json::from_value(sent.action.clone()).map_err(|e| Failure::assert("action", e.to_string()))?;
        let s = &w.state;
        let total_links = s.direct_links + s.indirect_links;
        let total_annots = total_links + usize::from(s.direct_note);
        let direct_annots = s.direct_links + usize::from(s.direct_note);
        let expect_x0 = 40.0 + s.margin_left;
        let expect_y0 = 100.0 + s.margin_top;
        if !r.ok {
            return Err(Failure::assert("action-ok", r.detail));
        }
        match action {
            Action::CoreLinks | Action::EditListLinks | Action::McpListLinks => {
                expect_eq!("total-links", r.count, total_links);
                expect_eq!("direct-links", r.direct_count, s.direct_links);
                if let (Some(x0), Some(y0)) = (r.first_x0, r.first_y0)
                    && ((x0 - expect_x0).abs() > 0.25 || (y0 - expect_y0).abs() > 0.25)
                {
                    return Err(Failure::assert("direct-link-rect", format!("got ({x0:.2}, {y0:.2}), want ({expect_x0:.2}, {expect_y0:.2})")));
                }
            }
            Action::InspectCounts => {
                expect_eq!("insp-total", r.count, total_annots);
                expect_eq!("insp-links", r.direct_count, total_links);
            }
            Action::EditListAll | Action::McpListAnnots => {
                expect_eq!("total-annots", r.count, total_annots);
                expect_eq!("direct-annots", r.direct_count, direct_annots);
            }
            Action::RedactSecret => {
                if !r.secret_scrubbed {
                    return Err(Failure::assert("direct-note-scrubbed", r.detail));
                }
            }
            Action::AddLink | Action::ExpandMargins => {}
        }
        Ok(())
    }

    fn check(&self, _w: &World<'_, State>) -> Result<(), Failure> {
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(DirectAnnotsTest)]
}