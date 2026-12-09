//! A tablet's tab strip as the iPad and the Android tablet run it: `reader_core::tabs` through the
//! C interface (reader_tabs_*), with real documents and edit sessions (reader_open_path,
//! reader_edit_*) for the loaded tabs, a stand-in player, and the saved JSON kept on every
//! `persist` as SceneStorage or preferences would. The host carries out every effect as an app
//! does; the test keeps what a person expects and checks it after every step: which tab shows,
//! where each tab's reader stands, each document's edits (in its session, in its file only after
//! Save, back from the journal after leaving, a kill or a closed window), that nothing is written
//! unasked or lost but by Don't Save or Discard, and what plays and what's muted. Another app
//! changes, moves or deletes files under unsaved edits, and the person renames documents: the
//! edits come back onto the bytes they were made on, the changed file is written only by Replace,
//! a copy leaves it as it was, and a tab with journaled edits is never dropped as gone.

use reader::{READER_FIT_CHANGED, READER_FIT_MISSING, READER_FIT_SAME, READER_MARKUP_SQUARE, ReaderDocument, ReaderEdit, ReaderEditState, ReaderMarkupStyle, ReaderPageAnnot, ReaderSaveReport, ReaderStatus, ReaderTabs};
use reader_core::tabs::{Camera, Choice as Answer, Effect, Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

use crate::common;

/// Planted in this host, not in the core: leaving saves every edited document, as the phones
/// once did. Proves the checks can fail.
const BUG: &str = "save-on-leave";
const HOST: &str = "tablet";
const DOCS: usize = 6;
const SQUARE: [f32; 4] = [30.0, 50.0, 120.0, 80.0];
const STYLE: ReaderMarkupStyle = ReaderMarkupStyle { color: [0.1, 0.3, 0.9], opacity: 1.0, width: 2.0 };
/// Offsets and zooms a JSON round trip keeps exactly.
const OFFSETS: [f32; 4] = [0.0, 0.25, 0.5, 0.75];
const ZOOMS: [f32; 3] = [1.0, 1.5, 2.0];

fn pages(doc: usize) -> u32 {
    2 + (doc % 3) as u32
}

/// Odd documents play a video (paused when hidden), even ones a sound (heard in the background).
fn video(doc: usize) -> bool {
    doc % 2 == 1
}

/// A document's reference: which fixture, and how many times it was renamed (its file's name).
fn doc_ref(doc: usize, name: u32) -> String {
    format!("doc-{doc}.{name}")
}

fn title(doc: usize, name: u32) -> String {
    format!("Document {doc} ({name})")
}

fn doc_of(r: &str) -> Result<(usize, u32), Failure> {
    r.strip_prefix("doc-")
        .and_then(|n| n.split_once('.'))
        .and_then(|(d, n)| Some((d.parse().ok()?, n.parse().ok()?)))
        .filter(|&(d, _)| d < DOCS)
        .ok_or_else(|| Failure::assert("doc-ref", r.to_string()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Open { doc: usize },
    Select { id: u64 },
    Step { by: i32 },
    Nth { n: u32 },
    Close { id: u64 },
    CloseOthers { id: u64 },
    Answer { choice: u8 },
    /// Save in the close prompt, and the save fails (its folder isn't writable).
    SaveFails,
    Move { id: u64, to: usize },
    Reopen,
    Camera { page: u32, offset: u8, zoom: u8 },
    /// A rectangle on the shown tab's first page.
    Edit,
    Play,
    Stop,
    Mute { muted: bool },
    Background,
    Memory,
    /// The reader goes to Home.
    Leave,
    /// Back from Home to the reader.
    Back,
    /// The process dies: nothing ends, nothing saves; the app starts again from the saved JSON.
    Kill,
    /// The system closes the window: it leaves, its state is gone, its documents are opened again.
    CloseWindow,
    /// Another app rewrites a document's file.
    External { doc: usize },
    /// The person renames a tab's document: its file moves, its journal and the tab follow.
    Rename { id: u64, doc: usize },
    /// Another app moves a document with unsaved edits away (or deletes it): the app can't find it.
    Delete { doc: usize },
    /// The shown tab's document changed or went under its edits, and the person answers:
    /// 0 Save as a Copy, 1 Replace, 2 Discard (changed); 3 Save As (gone).
    Resolve { doc: usize, choice: u8 },
}

fn camera_of(page: u32, offset: u8, zoom: u8) -> Camera {
    Camera { page, offset: OFFSETS[offset as usize % OFFSETS.len()], zoom: ZOOMS[zoom as usize % ZOOMS.len()] }
}

/// A tab as the person expects it.
#[derive(Clone, Debug, Serialize)]
pub struct TabM {
    id: u64,
    doc: usize,
    camera: Camera,
    edited: bool,
    loaded: bool,
    playing: bool,
    muted: bool,
}

#[derive(Default, Serialize)]
pub struct State {
    tabs: Vec<TabM>,
    active: Option<u64>,
    closed: Vec<(TabM, usize)>,
    asking: VecDeque<u64>,
    next_id: u64,
    /// At Home: no tab shows.
    home: bool,
    /// Each document's rectangles not saved (in its session or its journal), and in its file.
    pending: [u32; DOCS],
    saved: [u32; DOCS],
    /// Bumped by every write the person asked for (or another app made): the file may change
    /// only then.
    writes: [u32; DOCS],
    /// The file as last read, and the writes it had seen then.
    seen: [Option<(u64, u32)>; DOCS],
    /// Each document's renames: its reference and its file's name.
    names: [u32; DOCS],
    /// The file holds other bytes than the ones its unsaved edits were made on.
    changed: [bool; DOCS],
    /// The file isn't where the app knows it.
    missing: [bool; DOCS],
}

impl State {
    fn index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_index(&self) -> Option<usize> {
        self.active.and_then(|a| self.index(a))
    }

    /// The tab on screen.
    fn visible(&self) -> Option<u64> {
        if self.home { None } else { self.active_index().filter(|&i| self.tabs[i].loaded).map(|i| self.tabs[i].id) }
    }

    /// No file and no journal: there's nothing to open, and the tab goes as gone.
    fn dead(&self, doc: usize) -> bool {
        self.missing[doc] && self.pending[doc] == 0
    }

    /// What the app's reader shows of a loaded document's fit (READER_FIT_*).
    fn fit(&self, doc: usize) -> u32 {
        if self.missing[doc] {
            READER_FIT_MISSING
        } else if self.changed[doc] && self.pending[doc] > 0 {
            READER_FIT_CHANGED
        } else {
            READER_FIT_SAME
        }
    }

    fn show(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        if let Some(b) = self.active_index()
            && self.tabs[b].id != id
        {
            // A hidden video pauses; a sound plays on.
            let t = &mut self.tabs[b];
            if video(t.doc) {
                t.playing = false;
            }
        }
        self.active = Some(id);
        let t = &mut self.tabs[i];
        if !t.loaded {
            t.loaded = true;
            // Its journal comes back with it.
            if self.pending[t.doc] > 0 {
                t.edited = true;
            }
            // Nothing to open it from: the app says it's gone, and the tab goes (not to Recently
            // Closed).
            let doc = t.doc;
            if self.dead(doc) {
                self.remove(i);
            }
        }
    }

    fn remove(&mut self, i: usize) -> TabM {
        let mut t = self.tabs.remove(i);
        (t.loaded, t.playing, t.muted) = (false, false, false);
        self.asking.retain(|&a| a != t.id);
        if self.active == Some(t.id) {
            self.active = None;
            if let Some(n) = self.tabs.get(i).or_else(|| i.checked_sub(1).and_then(|l| self.tabs.get(l))).map(|n| n.id) {
                self.show(n);
            }
        }
        t
    }

    fn close_now(&mut self, i: usize) {
        let t = self.remove(i);
        self.closed.push((t, i));
        if self.closed.len() > 10 {
            self.closed.remove(0);
        }
    }

    fn ask_next(&mut self) {
        while let Some(&id) = self.asking.front() {
            match self.index(id) {
                Some(i) if self.tabs[i].edited => {
                    self.show(id);
                    return;
                }
                Some(i) => self.close_now(i),
                None => {
                    self.asking.pop_front();
                }
            }
        }
    }

    fn close(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        if !self.tabs[i].edited {
            self.close_now(i);
        } else if !self.asking.contains(&id) {
            let idle = self.asking.is_empty();
            self.asking.push_back(id);
            if idle {
                self.ask_next();
            }
        }
    }

    fn open(&mut self, doc: usize) {
        self.home = false;
        if let Some(id) = self.tabs.iter().find(|t| t.doc == doc).map(|t| t.id) {
            self.show(id);
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let at = self.active_index().map_or(self.tabs.len(), |i| i + 1);
        self.tabs.insert(at, TabM { id, doc, camera: Camera::default(), edited: false, loaded: false, playing: false, muted: false });
        self.show(id);
    }

    fn start(&mut self) {
        self.home = false;
        if let Some(id) = self.active.filter(|&a| self.index(a).is_some()).or_else(|| self.tabs.first().map(|t| t.id)) {
            self.show(id);
        }
    }

    /// The app's process ends: what was saved comes back, nothing loaded, playing, muted or asked.
    fn kill(&mut self) {
        for t in &mut self.tabs {
            (t.loaded, t.playing, t.muted) = (false, false, false);
        }
        self.asking.clear();
        self.start();
    }

    fn leave(&mut self) {
        for t in &mut self.tabs {
            (t.loaded, t.playing) = (false, false);
        }
        self.asking.clear();
        self.home = true;
    }
}

/// What a step's reply says, as the host reads it.
#[derive(Deserialize)]
struct StepReply {
    effects: Vec<Effect>,
    view: Option<Value>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Player {
    playing: bool,
    muted: bool,
}

struct Session {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    d: usize,
    /// The reference it was opened from.
    r: String,
}

pub struct Tablet {
    tabs: *mut ReaderTabs,
    dir: PathBuf,
    journals: PathBuf,
    sessions: BTreeMap<u64, Session>,
    cameras: BTreeMap<u64, Camera>,
    players: BTreeMap<u64, Player>,
    shown: Option<u64>,
    prompt: Option<u64>,
    /// The strip as the last reply with a view drew it.
    strip: Option<Value>,
    persisted: Option<Vec<u8>>,
    fail_save: bool,
    bug: bool,
    /// Each file's hash and its rectangles when last counted.
    counted: [(u64, u32); DOCS],
    externals: u32,
    names: [u32; DOCS],
    /// Tabs whose load found nothing to open, told gone: their effects until then go nowhere.
    failed: BTreeSet<u64>,
    /// Files no one may write any more (a changed file saved as a copy, a file moved away), with
    /// their hashes.
    kept: Vec<(PathBuf, u64)>,
    /// Sessions a kill left behind: never touched again, ended only when the trial closes (a
    /// dead process's files close with it; here they'd run the host out of descriptors).
    dead: Vec<Session>,
}

// SAFETY: the handles are used from one thread at a time (tear calls hooks in turn), which the
// interface allows.
unsafe impl Send for Tablet {}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

fn cstr(s: &str) -> Result<CString, Failure> {
    CString::new(s).map_err(|e| Failure::assert("c-string", e.to_string()))
}

/// A ReaderString's bytes, and the string freed.
fn take(s: *mut reader::ReaderString) -> Vec<u8> {
    let mut n = 0;
    let p = unsafe { reader::reader_string_utf8(s, &mut n) };
    let out = if p.is_null() { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
    unsafe { reader::reader_string_free(s) };
    out
}

fn new_tabs(saved: Option<&[u8]>) -> Result<*mut ReaderTabs, Failure> {
    let mut t = ptr::null_mut();
    let (p, n) = saved.map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
    status("tabs-new", unsafe { reader::reader_tabs_new(p, n, &mut t) })?;
    Ok(t)
}

fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}

fn squares(list: &[ReaderPageAnnot]) -> u32 {
    list.iter().filter(|a| a.kind == READER_MARKUP_SQUARE).count() as u32
}

impl Tablet {
    fn path(&self, doc: usize) -> PathBuf {
        self.file(doc, self.names[doc])
    }

    fn file(&self, doc: usize, name: u32) -> PathBuf {
        self.dir.join("docs").join(doc.to_string()).join(format!("{name}.pdf"))
    }

    /// A document and its edit session from reference `r` (its file, its journal's key), and how
    /// many journaled edits wait for it. A stale reference's file isn't there: it fails.
    fn begin(&self, r: &str) -> Result<(Session, u32), Failure> {
        let (d, name) = doc_of(r)?;
        self.begin_at(&self.file(d, name), r)
    }

    fn begin_at(&self, path: &Path, r: &str) -> Result<(Session, u32), Failure> {
        let (d, _) = doc_of(r)?;
        let c = cstr(&path.display().to_string())?;
        let mut document = ptr::null_mut();
        status("open", unsafe { reader::reader_open_path(c.as_ptr(), ptr::null(), 0, &mut document) })?;
        let (j, k) = (cstr(&self.journals.display().to_string())?, cstr(r)?);
        let mut edit = ptr::null_mut();
        status("edit-begin", unsafe { reader::reader_edit_begin(document, ptr::null(), 0, j.as_ptr(), k.as_ptr(), &mut edit) })?;
        let n = unsafe { reader::reader_edit_recoverable(edit) };
        Ok((Session { doc: document, edit, d, r: r.to_string() }, n))
    }

    /// A document whose file is gone, from its journal and the bytes kept with it; None without one.
    fn begin_journal(&self, r: &str) -> Result<Option<(Session, u32)>, Failure> {
        let (d, _) = doc_of(r)?;
        let (j, k) = (cstr(&self.journals.display().to_string())?, cstr(r)?);
        let mut edit = ptr::null_mut();
        match unsafe { reader::reader_edit_begin_journal(j.as_ptr(), k.as_ptr(), ptr::null(), 0, &mut edit) } {
            ReaderStatus::Io => Ok(None),
            s => {
                status("edit-begin-journal", s)?;
                let n = unsafe { reader::reader_edit_recoverable(edit) };
                Ok(Some((Session { doc: ptr::null_mut(), edit, d, r: r.to_string() }, n)))
            }
        }
    }

    /// One event, then every event its effects lead to (a load's recovery, a save's outcome, a
    /// hidden video pausing), as an app's main loop would.
    fn send(&mut self, first: Event) -> Result<(), Failure> {
        let mut queue = VecDeque::from([first]);
        let mut n = 0;
        while let Some(event) = queue.pop_front() {
            n += 1;
            if n > 500 {
                return Err(Failure::assert("effects-settle", "more than 500 events from one action"));
            }
            let json = common::ok("event-json", serde_json::to_vec(&event))?;
            let mut out = ptr::null_mut();
            status("tabs-step", unsafe { reader::reader_tabs_step(self.tabs, json.as_ptr(), json.len(), &mut out) })?;
            let reply: StepReply = common::ok("reply-json", serde_json::from_slice(&take(out)))?;
            if let Some(v) = reply.view {
                self.strip = Some(v);
            }
            for e in reply.effects {
                self.execute(e, &mut queue)?;
            }
        }
        Ok(())
    }

    fn session(&self, id: u64, what: &str) -> Result<&Session, Failure> {
        self.sessions.get(&id).ok_or_else(|| Failure::assert(format!("{what}-loaded"), format!("tab {id} isn't loaded")))
    }

    fn execute(&mut self, e: Effect, queue: &mut VecDeque<Event>) -> Result<(), Failure> {
        match &e {
            Effect::Release { id } if self.failed.remove(id) => return Ok(()),
            Effect::Show { id } | Effect::Hide { id } | Effect::Mute { id, .. } | Effect::Trim { id } | Effect::Ask { id } if self.failed.contains(id) => return Ok(()),
            _ => {}
        }
        match e {
            Effect::Load { id, doc, camera } => {
                if self.sessions.contains_key(&id) {
                    return Err(Failure::assert("load-once", format!("tab {id} loaded twice")));
                }
                let (d, name) = doc_of(&doc)?;
                // Same or changed: the file, the edits recovered onto the bytes they were made
                // on. Gone: from the journal and those bytes. Neither: gone, and the tab goes.
                let opened = if self.file(d, name).exists() { Some(self.begin(&doc)?) } else { self.begin_journal(&doc)? };
                let Some((session, n)) = opened else {
                    self.failed.insert(id);
                    queue.push_back(Event::Gone { id });
                    return Ok(());
                };
                // The journal comes back on its own: no prompt on a tablet's restore.
                if n > 0 {
                    status("recover", unsafe { reader::reader_edit_recover(session.edit, ptr::null_mut()) })?;
                }
                self.sessions.insert(id, session);
                self.cameras.insert(id, camera);
                self.players.insert(id, Player::default());
                queue.push_back(Event::Loaded { id });
                if n > 0 {
                    queue.push_back(Event::Edited { id, edited: true });
                }
            }
            Effect::Show { id } => {
                self.session(id, "show")?;
                self.shown = Some(id);
            }
            Effect::Hide { id } => {
                if self.shown == Some(id) {
                    self.shown = None;
                }
                let d = self.session(id, "hide")?.d;
                if let Some(p) = self.players.get_mut(&id)
                    && p.playing
                    && video(d)
                {
                    p.playing = false;
                    queue.push_back(Event::Playing { id, playing: false });
                }
            }
            Effect::Ask { id } => {
                self.session(id, "ask")?;
                self.prompt = Some(id);
            }
            Effect::Save { id } => {
                let (edit, d) = {
                    let s = self.session(id, "save")?;
                    (s.edit, s.d)
                };
                let mut rep = ReaderSaveReport::default();
                let ok = if std::mem::take(&mut self.fail_save) {
                    let folder = self.path(d).parent().map(Path::to_path_buf).unwrap_or_default();
                    writable(&folder, false)?;
                    let s = unsafe { reader::reader_edit_save(edit, -1, &mut rep, ptr::null_mut()) };
                    writable(&folder, true)?;
                    if s == ReaderStatus::Ok {
                        return Err(Failure::assert("save-fails", "a save into a folder that can't be written succeeded"));
                    }
                    false
                } else {
                    // A file changed or gone under the edits refuses, writing nothing: the app
                    // offers Copy, Replace or Discard (Save As when gone) instead.
                    match unsafe { reader::reader_edit_save(edit, -1, &mut rep, ptr::null_mut()) } {
                        ReaderStatus::Changed | ReaderStatus::Gone => false,
                        s => {
                            status("save", s)?;
                            true
                        }
                    }
                };
                self.prompt = None;
                queue.push_back(Event::Saved { id, ok });
            }
            Effect::Discard { id } => {
                let edit = self.session(id, "discard")?.edit;
                status("discard", unsafe { reader::reader_edit_discard(edit, ptr::null_mut()) })?;
                self.prompt = None;
            }
            Effect::Release { id } => {
                let s = self.sessions.remove(&id).ok_or_else(|| Failure::assert("release-loaded", format!("tab {id} isn't loaded")))?;
                unsafe {
                    reader::reader_edit_end(s.edit);
                    reader::reader_close(s.doc);
                }
                self.cameras.remove(&id);
                self.players.remove(&id);
                if self.shown == Some(id) {
                    self.shown = None;
                }
                if self.prompt == Some(id) {
                    self.prompt = None;
                }
            }
            Effect::Pause { id } => {
                if let Some(p) = self.players.get_mut(&id) {
                    p.playing = false;
                }
            }
            Effect::Mute { id, muted } => {
                self.players.get_mut(&id).ok_or_else(|| Failure::assert("mute-loaded", format!("tab {id} isn't loaded")))?.muted = muted;
            }
            Effect::Trim { id } => {
                self.session(id, "trim")?;
                if self.shown == Some(id) {
                    return Err(Failure::assert("trim-hidden", format!("the shown tab {id} was trimmed")));
                }
            }
            Effect::Persist => {
                let mut out = ptr::null_mut();
                status("tabs-saved", unsafe { reader::reader_tabs_saved(self.tabs, &mut out) })?;
                self.persisted = Some(take(out));
            }
        }
        Ok(())
    }

    /// Every edited session saved, as the planted bug's app does on its way to Home.
    fn save_all(&mut self) {
        for s in self.sessions.values() {
            let mut st = ReaderEditState::default();
            unsafe { reader::reader_edit_state(s.edit, &mut st) };
            if st.unsaved == 1 {
                let mut rep = ReaderSaveReport::default();
                let _ = unsafe { reader::reader_edit_save(s.edit, -1, &mut rep, ptr::null_mut()) };
            }
        }
    }

    /// The saved tabs' documents, in strip order.
    fn window_docs(&self) -> Result<Vec<String>, Failure> {
        let mut out = ptr::null_mut();
        status("tabs-saved", unsafe { reader::reader_tabs_saved(self.tabs, &mut out) })?;
        let v: Value = common::ok("saved-json", serde_json::from_slice(&take(out)))?;
        Ok(v["tabs"].as_array().into_iter().flatten().filter_map(|t| t["doc"].as_str().map(str::to_string)).collect())
    }

    /// Each file's hash and rectangles, counted again only when its bytes changed.
    fn files(&mut self) -> Result<Vec<Option<(u64, u32)>>, Failure> {
        for (path, h) in &self.kept {
            let now = std::fs::read(path).map(|b| hash(&b)).ok();
            if now != Some(*h) {
                return Err(Failure::assert("kept-file-untouched", format!("{} was written or removed", path.display())));
            }
        }
        let mut out = Vec::new();
        for d in 0..DOCS {
            if !self.path(d).exists() {
                out.push(None);
                continue;
            }
            let bytes = common::ok("read-file", std::fs::read(self.path(d)))?;
            let h = hash(&bytes);
            if h != self.counted[d].0 {
                let c = cstr(&self.path(d).display().to_string())?;
                let mut doc = ptr::null_mut();
                status("open-file", unsafe { reader::reader_open_path(c.as_ptr(), ptr::null(), 0, &mut doc) })?;
                let k = unsafe { reader::reader_document_annots(doc, 0, ptr::null_mut(), 0) };
                let mut list = vec![ReaderPageAnnot::default(); k];
                unsafe { reader::reader_document_annots(doc, 0, list.as_mut_ptr(), k) };
                unsafe { reader::reader_close(doc) };
                self.counted[d] = (h, squares(&list));
            }
            out.push(Some(self.counted[d]));
        }
        Ok(out)
    }

    /// Keeps `path`'s bytes as they are now: nothing may write them again.
    fn keep(&mut self, path: PathBuf) -> Result<(), Failure> {
        let h = hash(&common::ok("read-kept", std::fs::read(&path))?);
        self.kept.push((path, h));
        Ok(())
    }

    /// The loaded tab showing document `d`.
    fn tab_of(&self, d: usize) -> Option<u64> {
        self.sessions.iter().find(|(_, s)| s.d == d).map(|(&id, _)| id)
    }
}

/// Makes a folder writable again, or not, so a save into it fails as on a full or read-only disk.
fn writable(folder: &Path, yes: bool) -> Result<(), Failure> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        common::ok("chmod", std::fs::set_permissions(folder, std::fs::Permissions::from_mode(if yes { 0o755 } else { 0o555 })))
    }
    #[cfg(not(unix))]
    {
        let file = folder.join("doc.pdf");
        let mut p = common::ok("permissions", std::fs::metadata(&file))?.permissions();
        p.set_readonly(!yes);
        common::ok("set-readonly", std::fs::set_permissions(&file, p))
    }
}

/// What the host did: each file as it reads after the step (hash, rectangles).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    files: Vec<Option<(u64, u32)>>,
}

/// A loaded tab as the app holds it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Live {
    doc: String,
    camera: Camera,
    squares: u32,
    unsaved: bool,
    journaled: bool,
    fit: u32,
    player: Player,
}

/// The app as a person would see it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    strip: Option<Value>,
    saved: Value,
    shown: Option<u64>,
    prompt: Option<u64>,
    live: BTreeMap<u64, Live>,
}

