//! The phones' editing session through the C interface (reader_edit_*): pages turned, removed,
//! moved and duplicated, rectangles and notes added and deleted, undo and redo, saves in place and
//! to new files, and the app killed and started again on the same journal. The test keeps what a
//! person expects each page to be (which page, its rotation, its markups in order) and checks the
//! session, the edited document and every saved file against it through C calls only.

use reader::{
    READER_MARKUP_NOTE, READER_MARKUP_OTHER, READER_MARKUP_SQUARE, READER_PAGE_SIZES_EXACT, ReaderDocument, ReaderEdit, ReaderEditState, ReaderMarkupStyle, ReaderPageAnnot,
    ReaderRect, ReaderSaveReport, ReaderSize, ReaderStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

use crate::common;

/// Planted in this host, not in the core: a kill drops the journal first, as if the app
/// discarded on its way out. Proves the checks can fail.
const BUG: &str = "kill-discards";
const HOST: &str = "phone";
const WIDTHS: [u32; 3] = [200, 300, 400];
const HEIGHT: u32 = 500;
const MAX_PAGES: usize = 6;
/// Where markups go, page space; lopsided, so a page-space mistake on a turned page shows.
const SQUARE: [f32; 4] = [30.0, 50.0, 120.0, 80.0];
const NOTE: [f32; 2] = [50.0, 100.0];
const STYLE: ReaderMarkupStyle = ReaderMarkupStyle { color: [0.9, 0.1, 0.1], opacity: 1.0, width: 2.0 };

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageM {
    pub w: u32,
    pub rot: i32,
    /// READER_MARKUP_* kinds, bottom to top.
    pub marks: Vec<u32>,
    /// This page; a duplicate is a new one.
    pub uid: u32,
    /// The page of the file it shows (a duplicate's is its original's): what the page map can
    /// tell apart.
    pub base: u32,
}

impl PageM {
    fn size(&self) -> [u32; 2] {
        if self.rot % 180 == 90 { [HEIGHT, self.w] } else { [self.w, HEIGHT] }
    }
}

/// A page as a reader of a document sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    size: [u32; 2],
    marks: Vec<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Rotate { page: usize, deg: i32 },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Duplicate { page: usize },
    Square { page: usize },
    Note { page: usize },
    Unmark { page: usize, nth: usize },
    Undo,
    Redo,
    Save,
    SaveAs,
    Kill { recover: bool },
}

#[derive(Default, Serialize)]
pub struct State {
    pub pages: Vec<PageM>,
    pub undo: Vec<Vec<PageM>>,
    pub redo: Vec<Vec<PageM>>,
    /// What the file on disk holds.
    pub saved: Vec<PageM>,
    pub rev: u64,
    pub uids: u32,
    /// The pages before the step's call.
    pub before: Vec<PageM>,
}

pub struct Phone {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    dir: PathBuf,
    journals: PathBuf,
    home: PathBuf,
    key: String,
    bug: bool,
    /// Calls so far, naming the copies saved.
    calls: usize,
}

// SAFETY: the handles are used from one thread at a time (tear calls hooks in turn), which the
// interface allows.
unsafe impl Send for Phone {}

fn cstr(s: &str) -> Result<CString, Failure> {
    CString::new(s).map_err(|e| Failure::assert("c-string", e.to_string()))
}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

fn open_path(path: &Path) -> Result<*mut ReaderDocument, Failure> {
    let c = cstr(&path.display().to_string())?;
    let mut d = ptr::null_mut();
    status("open", unsafe { reader::reader_open_path(c.as_ptr(), ptr::null(), 0, &mut d) })?;
    Ok(d)
}

/// Each page of a document as shown: its size, and the markups this test makes on it.
fn view(d: *const ReaderDocument) -> Result<Vec<View>, Failure> {
    let n = unsafe { reader::reader_page_count(d) } as usize;
    let mut sizes = vec![ReaderSize::default(); n];
    let mut exact = 0;
    status("page-sizes", unsafe { reader::reader_page_sizes(d, READER_PAGE_SIZES_EXACT, ptr::null(), 0, sizes.as_mut_ptr(), n, &mut exact) })?;
    let mut out = Vec::new();
    for (p, s) in sizes.iter().enumerate() {
        let k = unsafe { reader::reader_document_annots(d, p as u32, ptr::null_mut(), 0) };
        let mut list = vec![ReaderPageAnnot::default(); k];
        unsafe { reader::reader_document_annots(d, p as u32, list.as_mut_ptr(), k) };
        let marks = list.iter().map(|a| a.kind).filter(|&k| k != READER_MARKUP_OTHER).collect();
        out.push(View { size: [s.width.round() as u32, s.height.round() as u32], marks });
    }
    Ok(out)
}

