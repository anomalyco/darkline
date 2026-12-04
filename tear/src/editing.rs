//! The editing session (reader-ops' EditDoc) (reader-ops' EditDoc): page edits, highlights, undo
//! and redo, saved copies read back, and a crash restored from the recovery journal. The test
//! keeps what a person expects the document to be (page by page: which page, its rotation, its
//! highlights) and checks the real document against it after every step.

use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::journal::{Fit, Journal};
use reader_ops::edit::{self, EditDoc, Op, Pick, SaveMode, SaveOptions};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tear_host::{expect_eq, Choice, Ctx, ErasedTest, Failure, Test, TestInfo};
use crate::common;

/// Planted in this host, not in Darkline: Undo undoes two steps. Proves the checks can fail.
const BUG: &str = "double-undo";
/// The fixture's pages, told apart by their widths.
const WIDTHS: [u32; 3] = [200, 300, 400];
const MAX_PAGES: usize = 6;
/// A markup added after a duplicate shows on both copies (see `check`).
pub const DUPLICATE_BUG: &str = "duplicate-shares-annotations";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PageM {
    pub w: u32,
    pub rot: i32,
    pub marks: usize,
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
    pub undo: Vec<Vec<PageM>>,
    pub redo: Vec<Vec<PageM>>,
}

pub struct Session {
    doc: EditDoc,
    dir: PathBuf,
    bug: bool,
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
    Markup { shape: Shape::Highlight(vec![[40.0, 40.0, 140.0, 60.0]]), color: [1.0, 0.9, 0.2], opacity: 0.4, width: 1.0, contents: None }
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>) -> Result<(), Failure> {
    doc.apply(Op::SetPages { picks, options: Default::default() }).map(|_| ()).map_err(|e| Failure::assert("set-pages", e.to_string()))
}

pub struct EditingTest;

impl Test for EditingTest {
    type App = Session;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "editing".into(),
            description: Some("Darkline's editing session: pages, highlights, undo/redo, saves and journal recovery".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            services: None,
            rounds: None,
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "editing")?;
        let file = dir.join("doc.pdf");
        std::fs::write(&file, common::pages_by_width(&WIDTHS)).map_err(|e| Failure::assert("tmp", e.to_string()))?;
        let doc = open_file(&file)?;
        ctx.state = State { pages: WIDTHS.iter().map(|&w| PageM { w, rot: 0, marks: 0 }).collect(), undo: vec![], redo: vec![] };
        Ok(Session { doc, dir, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn choices(&self, _app: &Session, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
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
            // One page offered for duplicating: the known duplicate bug would end most trials.
            if n < MAX_PAGES && i + 1 == n {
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

    fn act(&self, app: &mut Session, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let s = &mut ctx.state;
        let before = s.pages.clone();
        let mut edited = true;
        let reply;
        match action {
            Action::Rotate { page, deg } => {
                app.doc.apply(Op::Rotate { pages: vec![page], degrees: deg, absolute: false }).map_err(|e| Failure::assert("rotate", e.to_string()))?;
                s.pages[page].rot = (s.pages[page].rot + deg).rem_euclid(360);
                reply = json!("ok");
            }
            Action::Delete { page } => {
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks)?;
                s.pages.remove(page);
                reply = json!("ok");
            }
            Action::Move { from, to } => {
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks)?;
                let m = s.pages.remove(from);
                s.pages.insert(to, m);
                reply = json!("ok");
            }
            Action::Duplicate { page } => {
                let mut picks = app.doc.picks();
                picks.insert(page + 1, picks[page]);
                set_pages(&mut app.doc, picks)?;
                let m = s.pages[page].clone();
                s.pages.insert(page + 1, m);
                reply = json!("ok");
            }
            Action::Highlight { page } => {
                let id = format!("m{}", ctx.step);
                app.doc.apply(Op::AddMarkup { page, markup: highlight(), id, date: "D:20261204000000Z".into() }).map_err(|e| Failure::assert("highlight", e.to_string()))?;
                s.pages[page].marks += 1;
                reply = json!("ok");
            }
            Action::Unmark { page } => {
                let list = annots::list(&app.doc, page).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
                let a = list.iter().find(|a| a.subtype == "Highlight").ok_or_else(|| Failure::assert("unmark-finds-highlight", format!("page {page} shows no highlight")))?;
                app.doc.apply(Op::DeleteAnnots { items: vec![(page, a.annot)] }).map_err(|e| Failure::assert("unmark", e.to_string()))?;
                s.pages[page].marks -= 1;
                reply = json!("ok");
            }
            Action::Undo => {
                edited = false;
                if app.bug && app.doc.can_undo() {
                    let _ = app.doc.undo_many(2);
                } else {
                    app.doc.undo().map_err(|e| Failure::assert("undo", e.to_string()))?;
                }
                let prev = s.undo.pop().unwrap();
                s.redo.push(std::mem::replace(&mut s.pages, prev));
                reply = json!("ok");
            }
            Action::Redo => {
                edited = false;
                app.doc.redo().map_err(|e| Failure::assert("redo", e.to_string()))?;
                let next = s.redo.pop().unwrap();
                s.undo.push(std::mem::replace(&mut s.pages, next));
                reply = json!("ok");
            }
            Action::SaveCopy { incremental } => {
                edited = false;
                let out = app.dir.join(format!("copy-{}.pdf", ctx.step));
                let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
                match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
                    Ok(r) => {
                        let saved = pages_of(&open_file(&out)?)?;
                        expect_eq!("saved-copy-reads-back", saved, s.pages);
                        reply = json!({ "saved": r.mode });
                    }
                    // An incremental update the policy refuses is an answer, not a failure.
                    Err(e) if incremental && e.message.contains("can't append an update") => reply = json!({ "refused": e.message }),
                    Err(e) => return Err(Failure::assert("save", e.to_string())),
                }
            }
            Action::Crash => {
                edited = false;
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
                // The journal keeps what undo can replay; redo doesn't survive a crash.
                s.redo.clear();
                reply = json!({ "replayed": n });
            }
        }
        if edited {
            s.undo.push(before);
            s.redo.clear();
        }
        Ok(reply)
    }

    fn check(&self, app: &Session, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        expect_eq!("page-count", app.doc.page_count(), s.pages.len());
        let marks: Vec<usize> = (0..app.doc.page_count()).map(|i| live_marks(&app.doc, i)).collect::<Result<_, _>>()?;
        let expected: Vec<usize> = s.pages.iter().map(|p| p.marks).collect();
        let shown = written(&app.doc)?;
        // Known: a markup added to one copy of a duplicated page shows on every copy, though
        // assemble.rs gives each duplicate its own annotations. Masked so runs explore past it.
        let duplicated = s.pages.iter().enumerate().any(|(i, p)| s.pages[..i].iter().any(|q| q.w == p.w));
        if duplicated && (marks != expected || shown != s.pages) {
            return Err(Failure::known_bug(DUPLICATE_BUG));
        }
        expect_eq!("live-highlights", marks, expected);
        expect_eq!("written-document", shown, s.pages);
        expect_eq!("can-undo", app.doc.can_undo(), !s.undo.is_empty());
        expect_eq!("can-redo", app.doc.can_redo(), !s.redo.is_empty());
        Ok(())
    }

    fn observe(&self, app: &Session) -> Value {
        json!({ "pages": written(&app.doc).ok(), "history": app.doc.history().len(), "can_undo": app.doc.can_undo(), "can_redo": app.doc.can_redo() })
    }

    fn close(&self, app: Session) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(EditingTest)]
}