pub struct TabletHost;

impl Host for TabletHost {
    type App = Tablet;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Tablet, Failure> {
        let dir = common::trial_dir(ctx, "tablet-tabs")?;
        for d in 0..DOCS {
            let folder = dir.join("docs").join(d.to_string());
            common::ok("fixture-dir", std::fs::create_dir_all(&folder))?;
            let widths: Vec<u32> = (0..pages(d)).map(|p| 200 + 40 * d as u32 + 10 * p).collect();
            common::ok("fixture", std::fs::write(folder.join("0.pdf"), common::pages_by_width(&widths)))?;
        }
        Ok(Tablet {
            tabs: new_tabs(None)?,
            journals: dir.join("journals"),
            dir,
            sessions: BTreeMap::new(),
            cameras: BTreeMap::new(),
            players: BTreeMap::new(),
            shown: None,
            prompt: None,
            strip: None,
            persisted: None,
            fail_save: false,
            bug: ctx.bug.as_deref() == Some(BUG),
            counted: [(0, 0); DOCS],
            names: [0; DOCS],
            dead: Vec::new(),
            failed: BTreeSet::new(),
            kept: Vec::new(),
            externals: 0,
        })
    }

    fn act(&self, app: &mut Tablet, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let shown = app.shown;
        match action {
            Action::Open { doc } => app.send(Event::Open { doc: doc_ref(doc, app.names[doc]), title: title(doc, app.names[doc]), camera: None })?,
            Action::Select { id } => app.send(Event::Select { id })?,
            Action::Step { by } => app.send(Event::Step { by })?,
            Action::Nth { n } => app.send(Event::Nth { n })?,
            Action::Close { id } => app.send(Event::Close { id })?,
            Action::CloseOthers { id } => app.send(Event::CloseOthers { id })?,
            Action::Answer { choice } => {
                app.prompt = None;
                app.send(Event::Answer { choice: [Answer::Save, Answer::DontSave, Answer::Cancel][choice as usize % 3] })?;
            }
            Action::SaveFails => {
                app.fail_save = true;
                app.prompt = None;
                app.send(Event::Answer { choice: Answer::Save })?;
                app.fail_save = false;
            }
            Action::Move { id, to } => app.send(Event::Move { id, to })?,
            Action::Reopen => app.send(Event::Reopen)?,
            Action::Camera { page, offset, zoom } => {
                if let Some(id) = shown {
                    let camera = camera_of(page, offset, zoom);
                    app.cameras.insert(id, camera);
                    app.send(Event::Camera { id, camera })?;
                }
            }
            Action::Edit => {
                if let Some(id) = shown {
                    let e = app.session(id, "edit")?.edit;
                    let [x0, y0, x1, y1] = SQUARE;
                    status("add-shape", unsafe { reader::reader_edit_add_shape(e, 0, READER_MARKUP_SQUARE, x0, y0, x1, y1, &STYLE, ptr::null_mut()) })?;
                    app.send(Event::Edited { id, edited: true })?;
                }
            }
            Action::Play | Action::Stop => {
                if let Some(id) = shown {
                    let playing = matches!(action, Action::Play);
                    if let Some(p) = app.players.get_mut(&id) {
                        p.playing = playing;
                    }
                    app.send(Event::Playing { id, playing })?;
                }
            }
            Action::Mute { muted } => {
                if let Some(id) = shown {
                    app.send(Event::Mute { id, muted })?;
                }
            }
            Action::Background => app.send(Event::Background)?,
            Action::Memory => app.send(Event::Memory)?,
            Action::Leave => {
                if app.bug {
                    app.save_all();
                }
                app.send(Event::Leave)?;
                (app.shown, app.prompt) = (None, None);
            }
            Action::Back => app.send(Event::Start)?,
            Action::Kill => {
                // Nothing ends: the sessions, documents and players are left as a dead process
                // leaves them, and only what was persisted comes back.
                let dead = std::mem::take(&mut app.sessions);
                app.dead.extend(dead.into_values());
                app.cameras.clear();
                app.players.clear();
                (app.shown, app.prompt, app.strip) = (None, None, None);
                app.tabs = new_tabs(app.persisted.as_deref())?;
                app.send(Event::Start)?;
            }
            Action::CloseWindow => {
                let docs = app.window_docs()?;
                app.send(Event::Leave)?;
                (app.shown, app.prompt, app.strip, app.persisted) = (None, None, None, None);
                unsafe { reader::reader_tabs_free(app.tabs) };
                app.tabs = new_tabs(None)?;
                for doc in docs {
                    let (d, name) = doc_of(&doc)?;
                    app.send(Event::Open { doc, title: title(d, name), camera: None })?;
                }
            }
            Action::External { doc } => {
                app.externals += 1;
                let mut bytes = common::ok("read-file", std::fs::read(app.path(doc)))?;
                bytes.extend_from_slice(format!("% changed by another app {}\n", app.externals).as_bytes());
                common::ok("external-write", std::fs::write(app.path(doc), bytes))?;
            }
            Action::Rename { id, doc } => {
                let mut out = ptr::null_mut();
                status("tabs-saved", unsafe { reader::reader_tabs_saved(app.tabs, &mut out) })?;
                let v: Value = common::ok("saved-json", serde_json::from_slice(&take(out)))?;
                let tab = v["tabs"].as_array().into_iter().flatten().find(|t| t["id"].as_u64() == Some(id));
                let ours = tab.and_then(|t| t["doc"].as_str()).and_then(|r| doc_of(r).ok()).is_some_and(|(d, _)| d == doc);
                if ours && app.path(doc).exists() {
                    let (from, old) = (app.path(doc), doc_ref(doc, app.names[doc]));
                    app.names[doc] += 1;
                    let (to, r) = (app.path(doc), doc_ref(doc, app.names[doc]));
                    common::ok("rename-file", std::fs::rename(&from, &to))?;
                    let (p, k) = (cstr(&to.display().to_string())?, cstr(&r)?);
                    if let Some(s) = app.sessions.get_mut(&id) {
                        // The open session reads on; its saves and its journal follow the file.
                        status("moved", unsafe { reader::reader_edit_moved(s.edit, p.as_ptr()) })?;
                        status("rekey", unsafe { reader::reader_edit_rekey(s.edit, k.as_ptr()) })?;
                        s.r = r.clone();
                    } else {
                        // Not loaded: its journal, if any, moves under the new name without a save.
                        let (s, n) = app.begin_at(&to, &old)?;
                        let moved = (|| {
                            if n > 0 {
                                status("recover", unsafe { reader::reader_edit_recover(s.edit, ptr::null_mut()) })?;
                            }
                            status("rekey", unsafe { reader::reader_edit_rekey(s.edit, k.as_ptr()) })
                        })();
                        unsafe {
                            reader::reader_edit_end(s.edit);
                            reader::reader_close(s.doc);
                        }
                        moved?;
                    }
                    app.send(Event::Renamed { id, doc: r, title: title(doc, app.names[doc]) })?;
                }
            }
            Action::Delete { doc } => {
                if app.path(doc).exists() {
                    app.externals += 1;
                    let away = app.dir.join("docs").join(doc.to_string()).join(format!("away-{}.pdf", app.externals));
                    common::ok("move-away", std::fs::rename(app.path(doc), &away))?;
                    app.keep(away)?;
                }
            }
            Action::Resolve { doc, choice } => {
                let Some(id) = app.tab_of(doc).filter(|&id| app.shown == Some(id)) else { return Ok(Reply { files: app.files()? }) };
                let edit = app.sessions[&id].edit;
                let fit = unsafe { reader::reader_edit_fit(edit) };
                let mut st = ReaderEditState::default();
                status("edit-state", unsafe { reader::reader_edit_state(edit, &mut st) })?;
                let mut rep = ReaderSaveReport::default();
                match choice {
                    0 | 3 if (fit == READER_FIT_CHANGED || choice == 3 && fit == READER_FIT_MISSING) && st.unsaved == 1 && (choice == 3) == (fit == READER_FIT_MISSING) => {
                        // A copy (or Save As): a new file the tab goes on with; a changed file stays
                        // as the other app left it.
                        if fit == READER_FIT_CHANGED {
                            app.keep(app.path(doc))?;
                        }
                        app.names[doc] += 1;
                        let (path, r) = (app.path(doc), doc_ref(doc, app.names[doc]));
                        let (p, k) = (cstr(&path.display().to_string())?, cstr(&r)?);
                        status("save-as", unsafe { reader::reader_edit_save_as(edit, p.as_ptr(), -1, k.as_ptr(), &mut rep, ptr::null_mut()) })?;
                        app.sessions.get_mut(&id).map(|s| s.r = r.clone());
                        app.send(Event::Renamed { id, doc: r, title: title(doc, app.names[doc]) })?;
                        app.send(Event::Edited { id, edited: false })?;
                    }
                    1 if fit == READER_FIT_CHANGED && st.unsaved == 1 => {
                        status("save-over", unsafe { reader::reader_edit_save_over(edit, -1, &mut rep, ptr::null_mut()) })?;
                        app.send(Event::Edited { id, edited: false })?;
                    }
                    2 if fit == READER_FIT_CHANGED && st.unsaved == 1 => {
                        status("discard", unsafe { reader::reader_edit_discard(edit, ptr::null_mut()) })?;
                        app.send(Event::Edited { id, edited: false })?;
                    }
                    _ => {}
                }
            }
        }
        Ok(Reply { files: app.files()? })
    }