fn expected(pages: &[PageM]) -> Vec<View> {
    pages.iter().map(|p| View { size: p.size(), marks: p.marks.clone() }).collect()
}

/// Compares what a reader sees with the model.
fn compare(name: &str, got: Vec<View>, pages: &[PageM]) -> Result<(), Failure> {
    let want = expected(pages);
    expect_eq!(name, got, want);
    Ok(())
}

impl Phone {
    fn begin(&mut self) -> Result<(), Failure> {
        let (j, k) = (cstr(&self.journals.display().to_string())?, cstr(&self.key)?);
        let mut e = ptr::null_mut();
        status("edit-begin", unsafe { reader::reader_edit_begin(self.doc, ptr::null(), 0, j.as_ptr(), k.as_ptr(), &mut e) })?;
        self.edit = e;
        Ok(())
    }

    fn state(&self) -> Result<ReaderEditState, Failure> {
        let mut st = ReaderEditState::default();
        status("edit-state", unsafe { reader::reader_edit_state(self.edit, &mut st) })?;
        Ok(st)
    }

    /// Page `page`'s annotations in the session: id, kind, rectangle.
    fn annots(&self, page: usize) -> Result<Vec<(u64, u32, ReaderRect)>, Failure> {
        let mut a = ptr::null_mut();
        status("edit-annots", unsafe { reader::reader_edit_annots(self.edit, page as u32, &mut a) })?;
        let mut n = 0;
        let items = unsafe { reader::reader_annots_items(a, &mut n) };
        let out = if items.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(items, n) }.iter().map(|i| (i.id, i.kind, i.rect)).collect() };
        unsafe { reader::reader_annots_free(a) };
        Ok(out)
    }

    fn marks(&self, page: usize) -> Result<Vec<(u64, u32, ReaderRect)>, Failure> {
        Ok(self.annots(page)?.into_iter().filter(|a| a.1 != READER_MARKUP_OTHER).collect())
    }

    fn page_map(&self) -> Vec<i32> {
        let n = unsafe { reader::reader_edit_page_map(self.edit, ptr::null_mut(), 0) };
        let mut map = vec![0; n];
        unsafe { reader::reader_edit_page_map(self.edit, map.as_mut_ptr(), n) };
        map
    }

    fn edited(&self) -> Result<Vec<View>, Failure> {
        let mut d = ptr::null_mut();
        status("edit-document", unsafe { reader::reader_edit_document(self.edit, &mut d) })?;
        let v = view(d);
        unsafe { reader::reader_close(d) };
        v
    }

    fn set_pages(&self, order: &[u32]) -> Result<(), Failure> {
        status("set-pages", unsafe { reader::reader_edit_set_pages(self.edit, order.as_ptr(), order.len(), ptr::null_mut()) })
    }

    fn end(&mut self) {
        unsafe {
            reader::reader_edit_end(self.edit);
            reader::reader_close(self.doc);
        }
        (self.edit, self.doc) = (ptr::null_mut(), ptr::null_mut());
    }
}

/// The page map after a change from `prev` to `cur`: each page's place before, -1 for one that
/// wasn't there. Pages showing the same page of the file can't be told apart by it.
fn check_map(map: &[i32], prev: &[PageM], cur: &[PageM]) -> Result<(), Failure> {
    let ok = cur.iter().zip(map).all(|(p, &j)| {
        let exact = prev.iter().position(|q| q.uid == p.uid);
        match (exact, j) {
            (Some(e), j) if j == e as i32 => true,
            (exact, -1) => exact.is_none(),
            (_, j) => j >= 0 && prev.get(j as usize).is_some_and(|q| q.base == p.base),
        }
    });
    if map.len() != cur.len() || !ok {
        let want: Vec<i32> = cur.iter().map(|p| prev.iter().position(|q| q.uid == p.uid).map_or(-1, |i| i as i32)).collect();
        return Err(Failure::mismatch("page-map", want, map));
    }
    Ok(())
}

/// Whether a markup listed at `got` is where it was put, `want` (page space): within its line's
/// width, or for a note the icon's top-left.
fn placed(got: ReaderRect, want: &[f32]) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= 3.0;
    near(got.x0, want[0]) && near(got.y0, want[1]) && (want.len() == 2 || (near(got.x1, want[2]) && near(got.y1, want[3])))
}

