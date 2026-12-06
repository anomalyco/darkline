//! Scanning, from the feeder to the document: pages from the fake eSCL scanner (over real HTTP,
//! through reader-scan's eSCL backend) with its jams, double feeds, busy spells and empty feeder,
//! and runs cancelled partway; the pages kept in a scan draft (the C interface's scan session,
//! reopened after a restart); the draft put into an edit session's document as one undo step,
//! undone, redone, saved, and restored from the journal after a crash. The test keeps the fake's
//! paper, the draft's pages and the document's page sizes, and checks the scanner, the draft (and
//! its manifest on disk) and the session against them after every step.

#[path = "../../crates/scan/dev/escl_fake.rs"]
#[allow(dead_code, clippy::all)]
mod escl_fake;

use crate::common;
use reader::{
    READER_PAGE_SIZES_EXACT, ReaderEdit, ReaderEditState, ReaderScan, ReaderScanPageInfo, ReaderScanWord, ReaderSize, ReaderStatus, reader_close, reader_edit_begin, reader_edit_document,
    reader_edit_end, reader_edit_insert_scan, reader_edit_recover, reader_edit_recoverable, reader_edit_redo, reader_edit_save, reader_edit_state, reader_edit_undo, reader_last_error,
    reader_open_path, reader_page_count, reader_page_sizes, reader_scan_add, reader_scan_close, reader_scan_delete, reader_scan_discard, reader_scan_move, reader_scan_open, reader_scan_page,
    reader_scan_page_count, reader_scan_set, reader_scan_set_words,
};
use reader_scan::{Backend, Cancel, Connection, Device, DeviceId, DeviceInfo, Event, Feeder, Scanners, Settings, Side, Source, State as Scanner};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in the core: a run that ends in an error loses the pages it handed
/// over. Proves the checks can fail.
const BUG: &str = "drop-pages-on-error";
/// The document's own pages, told apart by their widths (each 500 points high).
const WIDTHS: [u32; 2] = [200, 300];
const MAX_DRAFT: usize = 8;
const MAX_DOC: usize = 16;
const UUID: &str = "4509a320-00a0-008f-00b6-002507510eca";
const SCANNER: &str = "scanner";
const APP: &str = "app";

/// One fake scanner for the process (its listener lives as long as the process): the scanner host
/// resets its paper each trial, and the app reaches it at its address.
fn fake() -> &'static escl_fake::Fake {
    static F: OnceLock<escl_fake::Fake> = OnceLock::new();
    F.get_or_init(|| escl_fake::Fake::start(escl_fake::Script { reports_feeder: true, images: Arc::new(vec![escl_fake::jpeg(0)]), ..Default::default() }))
}

