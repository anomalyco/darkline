//! The editing session (reader-ops' EditDoc): page edits, highlights, undo
//! and redo, saved copies read back, and a crash restored from the recovery journal. The test
//! keeps what a person expects the document to be (page by page: which page, its rotation, its
//! highlights) and checks the real document against it after every step.

use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::journal::{Fit, Journal};
use reader_ops::edit::{self, EditDoc, Op, Pick, SaveMode, SaveOptions};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tear_host::{expect_eq, Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use crate::common;

/// Planted in this host, not in the core: Undo undoes two steps. Proves the checks can fail.
const BUG: &str = "double-undo";
/// The fixture's pages, told apart by their widths.
const WIDTHS: [u32; 3] = [200, 300, 400];
const MAX_PAGES: usize = 6;
const HOST: &str = "session";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PageM {
    pub w: u32,
    pub rot: i32,
    pub marks: usize,
}

/// A state undo comes back to: the pages and whether saving could still append an update.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Snap {
    pub pages: Vec<PageM>,
    /// A step removed data or changed the page list: the file can only be rewritten.
    pub rewrite: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Rotate { page: usize, deg: i32 },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Duplicate { page: usize },
    Highlight { page: usize },
    Unmark { page: usize },
    Undo,
    Redo,
    SaveCopy { incremental: bool },
    Crash,
}

#[derive(Default, Serialize)]
pub struct State {
    pub pages: Vec<PageM>,
    /// Whether the document as it stands can no longer be saved by appending an update.
    pub rewrite: bool,
    pub undo: Vec<Snap>,
    pub redo: Vec<Snap>,
}

pub struct Session {
    doc: EditDoc,
    dir: PathBuf,
    bug: bool,
    /// Calls so far, naming the highlights and copies they make.
    calls: usize,
}

fn open_file(path: &std::path::Path) -> Result<EditDoc, Failure> {
    let bytes = Bytes::open(path).map_err(|e| Failure::assert("open", e.to_string()))?;
    edit::open(Arc::new(bytes), None, Some(path)).map_err(|e| Failure::assert("open", e.to_string()))
}

/// The document as a reader of the file sees it: each page's width, rotation and highlights.
fn pages_of(doc: &EditDoc) -> Result<Vec<PageM>, Failure> {
    let mut out = Vec::new();
    for i in 0..doc.page_count() {
        let r = doc.page(i).map_err(|e| Failure::assert("read-page", e.to_string()))?;
        let w = doc
            .inherited(r, b"MediaBox")
            .map(|o| doc.resolve(&o))
            .and_then(|o| o.as_array().and_then(|a| a.get(2).map(|x| doc.resolve(x))))
            .and_then(|o| o.as_f64())
            .unwrap_or(0.0) as u32;
        let rot = doc.inherited(r, b"Rotate").and_then(|o| doc.resolve(&o).as_f64()).unwrap_or(0.0) as i32;
        let marks = live_marks(doc, i)?;
        out.push(PageM { w, rot: rot.rem_euclid(360), marks });
    }
    Ok(out)
}

fn live_marks(doc: &EditDoc, page: usize) -> Result<usize, Failure> {
    Ok(annots::list(doc, page).map_err(|e| Failure::assert("list-annots", e.to_string()))?.iter().filter(|a| a.subtype == "Highlight").count())
}

/// What saving would write, opened again.
fn written(doc: &EditDoc) -> Result<Vec<PageM>, Failure> {
    let bytes = doc.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).map_err(|e| Failure::assert("to-bytes", e.to_string()))?;
    let again = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("reopen-bytes", e.to_string()))?;
    pages_of(&again)
}

fn highlight() -> Markup {
    Markup { shape: Shape::Highlight(vec![[40.0, 40.0, 140.0, 60.0]]), color: [1.0, 0.9, 0.2], opacity: 0.4, width: 1.0, contents: None, ..Markup::default() }
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>) -> Result<(), Failure> {
    doc.apply(Op::SetPages { picks, options: Default::default() }).map(|_| ()).map_err(|e| Failure::assert("set-pages", e.to_string()))
}

/// What the session answers: a copy saved (read back) or refused, what a crash's journal replayed,
/// whether a highlight was there to remove.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    Saved { mode: String, pages: Vec<PageM> },
    Refused(String),
    Replayed(usize),
    NoHighlight,
}