/// What the session says after a call: its revision, whether pages moved, its page map.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct After {
    pub revision: u64,
    pub pages_moved: bool,
    pub map: Vec<i32>,
}

/// What a call answered: the markup on top of its page after an add, a markup to delete not found,
/// the saved file as read back, what a kill found when the app started again.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done(After),
    Added { top: Option<(u32, [f32; 4])>, after: After },
    NoMarkup(usize),
    Saved { back: Result<Vec<View>, String>, after: After },
    Killed { fresh_pages: usize, recoverable: usize, after: After },
}

/// The session as the phone sees it: its state, each page's markups (kinds, bottom to top), the
/// edited document as a reader sees it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub pages: usize,
    pub revision: u64,
    pub can_undo: bool,
    pub can_redo: bool,
    pub unsaved: bool,
    pub journaled: bool,
    pub marks: Vec<Vec<u32>>,
    pub edited: Vec<View>,
}

fn after(app: &Phone) -> Result<After, Failure> {
    let st = app.state()?;
    Ok(After { revision: st.revision, pages_moved: st.pages_moved == 1, map: app.page_map() })
}

pub struct PhoneHost;

impl Host for PhoneHost {
    type App = Phone;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Phone, Failure> {
        let dir = common::trial_dir(ctx, "mobile")?;
        let home = dir.join("doc.pdf");
        common::ok("fixture", std::fs::write(&home, common::pages_by_width(&WIDTHS)))?;
        let doc = open_path(&home)?;
        let mut app = Phone { doc, edit: ptr::null_mut(), journals: dir.join("journals"), dir, home, key: "content://docs/doc".into(), bug: ctx.bug.as_deref() == Some(BUG), calls: 0 };
        app.begin()?;
        Ok(app)
    }

    fn act(&self, app: &mut Phone, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        let n = unsafe { reader::reader_edit_page_map(app.edit, ptr::null_mut(), 0) } as u32;
        let e = app.edit;
        let null = ptr::null_mut();
        match action {
            Action::Rotate { page, deg } => status("rotate", unsafe { reader::reader_edit_rotate_pages(e, [page as u32].as_ptr(), 1, deg, null) })?,
            Action::Delete { page } => app.set_pages(&(0..n).filter(|&i| i as usize != page).collect::<Vec<_>>())?,
            Action::Move { from, to } => {
                let mut order: Vec<u32> = (0..n).collect();
                let p = order.remove(from);
                order.insert(to, p);
                app.set_pages(&order)?;
            }
            Action::Duplicate { page } => {
                let mut order: Vec<u32> = (0..n).collect();
                order.insert(page + 1, page as u32);
                app.set_pages(&order)?;
            }
            Action::Square { page } | Action::Note { page } => {
                if matches!(action, Action::Square { .. }) {
                    let [x0, y0, x1, y1] = SQUARE;
                    status("add-shape", unsafe { reader::reader_edit_add_shape(e, page as u32, READER_MARKUP_SQUARE, x0, y0, x1, y1, &STYLE, null) })?;
                } else {
                    let text = cstr("checked")?;
                    status("add-note", unsafe { reader::reader_edit_add_note(e, page as u32, NOTE[0], NOTE[1], text.as_ptr(), &STYLE, null) })?;
                }
                let top = app.marks(page)?.last().map(|&(_, k, r)| (k, [r.x0, r.y0, r.x1, r.y1]));
                return Ok(Reply::Added { top, after: after(app)? });
            }
            Action::Unmark { page, nth } => {
                let list = app.marks(page)?;
                let Some(&(id, _, _)) = list.get(nth) else { return Ok(Reply::NoMarkup(list.len())) };
                status("delete-annots", unsafe { reader::reader_edit_delete_annots(e, page as u32, [id].as_ptr(), 1, null) })?;
            }
            Action::Undo => status("undo", unsafe { reader::reader_edit_undo(e, null) })?,
            Action::Redo => status("redo", unsafe { reader::reader_edit_redo(e, null) })?,
            Action::Save | Action::SaveAs => {
                let mut rep = ReaderSaveReport::default();
                if matches!(action, Action::Save) {
                    status("save", unsafe { reader::reader_edit_save(e, -1, &mut rep, null) })?;
                } else {
                    let path = app.dir.join(format!("copy-{}.pdf", app.calls));
                    let key = format!("content://docs/copy-{}", app.calls);
                    let (p, k) = (cstr(&path.display().to_string())?, cstr(&key)?);
                    status("save-as", unsafe { reader::reader_edit_save_as(e, p.as_ptr(), -1, k.as_ptr(), &mut rep, null) })?;
                    (app.home, app.key) = (path, key);
                }
                let d = open_path(&app.home)?;
                let back = view(d).map_err(|f| f.message);
                unsafe { reader::reader_close(d) };
                return Ok(Reply::Saved { back, after: after(app)? });
            }
            Action::Kill { recover } => {
                if app.bug {
                    let _ = unsafe { reader::reader_edit_discard(e, null) };
                }
                app.end();
                app.doc = open_path(&app.home)?;
                app.begin()?;
                let fresh_pages = app.state()?.page_count as usize;
                let recoverable = unsafe { reader::reader_edit_recoverable(app.edit) } as usize;
                if recover {
                    status("recover", unsafe { reader::reader_edit_recover(app.edit, null) })?;
                } else {
                    status("discard", unsafe { reader::reader_edit_discard(app.edit, null) })?;
                }
                return Ok(Reply::Killed { fresh_pages, recoverable, after: after(app)? });
            }
        }
        Ok(Reply::Done(after(app)?))
    }