    fn observe(&self, app: &Tablet, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let mut out = ptr::null_mut();
            status("tabs-saved", unsafe { reader::reader_tabs_saved(app.tabs, &mut out) })?;
            let saved: Value = common::ok("saved-json", serde_json::from_slice(&take(out)))?;
            let mut live = BTreeMap::new();
            for (&id, s) in &app.sessions {
                let mut st = ReaderEditState::default();
                status("edit-state", unsafe { reader::reader_edit_state(s.edit, &mut st) })?;
                let mut a = ptr::null_mut();
                status("edit-annots", unsafe { reader::reader_edit_annots(s.edit, 0, &mut a) })?;
                let mut n = 0;
                let items = unsafe { reader::reader_annots_items(a, &mut n) };
                let sq = if items.is_null() { 0 } else { unsafe { std::slice::from_raw_parts(items, n) }.iter().filter(|i| i.kind == READER_MARKUP_SQUARE).count() as u32 };
                unsafe { reader::reader_annots_free(a) };
                let camera = app.cameras.get(&id).copied().unwrap_or_default();
                let player = app.players.get(&id).copied().unwrap_or_default();
                let fit = unsafe { reader::reader_edit_fit(s.edit) };
                live.insert(id, Live { doc: s.r.clone(), camera, squares: sq, unsaved: st.unsaved == 1, journaled: st.journaled == 1, fit, player });
            }
            Ok(Shown { strip: app.strip.clone(), saved, shown: app.shown, prompt: app.prompt, live })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, mut app: Tablet, _ctx: &HostCtx) {
        for s in std::mem::take(&mut app.sessions).into_values().chain(std::mem::take(&mut app.dead)) {
            unsafe {
                reader::reader_edit_end(s.edit);
                reader::reader_close(s.doc);
            }
        }
        unsafe { reader::reader_tabs_free(app.tabs) };
        let _ = writable(&app.dir, true);
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct TabletTabsTest;

impl Test for TabletTabsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "tablet-tabs".into(),
            description: Some("A tablet's tab strip over the C interface with real documents, edit sessions and a stand-in player: prompts, saves, kills, leaving and media".into()),
            max_steps: Some(40),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, TabletHost)
    }

    fn state(&self) -> State {
        State { next_id: 1, ..Default::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        // The system and another app don't wait for the person.
        c.push(Choice::exact(Action::Background));
        c.push(Choice::exact(Action::Memory));
        c.push(Choice::exact(Action::Kill).weight(2));
        for d in 0..DOCS {
            let open = s.tabs.iter().any(|t| t.doc == d && t.loaded);
            // Under unsaved edits, loaded or not; a clean open document isn't changed under its
            // reader (the app reloads one, outside this model).
            if !s.missing[d] && (s.pending[d] > 0 || !open) {
                c.push(Choice::exact(Action::External { doc: d }).weight(2));
            }
            if !s.missing[d] && s.pending[d] > 0 {
                c.push(Choice::exact(Action::Delete { doc: d }));
            }
        }
        if !s.asking.is_empty() {
            c.push(Choice::exact(Action::Answer { choice: 0 }).weight(3));
            c.push(Choice::exact(Action::Answer { choice: 1 }).weight(3));
            c.push(Choice::exact(Action::Answer { choice: 2 }).weight(2));
            c.push(Choice::exact(Action::SaveFails));
            c.push(Choice::exact(Action::CloseWindow));
            return c;
        }
        for d in (0..DOCS).filter(|&d| !s.dead(d)) {
            c.push(Choice::exact(Action::Open { doc: d }).weight(2));
        }
        if s.home {
            if !s.tabs.is_empty() {
                c.push(Choice::exact(Action::Back).weight(3));
            }
            return c;
        }
        c.push(Choice::exact(Action::CloseWindow));
        if !s.tabs.is_empty() {
            c.push(Choice::exact(Action::Leave).weight(2));
        }
        if !s.closed.is_empty() {
            c.push(Choice::exact(Action::Reopen).weight(2));
        }
        for (i, t) in s.tabs.iter().enumerate() {
            c.push(Choice::exact(Action::Select { id: t.id }));
            c.push(Choice::exact(Action::Close { id: t.id }).weight(2));
            if s.tabs.len() > 1 {
                c.push(Choice::exact(Action::Move { id: t.id, to: (i + 1) % s.tabs.len() }));
            }
            if !s.missing[t.doc] {
                c.push(Choice::exact(Action::Rename { id: t.id, doc: t.doc }));
            }
        }
        if s.tabs.len() > 1 {
            c.push(Choice::exact(Action::Step { by: 1 }));
            c.push(Choice::exact(Action::Step { by: -1 }));
            c.push(Choice::exact(Action::Nth { n: 0 }));
            c.push(Choice::exact(Action::Nth { n: 8 }));
            if let Some(a) = s.active {
                c.push(Choice::exact(Action::CloseOthers { id: a }).weight(2));
            }
        }
        if let Some(i) = s.visible().and_then(|v| s.index(v)) {
            let t = &s.tabs[i];
            c.push(Choice::exact(Action::Edit).weight(4));
            for p in 0..pages(t.doc) {
                c.push(Choice::exact(Action::Camera { page: p, offset: (p + 1) as u8, zoom: p as u8 }));
            }
            c.push(Choice::exact(Action::Play).weight(2));
            c.push(Choice::exact(Action::Stop));
            c.push(Choice::exact(Action::Mute { muted: !t.muted }));
            match s.fit(t.doc) {
                READER_FIT_CHANGED => (0..3).for_each(|choice| c.push(Choice::exact(Action::Resolve { doc: t.doc, choice }).weight(2))),
                READER_FIT_MISSING if s.pending[t.doc] > 0 => c.push(Choice::exact(Action::Resolve { doc: t.doc, choice: 3 }).weight(2)),
                _ => {}
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let visible = s.visible().and_then(|v| s.index(v));
        match &action {
            Action::Open { doc } => s.open(*doc),
            Action::Select { id } => s.show(*id),
            Action::Step { by } => {
                let n = s.tabs.len() as i64;
                if n > 0 {
                    let from = s.active_index().map_or(0, |i| i as i64);
                    let id = s.tabs[(from + *by as i64).rem_euclid(n) as usize].id;
                    s.show(id);
                }
            }
            Action::Nth { n } => {
                let i = if *n >= 8 { s.tabs.len().checked_sub(1) } else { Some(*n as usize) };
                if let Some(id) = i.and_then(|i| s.tabs.get(i)).map(|t| t.id) {
                    s.show(id);
                }
            }
            Action::Close { id } => s.close(*id),
            Action::CloseOthers { id } => {
                if s.index(*id).is_some() {
                    s.show(*id);
                    let others: Vec<u64> = s.tabs.iter().map(|t| t.id).filter(|t| t != id).collect();
                    for o in others {
                        s.close(o);
                    }
                }
            }
            Action::Answer { choice } => {
                if let Some(&id) = s.asking.front() {
                    let i = s.index(id).ok_or_else(|| Failure::assert("asked-tab", "the asked tab isn't in the strip"))?;
                    let d = s.tabs[i].doc;
                    match choice % 3 {
                        // The file changed or went: the save refuses, writing nothing, and the
                        // tab stays edited for Copy, Replace or Discard (Save As).
                        0 if s.changed[d] || s.missing[d] => s.asking.clear(),
                        0 => {
                            s.saved[d] += std::mem::take(&mut s.pending[d]);
                            s.writes[d] += 1;
                            s.tabs[i].edited = false;
                            s.asking.pop_front();
                            s.close_now(i);
                            s.ask_next();
                        }
                        1 => {
                            // The one way an edit goes: Don't Save.
                            s.pending[d] = 0;
                            s.changed[d] = false;
                            s.tabs[i].edited = false;
                            s.asking.pop_front();
                            s.close_now(i);
                            s.ask_next();
                        }
                        _ => s.asking.clear(),
                    }
                }
            }
            Action::SaveFails => s.asking.clear(),
            Action::Move { id, to } => {
                if let Some(i) = s.index(*id) {
                    let to = (*to).min(s.tabs.len() - 1);
                    let t = s.tabs.remove(i);
                    s.tabs.insert(to, t);
                }
            }
            Action::Reopen => {
                if let Some((t, at)) = s.closed.pop() {
                    s.home = false;
                    if let Some(id) = s.tabs.iter().find(|x| x.doc == t.doc).map(|x| x.id) {
                        s.show(id);
                    } else {
                        let id = t.id;
                        let at = at.min(s.tabs.len());
                        s.tabs.insert(at, t);
                        s.show(id);
                    }
                }
            }
            Action::Camera { page, offset, zoom } => {
                if let Some(i) = visible {
                    s.tabs[i].camera = camera_of(*page, *offset, *zoom);
                }
            }
            Action::Edit => {
                if let Some(i) = visible {
                    s.pending[s.tabs[i].doc] += 1;
                    s.tabs[i].edited = true;
                }
            }
            Action::Play => {
                if let Some(i) = visible {
                    for t in &mut s.tabs {
                        t.playing = false;
                    }
                    s.tabs[i].playing = true;
                }
            }
            Action::Stop => {
                if let Some(i) = visible {
                    s.tabs[i].playing = false;
                }
            }
            Action::Mute { muted } => {
                if let Some(i) = visible {
                    s.tabs[i].muted = *muted;
                }
            }
            Action::Background => {
                for t in &mut s.tabs {
                    t.playing = false;
                }
            }
            Action::Memory => {}
            Action::Leave => s.leave(),
            Action::Back => s.start(),
            Action::Kill => s.kill(),
            Action::CloseWindow => {
                let docs: Vec<usize> = s.tabs.iter().map(|t| t.doc).collect();
                s.leave();
                (s.tabs, s.active, s.closed, s.next_id) = (Vec::new(), None, Vec::new(), 1);
                for d in docs {
                    s.open(d);
                }
            }
            Action::External { doc } => {
                s.writes[*doc] += 1;
                if s.pending[*doc] > 0 {
                    s.changed[*doc] = true;
                }
            }
            Action::Rename { id, doc } => {
                if s.index(*id).is_some_and(|i| s.tabs[i].doc == *doc) && !s.missing[*doc] {
                    s.names[*doc] += 1;
                }
            }
            Action::Delete { doc } => s.missing[*doc] = true,
            Action::Resolve { doc, choice } => {
                let d = *doc;
                if let Some(i) = visible.filter(|&i| s.tabs[i].doc == d) {
                    let fit = s.fit(d);
                    match choice {
                        0 | 3 if fit == [READER_FIT_CHANGED, READER_FIT_MISSING][(*choice == 3) as usize] && s.pending[d] > 0 => {
                            // A new file under a new name, which the tab goes on with.
                            s.names[d] += 1;
                            s.saved[d] += std::mem::take(&mut s.pending[d]);
                            (s.changed[d], s.missing[d]) = (false, false);
                            s.writes[d] += 1;
                            s.tabs[i].edited = false;
                        }
                        1 if fit == READER_FIT_CHANGED => {
                            s.saved[d] += std::mem::take(&mut s.pending[d]);
                            s.changed[d] = false;
                            s.writes[d] += 1;
                            s.tabs[i].edited = false;
                        }
                        // Discard: the edits go, and the reader goes on from the file as it is.
                        2 if fit == READER_FIT_CHANGED => {
                            s.pending[d] = 0;
                            s.changed[d] = false;
                            s.tabs[i].edited = false;
                        }
                        _ => {}
                    }
                }
            }
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, _sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &mut *w.state;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        for (d, file) in reply.files.iter().enumerate() {
            // A file moved away reads nowhere; one is never written back where it was.
            expect_eq!(&format!("file-{d}-there"), file.is_some(), !s.missing[d]);
            let Some((h, squares)) = *file else { continue };
            // The file holds what was saved, and changes only when asked to (or by another app).
            expect_eq!(&format!("file-{d}-saved-edits"), squares, s.saved[d]);
            match s.seen[d] {
                Some((was, writes)) if writes == s.writes[d] && was != h => {
                    return Err(Failure::assert("nothing-written-unasked", format!("document {d}'s file changed without a save")));
                }
                Some((was, writes)) if writes != s.writes[d] && was == h => {
                    return Err(Failure::assert("saved-file-written", format!("document {d}'s file didn't change on its save")));
                }
                _ => s.seen[d] = Some((h, s.writes[d])),
            }
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let app = shown.map_err(|e| Failure::assert("read-app", e))?;

        // Every tab's dot is its document's unsaved edits, wherever they are.
        for t in &s.tabs {
            if t.edited != (s.pending[t.doc] > 0) {
                return Err(Failure::mismatch(format!("model-edited-{}", t.doc), s.pending[t.doc] > 0, t.edited));
            }
        }

        // What a relaunch would restore: order, documents, cameras, dots, the active tab, Recently
        // Closed.
        let tabs: Vec<Value> = s.tabs.iter().map(|t| serde_json::json!([t.id, doc_ref(t.doc, s.names[t.doc]), title(t.doc, s.names[t.doc]), t.camera.page, t.camera.offset, t.camera.zoom, t.edited])).collect();
        let got: Vec<Value> = app.saved["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| serde_json::json!([t["id"], t["doc"], t["title"], t["camera"]["page"], t["camera"]["offset"], t["camera"]["zoom"], t["edited"]]))
            .collect();
        expect_eq!("saved-tabs", got, tabs);
        expect_eq!("saved-active", app.saved["active"].as_u64(), s.active);
        let closed: Vec<Value> = s.closed.iter().map(|(t, i)| serde_json::json!([t.id, doc_ref(t.doc, s.names[t.doc]), i])).collect();
        let got: Vec<Value> = app.saved["closed"].as_array().into_iter().flatten().map(|c| serde_json::json!([c["tab"]["id"], c["tab"]["doc"], c["index"]])).collect();
        expect_eq!("recently-closed", got, closed);

        // The strip as last drawn from a reply: no change went by without its view.
        let audio = |t: &TabM| if t.muted { Value::from("muted") } else if t.playing { Value::from("playing") } else { Value::Null };
        let strip = serde_json::json!({
            "tabs": s.tabs.iter().map(|t| serde_json::json!({ "id": t.id, "title": title(t.doc, s.names[t.doc]), "edited": t.edited, "audio": audio(t) })).collect::<Vec<_>>(),
            "active": s.active,
            "closed": s.closed.len(),
        });
        match &app.strip {
            Some(v) => expect_eq!("strip", v, &strip),
            None if s.tabs.is_empty() && s.closed.is_empty() => {}
            None => return Err(Failure::assert("strip", "no strip drawn")),
        }

        expect_eq!("visible-tab", app.shown, s.visible());
        expect_eq!("prompt", app.prompt, s.asking.front().copied());

        // The loaded tabs, each with its session, camera and player.
        let loaded: Vec<u64> = s.tabs.iter().filter(|t| t.loaded).map(|t| t.id).collect();
        expect_eq!("loaded-tabs", app.live.keys().copied().collect::<Vec<_>>(), {
            let mut l = loaded;
            l.sort();
            l
        });
        let mut playing = 0;
        for (id, live) in &app.live {
            let t = &s.tabs[s.index(*id).ok_or_else(|| Failure::assert("loaded-in-strip", format!("tab {id}")))?];
            let d = t.doc;
            expect_eq!(&format!("tab-{id}-document"), &live.doc, &doc_ref(d, s.names[d]));
            expect_eq!(&format!("tab-{id}-camera"), live.camera, t.camera);
            // No edit lost: the session holds what's saved and every unsaved edit, journaled.
            expect_eq!(&format!("tab-{id}-session-edits"), live.squares, s.saved[d] + s.pending[d]);
            expect_eq!(&format!("tab-{id}-unsaved"), live.unsaved, s.pending[d] > 0);
            expect_eq!(&format!("tab-{id}-journaled"), live.journaled, s.pending[d] > 0);
            expect_eq!(&format!("tab-{id}-fit"), live.fit, s.fit(d));
            expect_eq!(&format!("tab-{id}-player"), live.player, Player { playing: t.playing, muted: t.muted });
            playing += live.player.playing as usize;
        }
        if playing > 1 {
            return Err(Failure::assert("one-tab-plays", format!("{playing} tabs play")));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(TabletTabsTest)]
}