/// The session as a reader sees it: the live highlights page by page, the document saving would
/// write, and whether undo and redo are offered.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub marks: Vec<usize>,
    pub written: Vec<PageM>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub history: usize,
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "editing")?;
        let file = dir.join("doc.pdf");
        std::fs::write(&file, common::pages_by_width(&WIDTHS)).map_err(|e| Failure::assert("tmp", e.to_string()))?;
        let doc = open_file(&file)?;
        Ok(Session { doc, dir, bug: ctx.bug.as_deref() == Some(BUG), calls: 0 })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match action {
            Action::Rotate { page, deg } => {
                app.doc.apply(Op::Rotate { pages: vec![page], degrees: deg, absolute: false }).map_err(|e| Failure::assert("rotate", e.to_string()))?;
            }
            Action::Delete { page } => {
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks)?;
            }
            Action::Move { from, to } => {
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks)?;
            }
            Action::Duplicate { page } => {
                let mut picks = app.doc.picks();
                picks.insert(page + 1, picks[page]);
                set_pages(&mut app.doc, picks)?;
            }
            Action::Highlight { page } => {
                let id = format!("m{}", app.calls);
                app.doc.apply(Op::AddMarkup { page, markup: highlight(), id, date: "D:20261204000000Z".into() }).map_err(|e| Failure::assert("highlight", e.to_string()))?;
            }
            Action::Unmark { page } => {
                let list = annots::list(&app.doc, page).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
                let Some(a) = list.iter().find(|a| a.subtype == "Highlight") else { return Ok(Reply::NoHighlight) };
                app.doc.apply(Op::DeleteAnnots { items: vec![(page, a.annot)] }).map_err(|e| Failure::assert("unmark", e.to_string()))?;
            }
            Action::Undo => {
                if app.bug && app.doc.can_undo() {
                    let _ = app.doc.undo_many(2);
                } else {
                    app.doc.undo().map_err(|e| Failure::assert("undo", e.to_string()))?;
                }
            }
            Action::Redo => {
                app.doc.redo().map_err(|e| Failure::assert("redo", e.to_string()))?;
            }
            Action::SaveCopy { incremental } => {
                let out = app.dir.join(format!("copy-{}.pdf", app.calls));
                let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
                return match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
                    Ok(r) => Ok(Reply::Saved { mode: r.mode, pages: pages_of(&open_file(&out)?)? }),
                    Err(e) => Ok(Reply::Refused(e.message)),
                };
            }
            Action::Crash => {
                let j = Journal::of(&app.doc, 0).map_err(|e| Failure::assert("journal", e.to_string()))?;
                let jdir = app.dir.join("journals");
                let path = j.write(&jdir).map_err(|e| Failure::assert("journal-write", e.to_string()))?;
                let back = Journal::read(&path).map_err(|e| Failure::assert("journal-read", e.to_string()))?;
                if !matches!(back.fit(), Fit::Same) {
                    return Err(Failure::assert("journal-fits", "the unchanged file doesn't fit its journal".to_string()));
                }
                let mut doc = back.open(None).map_err(|e| Failure::assert("journal-open", e.to_string()))?;
                let (n, err) = back.replay(&mut doc);
                if let Some(e) = err {
                    return Err(Failure::assert("journal-replays", format!("stopped after {n}: {e}")));
                }
                app.doc = doc;
                let _ = std::fs::remove_file(&path);
                return Ok(Reply::Replayed(n));
            }
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let marks = (0..app.doc.page_count()).map(|i| live_marks(&app.doc, i)).collect::<Result<_, _>>()?;
            Ok(Shown { marks, written: written(&app.doc)?, can_undo: app.doc.can_undo(), can_redo: app.doc.can_redo(), history: app.doc.history().len() })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct EditingTest;