    fn observe(&self, app: &Phone, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let st = app.state()?;
            let marks = (0..st.page_count as usize).map(|i| Ok(app.marks(i)?.into_iter().map(|a| a.1).collect())).collect::<Result<_, Failure>>()?;
            Ok(Shown { pages: st.page_count as usize, revision: st.revision, can_undo: st.can_undo == 1, can_redo: st.can_redo == 1, unsaved: st.unsaved == 1, journaled: st.journaled == 1, marks, edited: app.edited()? })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, mut app: Phone, _ctx: &HostCtx) {
        app.end();
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct MobileTest;

impl Test for MobileTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "mobile-editing".into(),
            description: Some("The phones' edit session over the C interface: pages, markups, undo/redo, saves, and a kill recovered from the journal".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PhoneHost)
    }

    fn state(&self) -> State {
        let pages: Vec<PageM> = WIDTHS.iter().enumerate().map(|(i, &w)| PageM { w, rot: 0, marks: vec![], uid: i as u32, base: i as u32 }).collect();
        State { saved: pages.clone(), pages, uids: WIDTHS.len() as u32, ..Default::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let n = s.pages.len();
        let mut c = Vec::new();
        for (i, p) in s.pages.iter().enumerate() {
            c.push(Choice::exact(Action::Rotate { page: i, deg: 90 }));
            c.push(Choice::exact(Action::Rotate { page: i, deg: [180, 270][i % 2] }));
            c.push(Choice::exact(Action::Square { page: i }).weight(2));
            c.push(Choice::exact(Action::Note { page: i }));
            if !p.marks.is_empty() {
                c.push(Choice::exact(Action::Unmark { page: i, nth: 0 }));
                c.push(Choice::exact(Action::Unmark { page: i, nth: p.marks.len() - 1 }));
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
            c.push(Choice::exact(Action::Undo).weight(5));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(4));
        }
        c.push(Choice::exact(Action::Save).weight(2));
        c.push(Choice::exact(Action::SaveAs).weight(2));
        c.push(Choice::exact(Action::Kill { recover: true }).weight(3));
        c.push(Choice::exact(Action::Kill { recover: false }).weight(1));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        s.before = s.pages.clone();
        let edited = !matches!(action, Action::Undo | Action::Redo | Action::Save | Action::SaveAs | Action::Kill { .. });
        match &action {
            Action::Rotate { page, deg } => s.pages[*page].rot = (s.pages[*page].rot + deg).rem_euclid(360),
            Action::Delete { page } => {
                s.pages.remove(*page);
            }
            Action::Move { from, to } => {
                let m = s.pages.remove(*from);
                s.pages.insert(*to, m);
            }
            Action::Duplicate { page } => {
                let mut m = s.pages[*page].clone();
                m.uid = s.uids;
                s.uids += 1;
                s.pages.insert(page + 1, m);
            }
            Action::Square { page } => s.pages[*page].marks.push(READER_MARKUP_SQUARE),
            Action::Note { page } => s.pages[*page].marks.push(READER_MARKUP_NOTE),
            Action::Unmark { page, nth } => {
                s.pages[*page].marks.remove(*nth);
            }
            Action::Undo => {
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                s.redo.push(std::mem::replace(&mut s.pages, prev));
            }
            Action::Redo => {
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                s.undo.push(std::mem::replace(&mut s.pages, next));
            }
            Action::Save | Action::SaveAs | Action::Kill { .. } => {}
        }
        if edited {
            let before = s.before.clone();
            s.undo.push(before);
            s.redo.clear();
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &mut *w.state;
        let action: Action = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let before = s.before.clone();
        // A change: anything that moves the revision on.
        let mut changed = true;
        let after = match reply {
            Reply::NoMarkup(n) => {
                let Action::Unmark { page, .. } = action else { return Err(Failure::assert("reply", "no markup for another call")) };
                return Err(Failure::assert("unmark-finds-markup", format!("page {page} lists {n} markups")));
            }
            Reply::Done(after) => after,
            Reply::Added { top, after } => {
                // The newest is on top, where it was put on the page as shown.
                let (kind, at): (u32, &[f32]) = if matches!(action, Action::Square { .. }) { (READER_MARKUP_SQUARE, &SQUARE) } else { (READER_MARKUP_NOTE, &NOTE) };
                match top {
                    Some((k, r)) if k == kind && !placed(ReaderRect { x0: r[0], y0: r[1], x1: r[2], y1: r[3] }, at) => return Err(Failure::mismatch("markup-placed", at, r)),
                    Some((k, _)) if k == kind => {}
                    _ => return Err(Failure::mismatch("markup-on-top", kind, top.map(|t| t.0))),
                }
                after
            }
            Reply::Saved { back, after } => {
                compare("saved-file-reads-back", back.map_err(|e| Failure::assert("read-saved", e))?, &s.pages)?;
                // The saved file's pages are each their own now.
                for p in &mut s.pages {
                    p.base = p.uid;
                }
                s.saved = s.pages.clone();
                s.undo.clear();
                s.redo.clear();
                after
            }
            Reply::Killed { fresh_pages, recoverable, after } => {
                let Action::Kill { recover } = action else { return Err(Failure::assert("reply", "a kill's reply for another call")) };
                expect_eq!("killed-reopens-saved-pages", fresh_pages, s.saved.len());
                // Every unsaved step was one operation, each journaled.
                expect_eq!("recoverable", recoverable, s.undo.len());
                s.rev = 0;
                s.redo.clear();
                changed = !recover || recoverable > 0;
                if !recover {
                    s.pages = s.saved.clone();
                    s.undo.clear();
                }
                // What the restore moved is told against the file as it opened.
                if changed {
                    check_map(&after.map, &s.saved, &s.pages)?;
                }
                after
            }
        };
        if changed {
            if after.revision <= s.rev {
                return Err(Failure::mismatch("revision-grows", format!("> {}", s.rev), after.revision));
            }
            s.rev = after.revision;
        } else {
            expect_eq!("revision-still", after.revision, s.rev);
        }
        // Twins (the same page of the file, turned alike) swapped leave the page list as it was.
        let ids = |p: &[PageM]| p.iter().map(|x| (x.base, x.size())).collect::<Vec<_>>();
        let relaid = ids(&before) != ids(&s.pages);
        if !matches!(action, Action::Save | Action::SaveAs | Action::Kill { .. }) {
            check_map(&after.map, &before, &s.pages)?;
            // Must say moved when the layout changed; must not when no page moved or turned (twins
            // swapped, or a page turned full circle, may go either way).
            let still = before.iter().map(|x| (x.uid, x.rot)).eq(s.pages.iter().map(|x| (x.uid, x.rot)));
            if relaid || still {
                expect_eq!("pages-moved", after.pages_moved, relaid);
            }
        } else if matches!(action, Action::Kill { .. }) && ids(&s.saved) != ids(&s.pages) && !after.pages_moved {
            // A restore's moves are told against the file the new session opened.
            return Err(Failure::mismatch("pages-moved-after-restore", 1, 0));
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let app = shown.map_err(|e| Failure::assert("read-session", e))?;
        let unsaved = !s.undo.is_empty();
        expect_eq!("page-count", app.pages, s.pages.len());
        expect_eq!("revision", app.revision, s.rev);
        expect_eq!("can-undo", app.can_undo, unsaved);
        expect_eq!("can-redo", app.can_redo, !s.redo.is_empty());
        expect_eq!("unsaved", app.unsaved, unsaved);
        expect_eq!("journaled", app.journaled, unsaved);
        let live = app.marks.into_iter().zip(&s.pages).map(|(marks, p)| View { size: p.size(), marks }).collect();
        compare("session-markups", live, &s.pages)?;
        compare("edited-document", app.edited, &s.pages)?;
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(MobileTest)]
}
