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
use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use tear_host::{Choice, Ctx, ErasedTest, Failure, Test, TestInfo, expect_eq};

use crate::common;

/// Planted in this host, not in the core: a kill drops the journal first, as if the app
/// discarded on its way out. Proves the checks can fail.
const BUG: &str = "kill-discards";
/// A markup added to one copy of a duplicated page shows on every copy.
const DUPLICATE_BUG: &str = "duplicate-shares-annotations";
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
#[derive(Debug, PartialEq, Serialize)]
struct View {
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
}

pub struct Phone {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    dir: PathBuf,
    journals: PathBuf,
    home: PathBuf,
    key: String,
    bug: bool,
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

/// Compares what a reader sees with the model; markups differing only on pages with a twin are
/// the known duplicate bug.
fn compare(name: &str, got: Vec<View>, pages: &[PageM]) -> Result<(), Failure> {
    let want = expected(pages);
    if got.len() == want.len() && got.iter().zip(&want).enumerate().all(|(i, (g, w))| g.size == w.size && (g.marks == w.marks || twinned(pages, i))) && got != want {
        return Err(Failure::known_bug(DUPLICATE_BUG));
    }
    expect_eq!(name, got, want);
    Ok(())
}

fn twinned(pages: &[PageM], i: usize) -> bool {
    pages.iter().enumerate().any(|(j, p)| j != i && p.base == pages[i].base)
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

pub struct MobileTest;

impl Test for MobileTest {
    type App = Phone;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "mobile-editing".into(),
            description: Some("The phones' edit session over the C interface: pages, markups, undo/redo, saves, and a kill recovered from the journal".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            services: None,
            rounds: None,
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Phone, Failure> {
        let dir = common::trial_dir(ctx, "mobile")?;
        let home = dir.join("doc.pdf");
        common::ok("fixture", std::fs::write(&home, common::pages_by_width(&WIDTHS)))?;
        let pages: Vec<PageM> = WIDTHS.iter().enumerate().map(|(i, &w)| PageM { w, rot: 0, marks: vec![], uid: i as u32, base: i as u32 }).collect();
        ctx.state = State { saved: pages.clone(), pages, uids: WIDTHS.len() as u32, ..Default::default() };
        let doc = open_path(&home)?;
        let mut app = Phone { doc, edit: ptr::null_mut(), journals: dir.join("journals"), dir, home, key: "content://docs/doc".into(), bug: ctx.bug.as_deref() == Some(BUG) };
        app.begin()?;
        Ok(app)
    }

    fn choices(&self, _app: &Phone, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
        let n = s.pages.len();
        let mut c = Vec::new();
        for (i, p) in s.pages.iter().enumerate() {
            c.push(Choice::exact(Action::Rotate { page: i, deg: 90 }));
            c.push(Choice::exact(Action::Rotate { page: i, deg: [180, 270][i % 2] }));
            // Markups on a page with a twin hit the known duplicate bug and end the run; left out
            // so runs go on past duplicates (the mask stays for what still reaches it).
            let twin = twinned(&s.pages, i);
            if !twin {
                c.push(Choice::exact(Action::Square { page: i }).weight(2));
                c.push(Choice::exact(Action::Note { page: i }));
            }
            if !p.marks.is_empty() && !twin {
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

    fn act(&self, app: &mut Phone, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let step = ctx.step;
        let s = &mut ctx.state;
        let before = s.pages.clone();
        let e = app.edit;
        let null = ptr::null_mut();
        let mut reply = json!("ok");
        // An edit: a new undo step. A change: anything that moves the revision on.
        let (mut edited, mut changed) = (true, true);
        match action {
            Action::Rotate { page, deg } => {
                status("rotate", unsafe { reader::reader_edit_rotate_pages(e, [page as u32].as_ptr(), 1, deg, null) })?;
                s.pages[page].rot = (s.pages[page].rot + deg).rem_euclid(360);
            }
            Action::Delete { page } => {
                let order: Vec<u32> = (0..s.pages.len() as u32).filter(|&i| i as usize != page).collect();
                app.set_pages(&order)?;
                s.pages.remove(page);
            }
            Action::Move { from, to } => {
                let mut order: Vec<u32> = (0..s.pages.len() as u32).collect();
                let p = order.remove(from);
                order.insert(to, p);
                app.set_pages(&order)?;
                let m = s.pages.remove(from);
                s.pages.insert(to, m);
            }
            Action::Duplicate { page } => {
                let mut order: Vec<u32> = (0..s.pages.len() as u32).collect();
                order.insert(page + 1, page as u32);
                app.set_pages(&order)?;
                let mut m = s.pages[page].clone();
                m.uid = s.uids;
                s.uids += 1;
                s.pages.insert(page + 1, m);
            }
            Action::Square { page } | Action::Note { page } => {
                let (kind, at): (u32, &[f32]) = if matches!(action, Action::Square { .. }) {
                    let [x0, y0, x1, y1] = SQUARE;
                    status("add-shape", unsafe { reader::reader_edit_add_shape(e, page as u32, READER_MARKUP_SQUARE, x0, y0, x1, y1, &STYLE, null) })?;
                    (READER_MARKUP_SQUARE, &SQUARE)
                } else {
                    let text = cstr("checked")?;
                    status("add-note", unsafe { reader::reader_edit_add_note(e, page as u32, NOTE[0], NOTE[1], text.as_ptr(), &STYLE, null) })?;
                    (READER_MARKUP_NOTE, &NOTE)
                };
                // The newest is on top, where it was put on the page as shown.
                let top = app.marks(page)?.last().copied();
                match top {
                    Some((_, k, r)) if k == kind && !placed(r, at) => return Err(Failure::mismatch("markup-placed", at, [r.x0, r.y0, r.x1, r.y1])),
                    Some((_, k, _)) if k == kind => {}
                    _ => return Err(Failure::mismatch("markup-on-top", kind, top.map(|t| t.1))),
                }
                s.pages[page].marks.push(kind);
            }
            Action::Unmark { page, nth } => {
                let list = app.marks(page)?;
                let Some(&(id, _, _)) = list.get(nth) else {
                    return Err(if twinned(&s.pages, page) { Failure::known_bug(DUPLICATE_BUG) } else { Failure::assert("unmark-finds-markup", format!("page {page} lists {} markups", list.len())) });
                };
                status("delete-annots", unsafe { reader::reader_edit_delete_annots(e, page as u32, [id].as_ptr(), 1, null) })?;
                s.pages[page].marks.remove(nth);
            }
            Action::Undo => {
                edited = false;
                status("undo", unsafe { reader::reader_edit_undo(e, null) })?;
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                s.redo.push(std::mem::replace(&mut s.pages, prev));
            }
            Action::Redo => {
                edited = false;
                status("redo", unsafe { reader::reader_edit_redo(e, null) })?;
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                s.undo.push(std::mem::replace(&mut s.pages, next));
            }
            Action::Save | Action::SaveAs => {
                edited = false;
                let mut rep = ReaderSaveReport::default();
                if matches!(action, Action::Save) {
                    status("save", unsafe { reader::reader_edit_save(e, -1, &mut rep, null) })?;
                } else {
                    let path = app.dir.join(format!("copy-{step}.pdf"));
                    let key = format!("content://docs/copy-{step}");
                    let (p, k) = (cstr(&path.display().to_string())?, cstr(&key)?);
                    status("save-as", unsafe { reader::reader_edit_save_as(e, p.as_ptr(), -1, k.as_ptr(), &mut rep, null) })?;
                    (app.home, app.key) = (path, key);
                }
                let d = open_path(&app.home)?;
                let back = view(d);
                unsafe { reader::reader_close(d) };
                compare("saved-file-reads-back", back?, &s.pages)?;
                // The saved file's pages are each their own now.
                for p in &mut s.pages {
                    p.base = p.uid;
                }
                s.saved = s.pages.clone();
                s.undo.clear();
                s.redo.clear();
                reply = json!({ "incremental": rep.incremental, "bytes": rep.bytes });
            }
            Action::Kill { recover } => {
                edited = false;
                if app.bug {
                    let _ = unsafe { reader::reader_edit_discard(e, null) };
                }
                app.end();
                app.doc = open_path(&app.home)?;
                app.begin()?;
                let fresh = app.state()?;
                expect_eq!("killed-reopens-saved-pages", fresh.page_count as usize, s.saved.len());
                let n = unsafe { reader::reader_edit_recoverable(app.edit) };
                // Every unsaved step was one operation, each journaled.
                expect_eq!("recoverable", n as usize, s.undo.len());
                s.rev = 0;
                s.redo.clear();
                changed = !recover || n > 0;
                if recover {
                    status("recover", unsafe { reader::reader_edit_recover(app.edit, null) })?;
                } else {
                    status("discard", unsafe { reader::reader_edit_discard(app.edit, null) })?;
                    s.pages = s.saved.clone();
                    s.undo.clear();
                }
                // What the restore moved is told against the file as it opened.
                if changed {
                    check_map(&app.page_map(), &s.saved, &s.pages)?;
                }
                reply = json!({ "recoverable": n });
            }
        }
        let st = app.state()?;
        if changed {
            if st.revision <= s.rev {
                return Err(Failure::mismatch("revision-grows", format!("> {}", s.rev), st.revision));
            }
            s.rev = st.revision;
        } else {
            expect_eq!("revision-still", st.revision, s.rev);
        }
        // Twins (the same page of the file, turned alike) swapped leave the page list as it was.
        let ids = |p: &[PageM]| p.iter().map(|x| (x.base, x.size())).collect::<Vec<_>>();
        let relaid = ids(&before) != ids(&s.pages);
        if edited || matches!(action, Action::Undo | Action::Redo) {
            check_map(&app.page_map(), &before, &s.pages)?;
            // Must say moved when the layout changed; must not when no page moved or turned (twins
            // swapped, or a page turned full circle, may go either way).
            let still = before.iter().map(|x| (x.uid, x.rot)).eq(s.pages.iter().map(|x| (x.uid, x.rot)));
            if relaid || still {
                expect_eq!("pages-moved", st.pages_moved == 1, relaid);
            }
        } else if matches!(action, Action::Kill { .. }) && ids(&s.saved) != ids(&s.pages) && st.pages_moved != 1 {
            // A restore's moves are told against the file the new session opened.
            return Err(Failure::mismatch("pages-moved-after-restore", 1, st.pages_moved));
        }
        if edited {
            s.undo.push(before);
            s.redo.clear();
        }
        Ok(reply)
    }

    fn check(&self, app: &Phone, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        let st = app.state()?;
        let unsaved = !s.undo.is_empty();
        expect_eq!("page-count", st.page_count as usize, s.pages.len());
        expect_eq!("revision", st.revision, s.rev);
        expect_eq!("can-undo", st.can_undo == 1, unsaved);
        expect_eq!("can-redo", st.can_redo == 1, !s.redo.is_empty());
        expect_eq!("unsaved", st.unsaved == 1, unsaved);
        expect_eq!("journaled", st.journaled == 1, unsaved);
        let live = (0..s.pages.len())
            .map(|i| Ok(View { size: s.pages[i].size(), marks: app.marks(i)?.into_iter().map(|a| a.1).collect() }))
            .collect::<Result<Vec<_>, Failure>>()?;
        compare("session-markups", live, &s.pages)?;
        compare("edited-document", app.edited()?, &s.pages)?;
        Ok(())
    }

    fn observe(&self, app: &Phone) -> Value {
        let st = app.state().ok();
        json!({
            "state": st.map(|s| json!({ "revision": s.revision, "pages": s.page_count, "moved": s.pages_moved, "undo": s.can_undo, "redo": s.can_redo, "unsaved": s.unsaved, "journaled": s.journaled })),
            "edited": app.edited().ok(),
            "page_map": app.page_map(),
        })
    }

    fn close(&self, mut app: Phone) {
        app.end();
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(MobileTest)]
}