/// The paper handled from outside, as the fake's /control takes it.
fn control(body: &str) -> Result<(), Failure> {
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(("127.0.0.1", fake().port)).map_err(|e| Failure::assert("fake-control", e.to_string()))?;
    let mut out = String::new();
    write!(c, "POST /control HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len()).and_then(|_| c.read_to_string(&mut out).map(|_| ())).map_err(|e| Failure::assert("fake-control", e.to_string()))?;
    if !out.starts_with("HTTP/1.1 200") {
        return Err(Failure::assert("fake-control", out));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum Paper {
    #[default]
    Empty,
    Loaded,
    Jam,
    DoubleFeed,
}

/// The fake's feeder as the test set it up.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Fake {
    pub sheets: u32,
    pub jam: Option<u32>,
    pub double: Option<u32>,
    pub busy: bool,
    pub paper: Paper,
}

impl Fake {
    fn load(&mut self, n: u32) {
        self.sheets = n;
        self.paper = if n > 0 { Paper::Loaded } else { Paper::Empty };
    }

    fn clear(&mut self) {
        (self.jam, self.double) = (None, None);
        self.load(self.sheets);
    }

    /// How a run should end: the pages handed over and the error's code. A feeder that jams or
    /// double-feeds stops the run (the pages before stand); the glass doesn't use the feeder.
    fn run(&mut self, feeder: bool, duplex: bool, cancel_after: Option<u32>) -> (u32, Option<&'static str>) {
        if feeder {
            match self.paper {
                Paper::Jam => return (0, Some("paper_jam")),
                Paper::DoubleFeed => return (0, Some("double_feed")),
                Paper::Empty => return (0, Some("no_paper")),
                Paper::Loaded => {}
            }
        }
        if self.busy {
            return (0, Some("scanner_busy"));
        }
        if !feeder {
            return (1, (cancel_after == Some(0)).then_some("cancelled"));
        }
        let mut sent = 0;
        loop {
            if self.jam == Some(sent) {
                self.paper = Paper::Jam;
                return (sent, Some("paper_jam"));
            }
            if self.double == Some(sent) {
                self.paper = Paper::DoubleFeed;
                return (sent, Some("double_feed"));
            }
            let back = duplex && sent % 2 == 1;
            if !back && self.sheets == 0 {
                self.paper = Paper::Empty;
                return (sent, (sent == 0).then_some("no_paper"));
            }
            if back || !duplex {
                self.sheets -= 1;
            }
            sent += 1;
            if cancel_after == Some(sent - 1) {
                return (sent, Some("cancelled"));
            }
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DraftPage {
    pub mode: u32,
    pub turn: u32,
    pub words: u32,
    /// Processed since the draft was opened: its turn as found is known.
    pub made: bool,
}

/// A page's size as shown, in points.
type Size = [f32; 2];

#[derive(Default, Serialize)]
pub struct State {
    pub fake: Fake,
    pub draft: Vec<DraftPage>,
    pub doc: Vec<Size>,
    /// Each step's document before it, and the operations it took.
    pub undo: Vec<(Vec<Size>, usize)>,
    pub redo: Vec<(Vec<Size>, usize)>,
    /// The scan under way: the pages it should hand over and its error's code.
    pub scanning: Option<(u32, Option<String>)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Load { sheets: u32 },
    Jam { at: u32 },
    DoubleFeed { at: u32 },
    Busy { on: bool },
    Clear,
    Scan { feeder: bool, duplex: bool, cancel_after: Option<u32> },
    Discover,
    Set { page: usize, mode: u32, turn: u32 },
    Words { page: usize },
    Retake { page: usize },
    Move { from: usize, to: usize },
    Delete { page: usize },
    RestartDraft,
    DiscardDraft,
    Insert { at: usize },
    Undo,
    Redo,
    Save,
    Crash,
}

pub struct App {
    dir: PathBuf,
    device: Mutex<Box<dyn Device>>,
    scan: *mut ReaderScan,
    edit: *mut ReaderEdit,
    bug: bool,
}

// The handles are used by one hook at a time.
unsafe impl Send for App {}

impl App {
    fn file(&self) -> PathBuf {
        self.dir.join("doc.pdf")
    }
    fn draft(&self) -> PathBuf {
        self.dir.join("draft")
    }
}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the C interface's last error, a NUL-terminated string of this thread's.
    let why = unsafe { CStr::from_ptr(reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {why}")))
}

fn c_path(p: &Path) -> CString {
    CString::new(p.to_string_lossy().as_bytes()).unwrap_or_default()
}

fn open_scan(dir: &Path) -> Result<*mut ReaderScan, Failure> {
    let mut scan = std::ptr::null_mut();
    status("scan-open", unsafe { reader_scan_open(c_path(dir).as_ptr(), &mut scan) })?;
    Ok(scan)
}

fn open_edit(file: &Path, journals: &Path) -> Result<*mut ReaderEdit, Failure> {
    let mut doc = std::ptr::null_mut();
    status("open-document", unsafe { reader_open_path(c_path(file).as_ptr(), std::ptr::null(), 0, &mut doc) })?;
    let mut edit = std::ptr::null_mut();
    let r = unsafe { reader_edit_begin(doc, std::ptr::null(), 0, c_path(journals).as_ptr(), std::ptr::null(), &mut edit) };
    unsafe { reader_close(doc) };
    status("edit-begin", r)?;
    Ok(edit)
}

fn edit_state(edit: *mut ReaderEdit) -> Result<ReaderEditState, Failure> {
    let mut st = ReaderEditState::default();
    status("edit-state", unsafe { reader_edit_state(edit, &mut st) })?;
    Ok(st)
}

fn info(scan: *mut ReaderScan, page: usize) -> Result<ReaderScanPageInfo, Failure> {
    let mut i = ReaderScanPageInfo::default();
    status("scan-page", unsafe { reader_scan_page(scan, page as u32, &mut i) })?;
    Ok(i)
}

/// Every page's size, as shown, of a document handle (closed here).
fn sizes_of(doc: *mut reader::ReaderDocument) -> Result<Vec<Size>, Failure> {
    let n = unsafe { reader_page_count(doc) } as usize;
    let mut out = vec![ReaderSize { width: 0.0, height: 0.0 }; n];
    let mut exact = 0;
    let r = unsafe { reader_page_sizes(doc, READER_PAGE_SIZES_EXACT, std::ptr::null(), 0, out.as_mut_ptr(), n, &mut exact) };
    unsafe { reader_close(doc) };
    status("page-sizes", r)?;
    Ok(out.iter().map(|s| [s.width, s.height]).collect())
}

fn edited_sizes(edit: *mut ReaderEdit) -> Result<Vec<Size>, Failure> {
    let mut doc = std::ptr::null_mut();
    status("edit-document", unsafe { reader_edit_document(edit, &mut doc) })?;
    sizes_of(doc)
}

fn file_sizes(file: &Path) -> Result<Vec<Size>, Failure> {
    let mut doc = std::ptr::null_mut();
    status("open-saved", unsafe { reader_open_path(c_path(file).as_ptr(), std::ptr::null(), 0, &mut doc) })?;
    sizes_of(doc)
}

/// Sizes the same to a twentieth of a point (one is f32 arithmetic, the other a written number).
fn same_sizes(name: &str, observed: &[Size], expected: &[Size]) -> Result<(), Failure> {
    let close = observed.len() == expected.len() && observed.iter().zip(expected).all(|(a, b)| (a[0] - b[0]).abs() < 0.05 && (a[1] - b[1]).abs() < 0.05);
    if !close {
        return Err(Failure::mismatch(name, expected, observed));
    }
    Ok(())
}

/// The draft's pages as its manifest on disk has them.
fn manifest(dir: &Path) -> Result<Vec<(u64, u64, usize)>, Failure> {
    let text = std::fs::read(dir.join("manifest.json")).map_err(|e| Failure::assert("manifest-read", e.to_string()))?;
    let v: Value = serde_json::from_slice(&text).map_err(|e| Failure::assert("manifest-read", e.to_string()))?;
    let pages = v["pages"].as_array().cloned().unwrap_or_default();
    Ok(pages.iter().map(|p| (p["mode"].as_u64().unwrap_or(0), p["turn"].as_u64().unwrap_or(0), p["words"].as_array().map_or(0, Vec::len))).collect())
}

/// A backend that reports the scanners it's given, and opens them through eSCL: two of them see
/// the fake, under different ids and differently written uuids.
struct Listed {
    name: &'static str,
    found: Vec<DeviceInfo>,
}

impl Backend for Listed {
    fn name(&self) -> &'static str {
        self.name
    }
    fn discover(&self, _: Duration, _: &Cancel, found: &mut dyn FnMut(DeviceInfo)) -> reader_scan::Result<()> {
        self.found.iter().cloned().for_each(found);
        Ok(())
    }
    fn open(&self, _: &DeviceId) -> reader_scan::Result<Box<dyn Device>> {
        reader_scan::escl::Backend::new().open(&DeviceId::new("escl", &fake().url))
    }
}

fn listing(id: DeviceId, uuid: String) -> DeviceInfo {
    DeviceInfo { id, name: "Fake MFP-9000".into(), connection: Connection::Network, uuid: Some(uuid), address: Some("127.0.0.1".into()) }
}

/// The fake scanner's paper, handled from outside.
pub struct ScannerHost;

impl Host for ScannerHost {
    type App = ();
    type Action = Action;
    type Reply = Value;
    type Snap = ();

    fn open(&self, _ctx: &HostCtx) -> Result<(), Failure> {
        control("load=0,clear,busy=0")
    }

    fn act(&self, _app: &mut (), action: Action, _ctx: &HostCtx) -> Result<Value, Failure> {
        match action {
            Action::Load { sheets } => control(&format!("load={sheets}"))?,
            Action::Jam { at } => control(&format!("jam={at}"))?,
            Action::DoubleFeed { at } => control(&format!("double={at}"))?,
            Action::Busy { on } => control(&format!("busy={}", on as u32))?,
            Action::Clear => control("clear")?,
            _ => return Err(Failure::assert("scanner-action", "an app action reached the scanner")),
        }
        Ok(json!("ok"))
    }
}

/// What the app answers: a scan's pages, events and error; what discovery found; a retake's
/// index; the pages put in; the saved file's pages; what a restart recovered.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    pub pages: u32,
    pub error: Option<String>,
    pub events: Vec<String>,
    pub found: Vec<String>,
    pub opened: Option<String>,
    pub index: Option<usize>,
    pub draft_gone: Option<bool>,
    pub sizes: Vec<Size>,
    pub recovered: usize,
}

/// The scanner as the app's device sees it, the draft (its pages and its manifest on disk) and the
/// edit session (its state and its document's pages), each or what reading it failed with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snap {
    pub scanner: Result<String, String>,
    pub draft: Result<Vec<(u32, u32, u32, u32)>, String>,
    pub on_disk: Result<Vec<(u64, u64, usize)>, String>,
    pub edit: Result<(usize, bool, bool, bool, bool), String>,
    pub document: Result<Vec<Size>, String>,
}

fn read<T>(r: Result<T, Failure>) -> Result<T, String> {
    r.map_err(|f| format!("{}: {}", f.name.unwrap_or_default(), f.message))
}

/// The scanning app: its eSCL device, the scan draft and the edit session (the C interface's).
pub struct AppHost;

impl Host for AppHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let dir = common::trial_dir(ctx, "scan")?;
        std::fs::write(dir.join("doc.pdf"), common::pages_by_width(&WIDTHS)).map_err(|e| Failure::assert("tmp", e.to_string()))?;
        let scanners = Scanners::with(vec![Arc::new(reader_scan::escl::Backend::new())]);
        let device = common::ok("device-open", scanners.open(&DeviceId::new("escl", &fake().url)))?;
        let scan = open_scan(&dir.join("draft"))?;
        let edit = open_edit(&dir.join("doc.pdf"), &dir.join("journals"))?;
        Ok(App { dir, device: Mutex::new(device), scan, edit, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        let mut reply = Reply::default();
        match action {
            Action::Load { .. } | Action::Jam { .. } | Action::DoubleFeed { .. } | Action::Busy { .. } | Action::Clear => return Err(Failure::assert("app-action", "the scanner's paper reached the app")),
            Action::Scan { feeder, duplex, cancel_after } => {
                let settings = Settings { source: if feeder { Source::Feeder } else { Source::Flatbed }, duplex, ..Settings::default() };
                let cancel = Cancel::new();
                let (mut events, mut pages) = (Vec::new(), Vec::new());
                let r = app.device.lock().unwrap_or_else(|e| e.into_inner()).scan(&settings, &cancel, &mut |e| {
                    events.push(match &e {
                        Event::PageStarted { page, side } => format!("started {page} {side:?}"),
                        Event::Page(p) => {
                            pages.push(p.image.data.clone());
                            if cancel_after == Some(p.page) {
                                cancel.cancel();
                            }
                            format!("page {} {:?}", p.page, p.side)
                        }
                        Event::Warning(w) => format!("warning {}", w.message),
                        Event::Done(d) => format!("done {}", d.pages),
                    })
                });
                if !(app.bug && r.is_err()) {
                    for jpeg in &pages {
                        status("scan-add", unsafe { reader_scan_add(app.scan, jpeg.as_ptr(), jpeg.len(), std::ptr::null(), 0, -1, std::ptr::null_mut()) })?;
                    }
                }
                reply.pages = pages.len() as u32;
                reply.error = r.err().map(|e| e.code().to_string());
                reply.events = events;
            }
            Action::Discover => {
                let other = listing(DeviceId::new("escl", "http://127.0.0.1:9/eSCL"), "6a1e0f00-0000-0000-0000-000000000001".into());
                let ica = listing(DeviceId::new("ica", "fake-mfp-9000"), UUID.to_uppercase());
                let escl = listing(DeviceId::new("escl", &fake().url), format!("urn:uuid:{}", UUID.replace('-', "")));
                let scanners = Scanners::with(vec![Arc::new(Listed { name: "ica", found: vec![ica.clone()] }), Arc::new(Listed { name: "escl", found: vec![escl, other] })]);
                let found = scanners.discover(Duration::ZERO, &Cancel::new(), &mut |_| {});
                reply.found = found.iter().map(|d| d.id.to_string()).collect();
                reply.opened = common::ok("open-discovered", scanners.open(&ica.id))?.info().uuid.clone();
            }
            Action::Set { page, mode, turn } => status("scan-set", unsafe { reader_scan_set(app.scan, page as u32, std::ptr::null(), mode, turn) })?,
            Action::Words { page } => {
                let texts = [c"scanned", c"page"];
                let words: Vec<ReaderScanWord> = texts
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        let x = 0.1 + 0.4 * i as f32;
                        ReaderScanWord { text: t.as_ptr(), text_len: t.count_bytes(), quad: [x, 0.1, x + 0.3, 0.1, x + 0.3, 0.2, x, 0.2] }
                    })
                    .collect();
                status("scan-set-words", unsafe { reader_scan_set_words(app.scan, page as u32, words.as_ptr(), words.len()) })?;
            }
            Action::Retake { page } => {
                let jpeg = escl_fake::jpeg(1);
                let mut index = u32::MAX;
                status("scan-retake", unsafe { reader_scan_add(app.scan, jpeg.as_ptr(), jpeg.len(), std::ptr::null(), 0, page as i32, &mut index) })?;
                reply.index = Some(index as usize);
            }
            Action::Move { from, to } => status("scan-move", unsafe { reader_scan_move(app.scan, from as u32, to as u32) })?,
            Action::Delete { page } => status("scan-delete", unsafe { reader_scan_delete(app.scan, page as u32) })?,
            Action::RestartDraft => {
                unsafe { reader_scan_close(app.scan) };
                app.scan = std::ptr::null_mut();
                app.scan = open_scan(&app.draft())?;
            }
            Action::DiscardDraft => {
                let r = unsafe { reader_scan_discard(app.scan) };
                app.scan = std::ptr::null_mut();
                status("scan-discard", r)?;
                reply.draft_gone = Some(!app.draft().exists());
                app.scan = open_scan(&app.draft())?;
            }
            Action::Insert { at } => {
                let n = unsafe { reader_scan_page_count(app.scan) } as usize;
                let mut st = ReaderEditState::default();
                status("insert-scan", unsafe { reader_edit_insert_scan(app.edit, app.scan, at as u32, &mut st) })?;
                for i in 0..n {
                    let inf = info(app.scan, i)?;
                    reply.sizes.push([inf.width, inf.height]);
                }
            }
            Action::Undo => status("undo", unsafe { reader_edit_undo(app.edit, std::ptr::null_mut()) })?,
            Action::Redo => status("redo", unsafe { reader_edit_redo(app.edit, std::ptr::null_mut()) })?,
            Action::Save => {
                status("save", unsafe { reader_edit_save(app.edit, -1, std::ptr::null_mut(), std::ptr::null_mut()) })?;
                reply.sizes = file_sizes(&app.file())?;
            }
            Action::Crash => {
                unsafe { reader_edit_end(app.edit) };
                app.edit = std::ptr::null_mut();
                app.edit = open_edit(&app.file(), &app.dir.join("journals"))?;
                reply.recovered = unsafe { reader_edit_recoverable(app.edit) } as usize;
                if reply.recovered > 0 {
                    status("recover", unsafe { reader_edit_recover(app.edit, std::ptr::null_mut()) })?;
                }
            }
        }
        Ok(reply)
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Snap> {
        let scanner = common::ok("scanner-status", app.device.lock().unwrap_or_else(|e| e.into_inner()).status()).map(|st| format!("{:?} {:?}", st.state, st.feeder));
        let n = unsafe { reader_scan_page_count(app.scan) } as usize;
        let draft = (0..n).map(|i| info(app.scan, i).map(|inf| (inf.mode, inf.turn, inf.words, inf.exif))).collect();
        let edit = edit_state(app.edit).map(|e| (e.page_count as usize, e.can_undo == 1, e.can_redo == 1, e.unsaved == 1, e.journaled == 1));
        Some(Snap { scanner: read(scanner), draft: read(draft), on_disk: read(manifest(&app.draft())), edit: read(edit), document: read(edited_sizes(app.edit)) })
    }

    fn close(&self, app: App, _ctx: &HostCtx) {
        unsafe {
            reader_edit_end(app.edit);
            reader_scan_close(app.scan);
        }
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn shown<T>(name: &str, r: Result<T, String>) -> Result<T, Failure> {
    r.map_err(|e| Failure::assert(name, e))
}

pub struct ScanTest;

impl Test for ScanTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "scan".into(),
            description: Some("Scanning: the fake eSCL scanner's runs and paper problems, the scan draft across restarts, and its pages into a document as one undo step".into()),
            max_steps: Some(28),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(SCANNER, ScannerHost).host(APP, AppHost)
    }

    fn state(&self) -> State {
        State { doc: WIDTHS.iter().map(|&w| [w as f32, 500.0]).collect(), ..State::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let f = &s.fake;
        let mut c = vec![Choice::exact(Action::Load { sheets: 0 })];
        for n in 1..=3 {
            c.push(Choice::exact(Action::Load { sheets: n }).weight(2));
        }
        if f.jam.is_none() && f.double.is_none() {
            for at in 0..=2 {
                c.push(Choice::exact(Action::Jam { at }));
                c.push(Choice::exact(Action::DoubleFeed { at }));
            }
        }
        c.push(Choice::exact(Action::Busy { on: !f.busy }));
        c.push(Choice::exact(Action::Clear).weight(if matches!(f.paper, Paper::Jam | Paper::DoubleFeed) { 4 } else { 1 }));
        if s.draft.len() < MAX_DRAFT {
            for (feeder, duplex) in [(true, false), (true, true), (false, false)] {
                c.push(Choice::exact(Action::Scan { feeder, duplex, cancel_after: None }).weight(4));
                c.push(Choice::exact(Action::Scan { feeder, duplex, cancel_after: Some(0) }));
                if feeder {
                    c.push(Choice::exact(Action::Scan { feeder, duplex, cancel_after: Some(1) }));
                }
            }
        }
        c.push(Choice::exact(Action::Discover));
        let n = s.draft.len();
        for page in [0, n.saturating_sub(1)].into_iter().filter(|_| n > 0) {
            let p = &s.draft[page];
            c.push(Choice::exact(Action::Set { page, mode: (p.mode + 1) % 3, turn: p.turn }));
            c.push(Choice::exact(Action::Set { page, mode: p.mode, turn: (p.turn + 1) % 4 }).weight(2));
            c.push(Choice::exact(Action::Words { page }));
            c.push(Choice::exact(Action::Retake { page }));
            c.push(Choice::exact(Action::Delete { page }));
            if n > 1 {
                c.push(Choice::exact(Action::Move { from: page, to: n - 1 - page }));
            }
        }
        c.push(Choice::exact(Action::RestartDraft).weight(2));
        c.push(Choice::exact(Action::DiscardDraft));
        if n > 0 && s.doc.len() + n <= MAX_DOC {
            let d = s.doc.len();
            for at in [0, d / 2, d] {
                c.push(Choice::exact(Action::Insert { at }).weight(2));
            }
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(3));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(2));
        }
        c.push(Choice::exact(Action::Save));
        c.push(Choice::exact(Action::Crash).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let host = match &action {
            Action::Load { sheets } => {
                s.fake.load(*sheets);
                SCANNER
            }
            Action::Jam { at } => {
                s.fake.jam = Some(*at);
                SCANNER
            }
            Action::DoubleFeed { at } => {
                s.fake.double = Some(*at);
                SCANNER
            }
            Action::Busy { on } => {
                s.fake.busy = *on;
                SCANNER
            }
            Action::Clear => {
                s.fake.clear();
                SCANNER
            }
            Action::Scan { feeder, duplex, cancel_after } => {
                let (pages, error) = s.fake.run(*feeder, *duplex, *cancel_after);
                s.scanning = Some((pages, error.map(str::to_owned)));
                APP
            }
            Action::Set { page, mode, turn } => {
                let p = &mut s.draft[*page];
                // Words turn with the page when what it was shown at, and is now, are known (a
                // turn of the person's, or one found by processing since the draft was opened).
                if p.turn != *turn && ((p.turn == 0 || *turn == 0) && !p.made) {
                    p.words = 0;
                }
                (p.mode, p.turn) = (*mode, *turn);
                APP
            }
            Action::Words { page } => {
                s.draft[*page].words = 2;
                APP
            }
            Action::Retake { page } => {
                // A retake keeps the page's mode; its turns and words were the old photo's.
                let mode = s.draft[*page].mode;
                s.draft[*page] = DraftPage { mode, ..DraftPage::default() };
                APP
            }
            Action::Move { from, to } => {
                let p = s.draft.remove(*from);
                s.draft.insert(*to, p);
                APP
            }
            Action::Delete { page } => {
                s.draft.remove(*page);
                APP
            }
            Action::RestartDraft => {
                s.draft.iter_mut().for_each(|p| p.made = false);
                APP
            }
            Action::DiscardDraft => {
                s.draft.clear();
                APP
            }
            Action::Undo => {
                let (before, ops) = s.undo.pop().unwrap_or_default();
                s.redo.push((std::mem::replace(&mut s.doc, before), ops));
                APP
            }
            Action::Redo => {
                let (after, ops) = s.redo.pop().unwrap_or_default();
                s.undo.push((std::mem::replace(&mut s.doc, after), ops));
                APP
            }
            Action::Save => {
                s.undo.clear();
                s.redo.clear();
                APP
            }
            Action::Discover | Action::Insert { .. } | Action::Crash => APP,
        };
        w.send(host, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &mut *w.state;
        if sent.host == SCANNER {
            return Ok(());
        }
        let r: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match sent.decode::<Action>()? {
            Action::Scan { duplex, .. } => {
                let (want, want_err) = s.scanning.take().unwrap_or_default();
                s.draft.extend((0..r.pages).map(|_| DraftPage::default()));
                expect_eq!("scan-outcome", (r.pages, &r.error), (want, &want_err));
                // Each page announced, then handed over, in order; Done last only when it ends well.
                let mut order = Vec::new();
                for i in 0..r.pages {
                    let side = if duplex && i % 2 == 1 { Side::Back } else { Side::Front };
                    order.push(format!("started {i} {side:?}"));
                    order.push(format!("page {i} {side:?}"));
                }
                if r.error.is_none() {
                    order.push(format!("done {}", r.pages));
                }
                expect_eq!("scan-events", r.events, order);
            }
            Action::Discover => {
                let mut found = r.found;
                found.sort();
                let mut want = vec![DeviceId::new("ica", "fake-mfp-9000").to_string(), DeviceId::new("escl", "http://127.0.0.1:9/eSCL").to_string()];
                want.sort();
                // The fake once, as the preferred backend's; the other scanner on its own.
                expect_eq!("discovered-once-each", found, want);
                expect_eq!("discovered-opens", r.opened.as_deref(), Some(UUID));
            }
            Action::Retake { page } => expect_eq!("retake-index", r.index, Some(page)),
            Action::DiscardDraft => expect_eq!("discarded-draft-gone", r.draft_gone, Some(true)),
            Action::Insert { at } => {
                if let Some(i) = r.sizes.iter().position(|z| !(z[0] > 0.0 && z[1] > 0.0)) {
                    return Err(Failure::assert("inserted-pages-made", format!("draft page {i} has no size after going in: {:?}", r.sizes[i])));
                }
                expect_eq!("inserted-pages", r.sizes.len(), s.draft.len());
                let ops = 1 + s.draft.iter().filter(|p| p.words > 0).count();
                s.undo.push((s.doc.clone(), ops));
                s.redo.clear();
                s.doc.splice(at..at, r.sizes);
                s.draft.iter_mut().for_each(|p| p.made = true);
            }
            Action::Save => same_sizes("saved-file-reads-back", &r.sizes, &s.doc)?,
            Action::Crash => {
                let journaled: usize = s.undo.iter().map(|u| u.1).sum();
                expect_eq!("recoverable-edits", r.recovered, journaled);
                // Each recovered operation is a step of its own; redo doesn't survive.
                let mut steps = Vec::new();
                for (i, (before, ops)) in s.undo.iter().enumerate() {
                    let after = s.undo.get(i + 1).map_or(&s.doc, |u| &u.0);
                    steps.push((before.clone(), 1));
                    steps.extend((1..*ops).map(|_| (after.clone(), 1)));
                }
                s.undo = steps;
                s.redo.clear();
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let snap: Snap = serde_json::from_value(w.snapshot(APP).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let feeder = match s.fake.paper {
            Paper::Empty => Feeder::Empty,
            Paper::Loaded => Feeder::Loaded,
            Paper::Jam => Feeder::Jam,
            Paper::DoubleFeed => Feeder::DoubleFeed,
        };
        expect_eq!("scanner-status", shown("scanner-status", snap.scanner)?, format!("{:?} {:?}", if s.fake.busy { Scanner::Busy } else { Scanner::Idle }, Some(feeder)));
        let want: Vec<(u32, u32, u32, u32)> = s.draft.iter().map(|p| (p.mode, p.turn, p.words, 0)).collect();
        expect_eq!("draft-pages", shown("scan-page", snap.draft)?, want);
        let want: Vec<(u64, u64, usize)> = s.draft.iter().map(|p| (p.mode as u64, p.turn as u64, p.words as usize)).collect();
        expect_eq!("draft-on-disk", shown("manifest-read", snap.on_disk)?, want);
        let unsaved = !s.undo.is_empty();
        expect_eq!("edit-state", shown("edit-state", snap.edit)?, (s.doc.len(), unsaved, !s.redo.is_empty(), unsaved, unsaved));
        same_sizes("document-pages", &shown("edit-document", snap.document)?, &s.doc)
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ScanTest)]
}