impl Test for EditingTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "editing".into(),
            description: Some("The editing session: pages, highlights, undo/redo, saves and journal recovery".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        State { pages: WIDTHS.iter().map(|&w| PageM { w, rot: 0, marks: 0 }).collect(), rewrite: false, undo: vec![], redo: vec![] }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let n = s.pages.len();
        let mut c = Vec::new();
        for (i, p) in s.pages.iter().enumerate() {
            c.push(Choice::exact(Action::Rotate { page: i, deg: 90 }));
            c.push(Choice::exact(Action::Highlight { page: i }).weight(2));
            if p.marks > 0 {
                c.push(Choice::exact(Action::Unmark { page: i }));
            }
            if n > 1 {
                c.push(Choice::exact(Action::Delete { page: i }));
                c.push(Choice::exact(Action::Move { from: i, to: (i + 1) % n }));
            }
            if n < MAX_PAGES {
                c.push(Choice::exact(Action::Duplicate { page: i }));
            }
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(4));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(3));
        }
        c.push(Choice::exact(Action::SaveCopy { incremental: true }).weight(2));
        c.push(Choice::exact(Action::SaveCopy { incremental: false }).weight(2));
        c.push(Choice::exact(Action::Crash).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let before = s.pages.clone();
        let before_rewrite = s.rewrite;
        let mut edited = true;
        match &action {
            Action::Rotate { page, deg } => s.pages[*page].rot = (s.pages[*page].rot + deg).rem_euclid(360),
            Action::Delete { page } => {
                s.pages.remove(*page);
                s.rewrite = true;
            }
            Action::Move { from, to } => {
                let m = s.pages.remove(*from);
                s.pages.insert(*to, m);
                s.rewrite = true;
            }
            Action::Duplicate { page } => {
                let m = s.pages[*page].clone();
                s.pages.insert(page + 1, m);
                s.rewrite = true;
            }
            Action::Highlight { page } => s.pages[*page].marks += 1,
            Action::Unmark { page } => {
                s.pages[*page].marks -= 1;
                // Deleting an annotation removes data: an appended update would keep it.
                s.rewrite = true;
            }
            Action::Undo => {
                edited = false;
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                let now = Snap { pages: std::mem::replace(&mut s.pages, prev.pages), rewrite: std::mem::replace(&mut s.rewrite, prev.rewrite) };
                s.redo.push(now);
            }
            Action::Redo => {
                edited = false;
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                let now = Snap { pages: std::mem::replace(&mut s.pages, next.pages), rewrite: std::mem::replace(&mut s.rewrite, next.rewrite) };
                s.undo.push(now);
            }
            Action::SaveCopy { .. } => edited = false,
            // The journal keeps what undo can replay; redo doesn't survive a crash.
            Action::Crash => {
                edited = false;
                s.redo.clear();
            }
        }
        if edited {
            s.undo.push(Snap { pages: before, rewrite: before_rewrite });
            s.redo.clear();
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &*w.state;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match (sent.decode::<Action>()?, reply) {
            (Action::Unmark { page }, Reply::NoHighlight) => Err(Failure::assert("unmark-finds-highlight", format!("page {page} shows no highlight"))),
            (Action::SaveCopy { incremental }, Reply::Saved { mode, pages }) => {
                expect_eq!("save-mode", mode, if incremental { "incremental" } else { "rewrite" });
                if incremental {
                    expect_eq!("append-allowed", s.rewrite, false);
                }
                expect_eq!("saved-copy-reads-back", pages, s.pages);
                Ok(())
            }
            // An incremental update the policy refuses is an answer, not a failure: only a step
            // that removed data or changed the page list makes it impossible.
            (Action::SaveCopy { incremental: true }, Reply::Refused(why)) if why.contains("can't append an update") => {
                expect_eq!("append-refused", s.rewrite, true);
                Ok(())
            }
            (Action::SaveCopy { .. }, Reply::Refused(why)) => Err(Failure::assert("save", why)),
            (Action::Crash, Reply::Replayed(n)) => {
                expect_eq!("journal-replay-count", n, s.undo.len());
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let shown = shown.map_err(|e| Failure::assert("read-session", e))?;
        expect_eq!("page-count", shown.marks.len(), s.pages.len());
        let expected: Vec<usize> = s.pages.iter().map(|p| p.marks).collect();
        expect_eq!("live-highlights", shown.marks, expected);
        expect_eq!("written-document", shown.written, s.pages);
        expect_eq!("history", shown.history, s.undo.len());
        expect_eq!("can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", shown.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(EditingTest)]
}
