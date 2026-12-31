//! Text in scans and images, recognised in the background so it can be selected, copied and
//! searched like the PDF's own text. Visible pages go first, then their neighbours; a page
//! that scrolls away is cancelled. What to recognise and how the words join the page's text is
//! decided in reader-core (`Document::ocr_regions`, `Document::recognize`).
//!
//! Automatic background recognition is governed by `auto-ocr` in `settings.toml` (on by default;
//! Settings ▸ Text recognition). Turning it off drains queued automatic jobs and cancels running
//! ones at once, while explicit requests (`recognize_page`, `recognize_all`, `save_searchable_pdf`)
//! still run.
//!
//! Two workers recognise at once (Vision runs two pages in about the time of one; more don't
//! help). Every page asked for ends in exactly one of: recognised (from the recogniser or the
//! on-disk cache), nothing to recognise, or failed after one retry (logged, and shown); a page
//! cancelled because it scrolled away is asked for again when it comes back.

use crate::app::App;
use crate::chrome::Countdown;
pub use crate::ocr_types::{AUTO_SETTING, DoneKind, WebOcrErrorKind, WebOcrPrompt, auto_enabled};
use reader_core::{CancelToken, Document, OcrCache, OcrEngine, OcrParams};
use rune::time::Instant;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

type Key = (u64, usize);

/// "No recogniser" has been logged this launch.
static UNAVAILABLE_LOGGED: AtomicBool = AtomicBool::new(false);

/// Bumped when the recogniser's models change, so pages that found none try again.
static ENGINE_GEN: AtomicU64 = AtomicU64::new(0);

use crate::ocr_types::DONE_LIFE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Queued,
    Running,
    /// Recognised; how many words it added.
    Done(usize),
    /// Nothing to recognise (a text page).
    Nothing,
    /// No recogniser on this machine (no models): nothing is said, as for a text page. The person
    /// didn't ask, and Settings' Text recognition says how to get one.
    Unavailable,
    Failed,
}

enum Event {
    Started(Key, u64),
    Finished(Key, usize, f32),
    Nothing(Key),
    /// With the models' generation (`ENGINE_GEN`) the recogniser was looked for in.
    Unavailable(Key, String, u64),
    Failed(Key, String),
    Cancelled(Key),
}

struct Queued {
    doc: Document,
    page: usize,
    /// True for `recognize_page`, `recognize_all` and `save_searchable_pdf`; false for `visible`.
    manual: bool,
}

impl Queued {
    fn key(&self) -> Key {
        (self.doc.id(), self.page)
    }
}

struct Running {
    key: Key,
    job: u64,
    manual: bool,
    force: bool,
    cancel: CancelToken,
}

#[derive(Default)]
struct Shared {
    queue: VecDeque<Queued>,
    /// Pages wanted by automatic background recognition (empty while `auto-ocr` is off).
    auto_wanted: HashSet<Key>,
    /// Pages wanted by an active `recognize_all` or `save_searchable_pdf` batch.
    batch_wanted: HashSet<Key>,
    /// Each with its job's number: a page can be read by two workers at once (asked for while
    /// automatic recognition reads it).
    running: Vec<Running>,
    jobs: u64,
    /// Pages the person asked to recognise whole (`recognize_page`), whatever text they have,
    /// until they're done.
    forced: HashSet<Key>,
    /// Set on `Drop` so worker threads exit cleanly instead of lingering across test/tear apps.
    closed: bool,
}

impl Shared {
    fn has_live_job(&self, key: Key) -> bool {
        self.queue.iter().any(|q| q.key() == key) || self.running.iter().any(|r| r.key == key && !r.cancel.is_cancelled())
    }
}

struct Batch {
    doc: Document,
    /// Pages still to finish in this batch (prevents double-counting).
    remaining: HashSet<usize>,
    done: usize,
    total: usize,
    saving: bool,
    /// On Windows/Linux, `ENGINE_GEN` when a batch paused waiting for an in-flight model download.
    waiting_gen: Option<u64>,
}

#[derive(Clone)]
struct PendingSave {
    doc: Document,
    snapshot: Option<reader_ops::edit::EditDoc>,
    source: PathBuf,
    target: crate::files::Target,
}

enum SaveOutcome {
    Done(Result<(), String>),
    Cancelled,
}

struct Saving {
    save: PendingSave,
    cancel: CancelToken,
    /// Pages processed so far by the `ocr-save` worker thread.
    progress: Arc<AtomicUsize>,
    /// Last `progress` latched in `finished`, so `app::poll` sees `web_prompt` change and redraws.
    done: usize,
    total: usize,
    rx: Receiver<SaveOutcome>,
}

struct DoneToast {
    kind: DoneKind,
    text: String,
    timer: Countdown,
}

/// Pages recognised at once. Two, though they cost memory: with Vision a second worker reads
/// Codex Gigas's first three pages ~0.3 s sooner and leaves ~100 MB more behind for good (M4:
/// 834-870 against 744 MB on CPU tiles; ending idle workers or trimming the heap didn't return
/// it). Speed wins (the owner, 2026-11-28).
const WORKERS: usize = 2;
/// How long the loaded engine may sit idle before its model weights and thread pool are released.
const IDLE_ENGINE_TTL: Duration = Duration::from_secs(8);

pub struct Ocr {
    state: HashMap<Key, State>,
    shared: Arc<(Mutex<Shared>, Condvar)>,
    events: Receiver<Event>,
    /// Pages started while Vision prepares its models (this binary's first run, `vision_marker`)
    /// and not finished yet. Vision prepares in stages, so the pill says "Preparing" until the
    /// last of them is done, not just the first.
    preparing: Arc<AtomicUsize>,
    engine: Arc<Mutex<Option<Result<OcrEngine, String>>>>,
    /// External engine users (exports, scans, plugins): the idle trim never unloads under them.
    external: Arc<AtomicUsize>,
    /// When the engine last finished a job; drives the idle unload after `IDLE_ENGINE_TTL`.
    last_used: Arc<Mutex<Option<Instant>>>,
    dir: Option<PathBuf>,
    /// A page has been sent to the recogniser this launch (the warm-up then has nothing to do).
    job_started: Arc<AtomicBool>,
    warm_up_asked: bool,
    /// The `ENGINE_GEN` the state was last reconciled with.
    seen_engine_gen: u64,
    /// Total automatic background jobs pushed by `visible` (monotonic; never grows while off).
    auto_enqueued: u64,
    batch: Option<Batch>,
    pending_save: Option<PendingSave>,
    /// Additional searchable-PDF saves waiting behind an active save batch.
    queued_saves: VecDeque<(PendingSave, usize)>,
    /// Explicit `recognize_all` requests waiting behind an active save batch.
    queued_recognize: VecDeque<(Document, usize)>,
    /// Replaced documents (`carry`) whose `state` is kept until their pending save finishes.
    retired_docs: HashSet<u64>,
    failed_save: Option<PendingSave>,
    failed_batch: Option<Document>,
    /// Accepted searchable-PDF writes in flight. Each owns its inputs and is never cancelled by an
    /// edit, tab close, or a second save (only by explicit `cancel_batch` or `Drop`).
    saving: Vec<Saving>,
    /// `(doc_id, kind, detail, details_open)` so closing the tab clears its error pill.
    error: Option<(u64, WebOcrErrorKind, String, bool)>,
    done: Option<DoneToast>,
    /// Set when a batch stops so `finished` re-asks automatic OCR for the page in view.
    resync_visible: bool,
}

impl Default for Ocr {
    fn default() -> Self {
        Self::new(WORKERS)
    }
}

impl Drop for Ocr {
    fn drop(&mut self) {
        for saving in &self.saving {
            saving.cancel.cancel();
        }
        let (lock, cv) = &*self.shared;
        if let Ok(mut sh) = lock.lock() {
            sh.closed = true;
            sh.queue.clear();
            sh.auto_wanted.clear();
            sh.batch_wanted.clear();
            sh.forced.clear();
            for r in &sh.running {
                r.cancel.cancel();
            }
            cv.notify_all();
        }
    }
}

/// Marks an external engine user active and records when its use ended, so idle trimming neither
/// unloads the engine under it nor forgets when it was last needed.
struct EngineUse {
    external: Arc<AtomicUsize>,
    last_used: Arc<Mutex<Option<Instant>>>,
}

impl EngineUse {
    fn new(external: Arc<AtomicUsize>, last_used: Arc<Mutex<Option<Instant>>>) -> Self {
        external.fetch_add(1, Ordering::AcqRel);
        Self { external, last_used }
    }
}

impl Drop for EngineUse {
    fn drop(&mut self) {
        touch_last_used(&self.last_used);
        self.external.fetch_sub(1, Ordering::AcqRel);
    }
}

fn touch_last_used(last_used: &Mutex<Option<Instant>>) {
    *last_used.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

fn last_used_expired(last_used: &Mutex<Option<Instant>>) -> bool {
    last_used.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|t| t.elapsed() >= IDLE_ENGINE_TTL)
}

impl Ocr {
    fn new(workers: usize) -> Self {
        let shared: Arc<(Mutex<Shared>, Condvar)> = Arc::default();
        let (tx, events) = channel();
        // One engine for both workers (built on first use), and the cache in the app's cache folder.
        let engine: Arc<Mutex<Option<Result<OcrEngine, String>>>> = Arc::default();
        let external = Arc::new(AtomicUsize::new(0));
        let last_used: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        #[cfg(any(windows, target_os = "linux"))]
        crate::ocr_models::set_engine(engine.clone());
        let dir = crate::app::app_dirs().map(|d| d.cache().join("ocr"));
        let cache = dir.clone().map(|d| OcrCache::new(d, OcrCache::DEFAULT_MAX_BYTES));
        let preparing = Arc::new(AtomicUsize::new(0));
        let job_started = Arc::new(AtomicBool::new(false));
        for i in 0..workers {
            let (s, tx, engine, cache, dir, preparing, started, external_worker, last_used_worker) = (
                shared.clone(),
                tx.clone(),
                engine.clone(),
                cache.clone(),
                dir.clone(),
                preparing.clone(),
                job_started.clone(),
                external.clone(),
                last_used.clone(),
            );
            std::thread::Builder::new()
                .name(format!("ocr-{i}"))
                .spawn(move || {
                    reader_core::memtag::set(reader_core::memtag::Tag::Ocr);
                    worker(s, tx, engine, cache, dir, preparing, started, external_worker, last_used_worker)
                })
                .expect("spawn OCR worker");
        }
        Self {
            state: HashMap::new(),
            shared,
            events,
            preparing,
            engine,
            external,
            last_used,
            dir,
            job_started,
            warm_up_asked: false,
            seen_engine_gen: ENGINE_GEN.load(Ordering::Acquire),
            auto_enqueued: 0,
            batch: None,
            pending_save: None,
            queued_saves: VecDeque::new(),
            queued_recognize: VecDeque::new(),
            retired_docs: HashSet::new(),
            failed_save: None,
            failed_batch: None,
            saving: Vec::new(),
            error: None,
            done: None,
            resync_visible: false,
        }
    }

    pub fn state(&self, doc: u64, page: usize) -> Option<State> {
        self.state.get(&(doc, page)).copied()
    }

    /// Recognition waits on Vision preparing its models (this binary's first run), not a hang.
    pub fn preparing(&self) -> bool {
        self.preparing.load(Ordering::Relaxed) > 0
    }

    /// How many automatic background jobs `visible` has queued on this instance.
    pub fn auto_enqueued(&self) -> u64 {
        self.auto_enqueued
    }

    /// Whether any automatic (non-manual) job is currently queued or running (not cancelled).
    pub fn auto_busy(&self) -> bool {
        let sh = self.shared.0.lock().unwrap();
        sh.queue.iter().any(|q| !q.manual) || sh.running.iter().any(|r| !r.manual && !r.cancel.is_cancelled())
    }

    fn has_live_job(&self, key: Key) -> bool {
        self.shared.0.lock().unwrap().has_live_job(key)
    }

    fn is_live_job(&self, job: u64) -> bool {
        self.shared.0.lock().unwrap().running.iter().any(|r| r.job == job && !r.cancel.is_cancelled())
    }

    /// Drain queued automatic jobs and cancel running ones immediately, leaving manual jobs
    /// (`recognize_page`, `recognize_all`, `save_searchable_pdf`) untouched.
    pub fn cancel_auto(&mut self) {
        let mut dropped = Vec::new();
        {
            let mut sh = self.shared.0.lock().unwrap();
            sh.auto_wanted.clear();
            sh.queue.retain(|q| {
                if q.manual {
                    true
                } else {
                    dropped.push(q.key());
                    false
                }
            });
            for r in &sh.running {
                if !r.manual {
                    r.cancel.cancel();
                    dropped.push(r.key);
                }
            }
            dropped.retain(|k| !sh.has_live_job(*k));
        }
        for k in dropped {
            if matches!(self.state.get(&k), Some(State::Queued | State::Running)) {
                self.state.remove(&k);
            }
        }
    }

    fn has_pending_save_for(&self, doc: u64) -> bool {
        self.pending_save.as_ref().is_some_and(|s| s.doc.id() == doc) || self.queued_saves.iter().any(|(s, _)| s.doc.id() == doc)
    }

    fn prune_retired(&mut self, doc: u64) {
        if self.retired_docs.contains(&doc) && !self.has_pending_save_for(doc) {
            self.retired_docs.remove(&doc);
            self.state.retain(|k, _| k.0 != doc);
        }
    }

    fn cancel_doc_work(&mut self, doc: u64) {
        {
            let mut sh = self.shared.0.lock().unwrap();
            sh.queue.retain(|q| q.doc.id() != doc);
            sh.auto_wanted.retain(|k| k.0 != doc);
            sh.batch_wanted.retain(|k| k.0 != doc);
            sh.forced.retain(|k| k.0 != doc);
            for r in &sh.running {
                if r.key.0 == doc {
                    r.cancel.cancel();
                }
            }
        }
        let dropped_batch = self.batch.as_ref().is_some_and(|b| b.doc.id() == doc);
        if dropped_batch {
            self.batch = None;
        }
        if self.pending_save.as_ref().is_some_and(|s| s.doc.id() == doc) {
            self.pending_save = None;
        }
        self.queued_saves.retain(|(s, _)| s.doc.id() != doc);
        self.queued_recognize.retain(|(d, _)| d.id() != doc);
        self.retired_docs.remove(&doc);
        if self.failed_save.as_ref().is_some_and(|s| s.doc.id() == doc) {
            self.failed_save = None;
        }
        if self.done.as_ref().is_some_and(|d| d.kind == DoneKind::Recognized { doc_id: doc }) {
            self.done = None;
        }
        if self.failed_batch.as_ref().is_some_and(|d| d.id() == doc) {
            self.failed_batch = None;
        }
        if self.error.as_ref().is_some_and(|e| e.0 == doc) {
            self.error = None;
        }
        // In-flight writes in `self.saving` own their inputs and are deliberately left to finish.
        if dropped_batch {
            self.start_next_queued();
        }
    }

    /// Document `old` gave way to `new` (an edit's preview): pages `(old, new)` keep what was
    /// recognised on them (`Document::set_ocr` moved the words); the rest are recognised again.
    /// An accepted searchable-PDF save on `old` keeps running against its captured document and
    /// snapshot, so `old`'s `state` entries are retained until that save completes.
    pub fn carry(&mut self, old: u64, new: u64, pages: &[(usize, usize)]) {
        let to: HashMap<usize, Vec<usize>> = pages.iter().fold(HashMap::new(), |mut m, &(a, b)| {
            m.entry(a).or_default().push(b);
            m
        });
        if let Some(d) = self.done.as_mut()
            && d.kind == (DoneKind::Recognized { doc_id: old })
        {
            d.kind = DoneKind::Recognized { doc_id: new };
        }
        let keep_old = self.has_pending_save_for(old);
        if keep_old {
            self.retired_docs.insert(old);
            // Cancel only automatic work on `old`; its save batch keeps running.
            let mut sh = self.shared.0.lock().unwrap();
            sh.auto_wanted.retain(|k| k.0 != old);
            sh.queue.retain(|q| q.doc.id() != old || q.manual);
            for r in &sh.running {
                if r.key.0 == old && !r.manual {
                    r.cancel.cancel();
                }
            }
            drop(sh);
            let copied: Vec<(usize, State)> = self.state.iter().filter(|(k, st)| k.0 == old && matches!(st, State::Done(_) | State::Nothing)).map(|(k, &st)| (k.1, st)).collect();
            for (p, st) in copied {
                for &q in to.get(&p).into_iter().flatten() {
                    self.state.insert((new, q), st);
                }
            }
            return;
        }
        self.cancel_doc_work(old);
        let moved: Vec<(Key, State)> = self.state.extract_if(|k, _| k.0 == old).collect();
        for ((_, p), st) in moved {
            if matches!(st, State::Done(_) | State::Nothing) {
                for &q in to.get(&p).into_iter().flatten() {
                    self.state.insert((new, q), st);
                }
            }
        }
    }

    /// Its document closed: its queued pages go, its running ones stop, and its pages are
    /// forgotten. (Only the view on screen cancelled work, so a closed tab's recognition kept
    /// running and starting pages: PP-OCR, 1.8 GB, on the Codex Gigas after its tab closed.)
    pub fn forget(&mut self, doc: u64) {
        self.cancel_doc_work(doc);
        self.state.retain(|k, _| k.0 != doc);
    }

    /// Work queued, running, or writing a searchable PDF (headless snapshots wait for it).
    pub fn busy(&self) -> bool {
        if !self.saving.is_empty() {
            return true;
        }
        let s = self.shared.0.lock().unwrap();
        !s.queue.is_empty() || !s.running.is_empty()
    }

    /// Drop the loaded recognition engine while idle so its model weights and thread pool are
    /// returned to the system; the next page read loads it again on demand. `force` ignores the
    /// idle delay (closing all tabs has nothing left that can need it).
    pub fn release_idle_engine(&self, force: bool) -> bool {
        if self.busy() || self.external.load(Ordering::Acquire) > 0 {
            return false;
        }
        if !force && !last_used_expired(&self.last_used) {
            return false;
        }
        let Ok(mut slot) = self.engine.try_lock() else { return false };
        if self.external.load(Ordering::Acquire) > 0 {
            return false;
        }
        let dropped = slot.take();
        drop(slot);
        let Some(dropped) = dropped else { return false };
        let _ = crate::background::spawn("ocr-unload", move || {
            drop(dropped);
            trim_heap();
        });
        true
    }

    /// Pages of `doc` that still need recognition (or haven't been analysed yet; workers inspect
    /// `ocr_regions` off the UI thread so large documents never stall a frame).
    fn pending_pages(&self, doc: &Document) -> Vec<usize> {
        let id = doc.id();
        (0..doc.page_count())
            .filter(|&p| {
                if doc.ocr_page(p).is_some() {
                    return false;
                }
                if matches!(self.state.get(&(id, p)), Some(State::Done(_) | State::Nothing)) {
                    return false;
                }
                doc.ocr_regions_known(p).is_none_or(|r| !r.is_empty())
            })
            .collect()
    }

    fn stop_batch_jobs(&mut self) {
        let mut dropped = Vec::new();
        {
            let mut sh = self.shared.0.lock().unwrap();
            let batch_keys = std::mem::take(&mut sh.batch_wanted);
            if batch_keys.is_empty() {
                return;
            }
            let forced = sh.forced.clone();
            sh.queue.retain(|q| {
                let k = q.key();
                if batch_keys.contains(&k) && !forced.contains(&k) {
                    dropped.push(k);
                    false
                } else {
                    true
                }
            });
            for r in &sh.running {
                if batch_keys.contains(&r.key) && !forced.contains(&r.key) {
                    r.cancel.cancel();
                    dropped.push(r.key);
                }
            }
            dropped.retain(|k| !sh.has_live_job(*k));
        }
        for k in dropped {
            if matches!(self.state.get(&k), Some(State::Queued | State::Running)) {
                self.state.remove(&k);
            }
        }
    }

    fn enqueue_batch_pages(&mut self, doc: &Document, pages: &[usize]) {
        let id = doc.id();
        let (lock, cv) = &*self.shared;
        let mut sh = lock.lock().unwrap();
        let mut added = false;
        for &page in pages {
            let key = (id, page);
            sh.batch_wanted.insert(key);
            if let Some(r) = sh.running.iter_mut().find(|r| r.key == key && !r.cancel.is_cancelled()) {
                // Upgrade an in-flight automatic job so scrolling or turning off `auto-ocr` keeps it.
                r.manual = true;
                self.state.entry(key).or_insert(State::Running);
            } else if let Some(q) = sh.queue.iter_mut().find(|q| q.key() == key) {
                q.manual = true;
                self.state.insert(key, State::Queued);
            } else {
                sh.queue.push_back(Queued { doc: doc.clone(), page, manual: true });
                self.state.insert(key, State::Queued);
                added = true;
            }
        }
        if added {
            doc.hash_file_in_background();
            cv.notify_all();
        }
    }

    fn start_batch(&mut self, doc: Document, mut pages: Vec<usize>, saving: bool, centre: usize) {
        self.stop_batch_jobs();
        self.batch = None;
        if pages.is_empty() {
            return;
        }
        pages.sort_by_key(|&p| (p.abs_diff(centre), p));
        let remaining: HashSet<usize> = pages.iter().copied().collect();
        let total = remaining.len();
        self.enqueue_batch_pages(&doc, &pages);
        self.batch = Some(Batch { doc, remaining, done: 0, total, saving, waiting_gen: None });
    }

    fn start_next_queued(&mut self) {
        if self.batch.is_some() {
            return;
        }
        while let Some((save, centre)) = self.queued_saves.pop_front() {
            let pages = self.pending_pages(&save.doc);
            if pages.is_empty() {
                let doc_id = save.doc.id();
                self.start_save_write(save);
                self.prune_retired(doc_id);
                continue;
            }
            let doc = save.doc.clone();
            self.pending_save = Some(save);
            self.start_batch(doc, pages, true, centre);
            wake();
            return;
        }
        while let Some((doc, centre)) = self.queued_recognize.pop_front() {
            let pages = self.pending_pages(&doc);
            if pages.is_empty() {
                continue;
            }
            self.start_batch(doc, pages, false, centre);
            wake();
            return;
        }
    }

    fn begin_recognize(&mut self, doc: Document, centre: usize) {
        let pages = self.pending_pages(&doc);
        if pages.is_empty() {
            if (0..doc.page_count()).any(|p| doc.ocr_page(p).is_some()) {
                self.done = Some(DoneToast {
                    kind: DoneKind::Recognized { doc_id: doc.id() },
                    text: reader_i18n::t::ocr_recognized_done().to_string(),
                    timer: Countdown::new(crate::ocr_types::DONE_RECOGNIZED_LIFE, Instant::now()),
                });
                wake();
            }
            return;
        }
        // Never drop an accepted searchable-PDF save batch: if it is for this document it already
        // recognises every remaining page; if for another, queue this request behind it.
        if let Some(batch) = &self.batch
            && batch.saving
        {
            if batch.doc.id() != doc.id() && !self.queued_recognize.iter().any(|(d, _)| d.id() == doc.id()) {
                self.queued_recognize.push_back((doc, centre));
            }
            return;
        }
        self.error = None;
        self.failed_batch = None;
        self.start_batch(doc, pages, false, centre);
        wake();
    }

    fn begin_save(&mut self, doc: Document, snapshot: Option<reader_ops::edit::EditDoc>, source: PathBuf, target: crate::files::Target, centre: usize) {
        self.error = None;
        self.failed_save = None;
        self.failed_batch = None;
        self.done = None;
        let pages = self.pending_pages(&doc);
        let save = PendingSave { doc: doc.clone(), snapshot, source, target };
        if pages.is_empty() {
            // Every page of this document is already done: drop a redundant non-saving batch on
            // the same document, while leaving any other document's batch, any save batch, and any
            // in-flight write untouched.
            if self.batch.as_ref().is_some_and(|b| !b.saving && b.doc.id() == doc.id()) {
                self.stop_batch_jobs();
                self.batch = None;
                self.start_next_queued();
            }
            self.start_save_write(save);
            return;
        }
        // Queue behind an active save batch so neither accepted save is silently dropped.
        if self.batch.as_ref().is_some_and(|b| b.saving) {
            self.queued_saves.push_back((save, centre));
            return;
        }
        self.pending_save = Some(save);
        self.start_batch(doc, pages, true, centre);
        wake();
    }

    fn start_save_write(&mut self, save: PendingSave) {
        let cancel = CancelToken::new();
        let total = save.doc.page_count();
        let progress = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = channel();
        let work = save.clone();
        let c = cancel.clone();
        let p = progress.clone();
        let spawned = std::thread::Builder::new().name("ocr-save".into()).spawn(move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Ocr);
            // Coalesce wakes to roughly one per frame on large documents with many fast pages;
            // `tick` also polls briefly while a save is active so a skipped step before a slow
            // page still appears promptly.
            let mut last_wake: Option<std::time::Instant> = None;
            let built = crate::ocr_types::build_searchable(&work.doc, work.snapshot.as_ref(), &work.source, &c, |done, total| {
                p.store(done, Ordering::Release);
                if done == total || last_wake.is_none_or(|t| t.elapsed() >= Duration::from_millis(16)) {
                    last_wake = Some(std::time::Instant::now());
                    wake();
                }
            });
            let outcome = match built {
                _ if c.is_cancelled() => SaveOutcome::Cancelled,
                Ok(bytes) => SaveOutcome::Done(crate::files::write(&work.target, &bytes)),
                Err(msg) => SaveOutcome::Done(Err(msg)),
            };
            let _ = tx.send(outcome);
            wake();
        });
        match spawned {
            Ok(_) => self.saving.push(Saving { save, cancel, progress, done: 0, total, rx }),
            Err(e) => {
                let doc_id = save.doc.id();
                self.failed_save = Some(save);
                self.error = Some((doc_id, WebOcrErrorKind::SaveFailed, e.to_string(), false));
            }
        }
        wake();
    }

    fn batch_page_done(&mut self, key: Key) {
        let mut finish_save = false;
        let mut finished = false;
        let mut removed = false;
        if let Some(batch) = &mut self.batch
            && batch.doc.id() == key.0
            && batch.remaining.remove(&key.1)
        {
            removed = true;
            batch.done = (batch.done + 1).min(batch.total);
            if batch.remaining.is_empty() {
                finished = true;
                finish_save = batch.saving;
            }
        }
        if removed {
            self.shared.0.lock().unwrap().batch_wanted.remove(&key);
        }
        if finished {
            self.batch = None;
            if finish_save {
                if let Some(save) = self.pending_save.take() {
                    self.start_save_write(save);
                }
            } else {
                self.done = Some(DoneToast {
                    kind: DoneKind::Recognized { doc_id: key.0 },
                    text: reader_i18n::t::ocr_recognized_done().to_string(),
                    timer: Countdown::new(crate::ocr_types::DONE_RECOGNIZED_LIFE, Instant::now()),
                });
            }
            self.prune_retired(key.0);
            self.start_next_queued();
        }
    }

    fn requeue_batch_page(&mut self, key: Key) {
        let doc = self.batch.as_ref().filter(|b| b.doc.id() == key.0 && b.remaining.contains(&key.1)).map(|b| b.doc.clone());
        if let Some(doc) = doc {
            self.enqueue_batch_pages(&doc, &[key.1]);
        }
    }

    fn batch_page_unavailable(&mut self, key: Key, msg: String, generation: u64) {
        let in_batch = self.batch.as_ref().is_some_and(|b| b.doc.id() == key.0 && b.remaining.contains(&key.1));
        if !in_batch {
            return;
        }
        #[cfg(any(windows, target_os = "linux"))]
        match crate::ocr_models::status() {
            crate::ocr_models::Status::Downloading(_) => {
                if let Some(batch) = &mut self.batch {
                    batch.waiting_gen.get_or_insert(generation);
                }
                return;
            }
            crate::ocr_models::Status::Failed(why) => {
                self.batch_page_failed(key, WebOcrErrorKind::DownloadFailed, why);
                return;
            }
            _ => {}
        }
        let _ = generation;
        self.batch_page_failed(key, WebOcrErrorKind::PageFailed, msg);
    }

    fn batch_page_failed(&mut self, key: Key, kind: WebOcrErrorKind, msg: String) {
        let in_batch = self.batch.as_ref().is_some_and(|b| b.doc.id() == key.0 && b.remaining.contains(&key.1));
        if !in_batch {
            return;
        }
        self.fail_batch(kind, msg);
    }

    fn fail_batch(&mut self, kind: WebOcrErrorKind, msg: String) {
        let Some(batch) = self.batch.take() else { return };
        let doc_id = batch.doc.id();
        self.stop_batch_jobs();
        if self.pending_save.as_ref().is_some_and(|s| s.doc.id() == doc_id) {
            self.failed_save = self.pending_save.take();
        } else {
            self.failed_batch = Some(batch.doc);
        }
        self.error = Some((doc_id, kind, msg, false));
        self.prune_retired(doc_id);
        self.resync_visible = true;
        self.start_next_queued();
    }

    fn poll_waiting_batch(&mut self) {
        let Some(waiting_gen) = self.batch.as_ref().and_then(|b| b.waiting_gen) else { return };
        let now_gen = ENGINE_GEN.load(Ordering::Acquire);
        if now_gen != waiting_gen {
            let (doc, mut pages) = {
                let batch = self.batch.as_mut().expect("checked above");
                batch.waiting_gen = None;
                (batch.doc.clone(), batch.remaining.iter().copied().collect::<Vec<_>>())
            };
            pages.sort_unstable();
            self.enqueue_batch_pages(&doc, &pages);
        } else {
            #[cfg(any(windows, target_os = "linux"))]
            if let crate::ocr_models::Status::Failed(why) = crate::ocr_models::status() {
                self.fail_batch(WebOcrErrorKind::DownloadFailed, why);
            }
        }
    }

    fn stop_batch(&mut self) {
        let retired: Vec<u64> = self.retired_docs.drain().collect();
        self.batch = None;
        self.pending_save = None;
        self.queued_saves.clear();
        self.queued_recognize.clear();
        self.failed_save = None;
        self.failed_batch = None;
        for saving in self.saving.drain(..) {
            saving.cancel.cancel();
        }
        self.stop_batch_jobs();
        for doc in retired {
            self.state.retain(|k, _| k.0 != doc);
        }
        wake();
    }

    fn prompt(&self) -> Option<WebOcrPrompt> {
        if let Some((_, kind, detail, details_open)) = &self.error {
            return Some(WebOcrPrompt::Error { kind: *kind, detail: detail.clone(), details_open: *details_open });
        }
        if let Some(saving) = self.saving.first() {
            return Some(WebOcrPrompt::Saving { done: saving.done, total: saving.total });
        }
        if let Some(batch) = &self.batch {
            return Some(WebOcrPrompt::Batch { done: batch.done, total: batch.total, saving: batch.saving });
        }
        None
    }
}

/// What an export uses to recognise its scanned pages: the workers' engine and cache.
#[derive(Clone)]
pub struct Recognizer {
    engine: Arc<Mutex<Option<Result<OcrEngine, String>>>>,
    external: Arc<AtomicUsize>,
    last_used: Arc<Mutex<Option<Instant>>>,
    cache: Option<OcrCache>,
}

impl Recognizer {
    /// Recognise `page` (from the cache when it has it); the words join the page's text.
    pub fn recognize(&self, doc: &Document, page: usize, cancel: &CancelToken) {
        let _active = EngineUse::new(self.external.clone(), self.last_used.clone());
        if let Ok(engine) = shared_engine(&self.engine) {
            let _ = doc.recognize_cached(page, &engine, OcrParams::default(), self.cache.as_ref(), cancel);
        }
    }
}

impl Ocr {
    pub fn recognizer(&self) -> Recognizer {
        Recognizer {
            engine: self.engine.clone(),
            external: self.external.clone(),
            last_used: self.last_used.clone(),
            cache: self.dir.clone().map(|d| OcrCache::new(d, OcrCache::DEFAULT_MAX_BYTES)),
        }
    }
}

/// The recogniser both workers and the warm-up use, built on first use. A failure isn't kept:
/// the models may arrive later, and the next call then succeeds.
fn shared_engine(engine: &Mutex<Option<Result<OcrEngine, String>>>) -> Result<OcrEngine, String> {
    let mut slot = engine.lock().unwrap();
    if let Some(Ok(e)) = slot.as_ref() {
        return Ok(e.clone());
    }
    match OcrEngine::platform_default(models_dir().as_deref(), Vec::new(), false).map_err(|e| e.to_string()) {
        Ok(e) => {
            *slot = Some(Ok(e.clone()));
            Ok(e)
        }
        Err(err) => {
            *slot = None;
            Err(err)
        }
    }
}

impl Ocr {
    /// Prepare Vision in the background so the first scan doesn't wait for it (macOS only).
    /// Called on every update once the first frame is up; acts once per launch while `auto-ocr` is
    /// on. About 30 s later, on a utility-QoS thread, it recognises a tiny built-in page, but only
    /// when this binary and OS haven't prepared Vision yet (`vision_marker`), no page has been sent
    /// to the recogniser this launch (that prepares it anyway), `auto-ocr` is still on, and Low
    /// Power Mode is off. Not in headless or scripted runs. The marker is written after a
    /// recognition that read the page: quitting halfway leaves none, and the next launch tries
    /// again. It doesn't touch the pill: a scan opened meanwhile shows "Preparing…" from its own
    /// job.
    pub fn warm_up(&mut self, headless: bool) {
        if !auto_enabled() {
            return;
        }
        if std::mem::replace(&mut self.warm_up_asked, true) {
            return;
        }
        let scripted = std::env::args_os().any(|a| matches!(a.to_str(), Some("--script" | "--window-script" | "--snap")));
        if !cfg!(target_os = "macos") || headless || scripted {
            return;
        }
        let Some(dir) = self.dir.clone() else { return };
        let (engine, started, external, last_used) = (self.engine.clone(), self.job_started.clone(), self.external.clone(), self.last_used.clone());
        let delay = 30.0f32;
        let _ = std::thread::Builder::new().name("ocr-warmup".into()).spawn(move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Ocr);
            warm_up(&dir, &engine, &started, delay, &external, &last_used)
        });
    }
}

/// The page the warm-up recognises: two lines of Helvetica, 3 x 0.7 inch.
#[cfg(target_os = "macos")]
static WARM_UP_PAGE: &[u8] = include_bytes!("../assets/ocr-warmup.pdf");

#[cfg(not(target_os = "macos"))]
fn warm_up(_: &Path, _: &Mutex<Option<Result<OcrEngine, String>>>, _: &AtomicBool, _: f32, _: &Arc<AtomicUsize>, _: &Arc<Mutex<Option<Instant>>>) {}

#[cfg(target_os = "macos")]
fn warm_up(
    dir: &Path,
    engine: &Mutex<Option<Result<OcrEngine, String>>>,
    started: &AtomicBool,
    delay: f32,
    external: &Arc<AtomicUsize>,
    last_used: &Arc<Mutex<Option<Instant>>>,
) {
    let trace = std::env::var_os(crate::brand::env_var("TRACE")).is_some();
    let skip = |why: &str| {
        if trace {
            eprintln!("trace: {:>7.1} ms OCR warm-up skipped: {why}", crate::app::process_ms());
        }
    };
    // SAFETY: sets this thread's own QoS class; no pointers.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    std::thread::sleep(std::time::Duration::from_secs_f32(delay.max(0.0)));
    if !auto_enabled() {
        return skip("automatic OCR is off");
    }
    if started.load(Ordering::Relaxed) {
        return skip("a page was recognised already");
    }
    if objc2_foundation::NSProcessInfo::processInfo().isLowPowerModeEnabled() {
        return skip("Low Power Mode");
    }
    let _active = EngineUse::new(external.clone(), last_used.clone());
    let Ok(engine) = shared_engine(engine) else { return skip("no engine") };
    let Some(marker) = vision_marker(dir, &engine) else { return skip("not Vision") };
    if marker.exists() {
        return skip("Vision is prepared for this binary and OS");
    }
    let t0 = rune::time::now();
    if trace {
        eprintln!("trace: {:>7.1} ms OCR warm-up: preparing Vision", crate::app::process_ms());
    }
    let read = Document::from_bytes(WARM_UP_PAGE.to_vec(), None)
        .and_then(|doc| doc.recognize(0, &engine, OcrParams { force: true, dpi: 144.0 }, &CancelToken::new()))
        .map(|o| o.word_count());
    match read {
        Ok(words) if words > 0 => {
            // In the OCR cache's folder: this user's only (reader_core::private).
            let _ = reader_core::private::dir(dir).and_then(|_| reader_core::private::write(&marker, b""));
            if trace {
                eprintln!("trace: {:>7.1} ms OCR warm-up done in {:.0} ms ({words} words)", crate::app::process_ms(), t0.elapsed().as_secs_f32() * 1e3);
            }
        }
        // Vision on macOS 27 can return nothing from the first request: no marker, next launch retries.
        Ok(_) => skip("Vision read nothing; tries again next launch"),
        Err(e) => skip(&format!("{e}")),
    }
}

/// Vision prepares its models on an app binary's first recognition: 25-54 s, again for the same
/// bytes at another path, and after an OS update. This marker says it's done for this
/// executable (path, size, modification time) and engine (its fingerprint, the OCR cache key's,
/// which carries the OS version). `None` off Vision, where there's nothing to prepare.
fn vision_marker(dir: &Path, engine: &OcrEngine) -> Option<PathBuf> {
    use reader_core::ocr::Recognizer;
    use std::hash::{Hash, Hasher};
    let id = engine.cache_id().filter(|id| id.contains("vision:"))?;
    let exe = std::env::current_exe().ok()?;
    let meta = std::fs::metadata(&exe).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (exe, meta.len(), mtime, id).hash(&mut h);
    Some(dir.join(format!("vision-ready-{:016x}", h.finish())))
}

#[allow(clippy::too_many_arguments)]
fn worker(
    shared: Arc<(Mutex<Shared>, Condvar)>,
    tx: Sender<Event>,
    engine: Arc<Mutex<Option<Result<OcrEngine, String>>>>,
    cache: Option<OcrCache>,
    dir: Option<PathBuf>,
    preparing: Arc<AtomicUsize>,
    job_started: Arc<AtomicBool>,
    external: Arc<AtomicUsize>,
    last_used: Arc<Mutex<Option<Instant>>>,
) {
    let mut recognised = false;
    let trace = std::env::var_os(crate::brand::env_var("TRACE")).is_some();
    loop {
        let (doc, page, force, job, cancel) = {
            let (lock, cv) = &*shared;
            let mut s = lock.lock().unwrap();
            loop {
                if s.closed {
                    return;
                }
                if let Some(item) = s.queue.pop_front() {
                    let key = item.key();
                    let wanted = if item.manual { s.forced.contains(&key) || s.batch_wanted.contains(&key) } else { s.auto_wanted.contains(&key) };
                    if wanted {
                        let cancel = CancelToken::new();
                        s.jobs += 1;
                        let job = s.jobs;
                        let force = s.forced.contains(&key);
                        s.running.push(Running { key, job, manual: item.manual, force, cancel: cancel.clone() });
                        break (item.doc, item.page, force, job, cancel);
                    }
                    let _ = tx.send(Event::Cancelled(key));
                    continue;
                }
                if std::mem::take(&mut recognised) && s.running.is_empty() {
                    drop(s);
                    trim_heap();
                    s = lock.lock().unwrap();
                    continue;
                }
                // Idle long enough with no queued or running work and no external user: drop the
                // loaded engine (off the UI thread) and return its memory.
                if s.queue.is_empty()
                    && s.running.is_empty()
                    && external.load(Ordering::Acquire) == 0
                    && last_used_expired(&last_used)
                {
                    drop(s);
                    if let Ok(mut slot) = engine.try_lock()
                        && external.load(Ordering::Acquire) == 0
                        && let Some(dropped) = slot.take()
                    {
                        drop(slot);
                        drop(dropped);
                        trim_heap();
                    }
                    s = lock.lock().unwrap();
                    if s.closed {
                        return;
                    }
                    if !s.queue.is_empty() {
                        continue;
                    }
                    s = cv.wait_timeout(s, std::time::Duration::from_secs(1)).unwrap().0;
                    continue;
                }
                // Idle: let go of closed documents' render caches, now and every second. Each
                // worker has its own (thread-local, each holding the parsed documents).
                drop(s);
                reader_core::trim_thread_caches();
                s = lock.lock().unwrap();
                if s.closed {
                    return;
                }
                if !s.queue.is_empty() {
                    continue;
                }
                s = cv.wait_timeout(s, std::time::Duration::from_secs(1)).unwrap().0;
            }
        };
        let key = (doc.id(), page);
        // Asked for, the whole page is recognised whatever text it has (`OcrParams::force`).
        let params = OcrParams { force, ..OcrParams::default() };
        let event = if cancel.is_cancelled() {
            Event::Cancelled(key)
        } else {
            match if force { Ok(true) } else { doc.ocr_regions(page).map(|r| !r.is_empty()) } {
                _ if cancel.is_cancelled() => Event::Cancelled(key),
                Ok(false) => Event::Nothing(key),
                Ok(true) => {
                    // Windows and Linux: PP-OCR's models come with the first scan that needs them.
                    #[cfg(any(windows, target_os = "linux"))]
                    crate::ocr_models::needed();
                    // Without a recogniser the page isn't started (no "Recognising…" pill).
                    let generation = ENGINE_GEN.load(Ordering::Acquire);
                    match shared_engine(&engine) {
                        Err(e) => Event::Unavailable(key, e, generation),
                        Ok(engine) if cancel.is_cancelled() => {
                            let _ = engine;
                            Event::Cancelled(key)
                        }
                        Ok(engine) => {
                            recognised = true;
                            job_started.store(true, Ordering::Relaxed);
                            let _ = tx.send(Event::Started(key, job));
                            let marker = dir.as_deref().and_then(|d| vision_marker(d, &engine)).filter(|m| !m.exists());
                            // Started during preparation: Vision isn't prepared yet, or another page
                            // that started before it was is still waiting.
                            let in_preparation = marker.is_some() || preparing.load(Ordering::Relaxed) > 0;
                            if in_preparation && preparing.fetch_add(1, Ordering::Relaxed) == 0 && trace {
                                eprintln!("trace: {:>7.1} ms OCR: Vision prepares its models (this binary's first run)", crate::app::process_ms());
                            }
                            // One retry: a recogniser can fail once (the Neural Engine busy, memory
                            // pressure) and work the next time.
                            let mut result = doc.recognize_cached(page, &engine, params, cache.as_ref(), &cancel);
                            if matches!(&result, Err(e) if e.kind != reader_core::ErrorKind::Cancelled) && !cancel.is_cancelled() {
                                result = doc.recognize_cached(page, &engine, params, cache.as_ref(), &cancel);
                            }
                            if let (Some(m), Ok(_)) = (&marker, &result) {
                                let _ = reader_core::private::dir(m.parent().unwrap_or(Path::new("."))).and_then(|_| reader_core::private::write(m, b""));
                            }
                            if in_preparation && preparing.fetch_sub(1, Ordering::Relaxed) == 1 && trace {
                                eprintln!("trace: {:>7.1} ms OCR: Vision ready", crate::app::process_ms());
                            }
                            match result {
                                Ok(o) => Event::Finished(key, o.word_count(), o.ms),
                                Err(e) if e.kind == reader_core::ErrorKind::Cancelled && cancel.is_cancelled() => Event::Cancelled(key),
                                Err(e) if e.kind == reader_core::ErrorKind::Unsupported => Event::Unavailable(key, e.to_string(), generation),
                                Err(e) => Event::Failed(key, e.to_string()),
                            }
                        }
                    }
                }
                Err(e) => Event::Failed(key, e.to_string()),
            }
        };
        touch_last_used(&last_used);
        {
            let mut s = shared.0.lock().unwrap();
            s.running.retain(|r| r.job != job);
            // Asked for once: read, it isn't forced again. Cancelled or without a recogniser, it
            // stays forced when it comes back or the models do.
            if force && !matches!(event, Event::Cancelled(_) | Event::Unavailable(..)) {
                s.forced.remove(&key);
            }
        }
        match &event {
            // Cold path, always logged: the page shows as not recognised.
            Event::Failed(_, msg) => tracing::error!("OCR: page {} not recognised: {msg}", page + 1),
            // Once a launch: every scanned page would say the same.
            Event::Unavailable(_, msg, _) if !UNAVAILABLE_LOGGED.swap(true, Ordering::Relaxed) => tracing::info!("OCR: no recogniser here, scans keep no text: {msg}"),
            Event::Cancelled(_) if trace => eprintln!("trace: {:>7.1} ms OCR page {} cancelled", crate::app::process_ms(), page + 1),
            _ => {}
        }
        let _ = tx.send(event);
        if let Some(w) = WAKER.lock().unwrap().as_ref() {
            w();
        }
    }
}

/// Give memory the allocator has freed back to the system. Recognising a page frees hundreds of
/// MB of buffers on the recogniser's threads, which glibc keeps in per-thread arenas (Linux, at
/// rest: the arXiv paper 542 -> 447 MB, a scan 455 -> 354 MB); macOS's malloc keeps freed regions
/// too (closing ten heavy tabs left 305 MB of them), and Windows' process heap, which Rust's
/// allocator uses, keeps its free blocks committed.
pub(crate) fn trim_heap() {
    #[cfg(windows)]
    // SAFETY: HeapCompact only coalesces and decommits the heap's free blocks.
    #[allow(unsafe_code)]
    unsafe {
        use windows_sys::Win32::System::Memory::{GetProcessHeap, HeapCompact};
        HeapCompact(GetProcessHeap(), 0);
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only returns free memory to the system and takes no pointers.
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone means every zone; goal 0 releases all it can. Only free pages go.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
}

/// Where PP-OCR models shipped with the app would be: beside it (where the app fetches them on
/// Windows, `ocr_models`), inside the macOS bundle (`Contents/Resources/ocr-models`) or a Linux
/// package (`<prefix>/share/<BUNDLE_ID>/ocr-models`, next to `<prefix>/bin`).
pub(crate) fn bundled_dirs() -> Vec<PathBuf> {
    let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) else { return Vec::new() };
    let mut out = vec![dir.join("ocr-models")];
    if let Some(root) = dir.parent() {
        out.extend([root.join("Resources/ocr-models"), root.join("share").join(crate::brand::BUNDLE_ID).join("ocr-models")]);
    }
    out
}

/// The models the recogniser loads. On Windows and Linux the first folder that holds all of them
/// (`ocr_models::found`: bundled, else reader-ocr's own, where Linux fetches them), so a bundle
/// folder left empty or half-filled never hides a download; elsewhere a bundle's folder.
/// `None`: reader-ocr looks in `$READER_OCR_MODELS` or `~/.cache/reader-ocr/models`. On macOS
/// Apple Vision needs no models.
fn models_dir() -> Option<PathBuf> {
    #[cfg(any(windows, target_os = "linux"))]
    return crate::ocr_models::found();
    #[cfg(not(any(windows, target_os = "linux")))]
    bundled_dirs().into_iter().find(|d| d.is_dir())
}

static WAKER: Mutex<Option<rune::Waker>> = Mutex::new(None);

pub fn set_waker(w: rune::Waker) {
    *WAKER.lock().unwrap() = Some(w);
}

/// Ask for a frame (from a worker: news to show).
pub fn wake() {
    if let Some(w) = WAKER.lock().unwrap().as_ref() {
        w();
    }
}

/// Turn automatic background text recognition on or off, saving to `settings.toml`.
pub fn set_auto_enabled(s: &mut App, on: bool) {
    crate::config::set(AUTO_SETTING, (!on).then_some(false));
    reread(s);
}

/// Apply `auto-ocr` after toggling or reloading `settings.toml`.
pub fn reread(s: &mut App) {
    if !auto_enabled() {
        s.ocr.cancel_auto();
    } else if crate::launch::page_shown() {
        let _ = crate::tiles::sync(s);
    }
    wake();
}

/// The models changed since the pages in view were last asked for (`visible` catches up).
pub fn models_changed(s: &App) -> bool {
    s.ocr.seen_engine_gen != ENGINE_GEN.load(Ordering::Acquire)
}

/// The recogniser's models arrived or changed: pages that found none try again.
pub fn notify_models_changed() {
    ENGINE_GEN.fetch_add(1, Ordering::Release);
    wake();
}

/// Ask for the pages on screen (first) and a couple either side; cancel automatic work that
/// scrolled away. Does nothing (and drains any leftover automatic work) while `auto-ocr` is off;
/// manual jobs (`recognize_page`, `recognize_all`, `save_searchable_pdf`) are never cancelled here.
pub fn visible(s: &mut App, doc: &Document, vis: std::ops::Range<usize>) {
    if !doc.capabilities().supports_ocr() {
        s.ocr.cancel_auto();
        return;
    }
    if vis.is_empty() {
        return;
    }
    // The models arrived: pages that found no recogniser are asked for again. Re-queue any
    // explicitly forced (`recognize_page`) pages as manual jobs before checking `auto-ocr`, so a
    // manual request made while models were downloading still runs when `auto-ocr` is off.
    let generation = ENGINE_GEN.load(Ordering::Acquire);
    if s.ocr.seen_engine_gen != generation {
        s.ocr.seen_engine_gen = generation;
        s.ocr.state.retain(|_, st| !matches!(st, State::Unavailable | State::Failed));
        let id = doc.id();
        let (lock, cv) = &*s.ocr.shared;
        let mut sh = lock.lock().unwrap();
        let forced_pages: Vec<usize> = sh.forced.iter().filter(|k| k.0 == id).map(|k| k.1).collect();
        let mut requeued = false;
        for p in forced_pages {
            if !sh.has_live_job((id, p)) {
                sh.queue.push_front(Queued { doc: doc.clone(), page: p, manual: true });
                s.ocr.state.insert((id, p), State::Queued);
                requeued = true;
            }
        }
        if requeued {
            doc.hash_file_in_background();
            cv.notify_all();
        }
    }
    if !auto_enabled() {
        s.ocr.cancel_auto();
        return;
    }
    let id = doc.id();
    let n = doc.page_count();
    let near: Vec<usize> = (vis.start.saturating_sub(2)..(vis.end + 2).min(n)).filter(|p| !vis.contains(p)).collect();
    let (lock, cv) = &*s.ocr.shared;
    let mut sh = lock.lock().unwrap();
    sh.auto_wanted = vis.clone().chain(near.iter().copied()).map(|p| (id, p)).collect();
    for r in &sh.running {
        if !r.manual && !sh.auto_wanted.contains(&r.key) {
            r.cancel.cancel();
        }
    }
    let mut added = false;
    // A page already analysed and known to need no OCR (it has a text layer) isn't queued, unless
    // the person asked for it.
    let forced = sh.forced.clone();
    let needs = |p: usize| forced.contains(&(id, p)) || doc.ocr_regions_known(p).is_none_or(|r| !r.is_empty());
    for p in vis.clone().rev() {
        match s.ocr.state.entry((id, p)) {
            Entry::Vacant(e) => {
                if !needs(p) {
                    e.insert(State::Nothing);
                    continue;
                }
                sh.queue.push_front(Queued { doc: doc.clone(), page: p, manual: false });
                e.insert(State::Queued);
                s.ocr.auto_enqueued += 1;
                added = true;
            }
            // Promote an already-queued batch page on screen so the reader sees it first.
            Entry::Occupied(e) if *e.get() == State::Queued => {
                if let Some(pos) = sh.queue.iter().position(|q| q.key() == (id, p))
                    && pos > 0
                    && let Some(item) = sh.queue.remove(pos)
                {
                    sh.queue.push_front(item);
                }
            }
            Entry::Occupied(_) => {}
        }
    }
    for p in near {
        if let Entry::Vacant(e) = s.ocr.state.entry((id, p)) {
            if !needs(p) {
                e.insert(State::Nothing);
                continue;
            }
            sh.queue.push_back(Queued { doc: doc.clone(), page: p, manual: false });
            e.insert(State::Queued);
            s.ocr.auto_enqueued += 1;
            added = true;
        }
    }
    if added {
        // The OCR cache's key needs the file's hash: worked out beside the first pages, not
        // before them.
        doc.hash_file_in_background();
        cv.notify_all();
    }
}

/// Apply finished work. Returns the documents whose text changed, so the view redraws and a
/// running search can include the new words.
pub fn finished(s: &mut App) -> Vec<(u64, usize)> {
    s.ocr.poll_waiting_batch();
    let mut changed = Vec::new();
    while let Ok(e) = s.ocr.events.try_recv() {
        match e {
            Event::Started(k, job) => {
                if s.ocr.state.contains_key(&k) && s.ocr.is_live_job(job) {
                    s.ocr.state.insert(k, State::Running);
                    changed.push(k);
                }
            }
            Event::Finished(k, words, ms) => {
                if !s.ocr.state.contains_key(&k) {
                    continue;
                }
                if s.trace {
                    eprintln!("trace: {:>7.1} ms OCR page {} done: {words} words in {ms:.0} ms", crate::app::process_ms(), k.1 + 1);
                }
                if !s.ocr.has_live_job(k) {
                    s.ocr.state.insert(k, State::Done(words));
                }
                changed.push(k);
                s.ocr.batch_page_done(k);
            }
            Event::Nothing(k) => {
                if !s.ocr.state.contains_key(&k) {
                    continue;
                }
                if !s.ocr.has_live_job(k) {
                    s.ocr.state.insert(k, State::Nothing);
                }
                s.ocr.batch_page_done(k);
            }
            // Looked for before the models arrived: asked for again, as `visible` does.
            Event::Unavailable(k, _, generation) if generation != ENGINE_GEN.load(Ordering::Acquire) => {
                if !s.ocr.state.contains_key(&k) || s.ocr.has_live_job(k) {
                    continue;
                }
                s.ocr.state.remove(&k);
                changed.push(k);
                s.ocr.requeue_batch_page(k);
            }
            Event::Unavailable(k, msg, generation) => {
                if !s.ocr.state.contains_key(&k) || s.ocr.has_live_job(k) {
                    continue;
                }
                s.ocr.state.insert(k, State::Unavailable);
                changed.push(k);
                s.ocr.batch_page_unavailable(k, msg, generation);
            }
            Event::Failed(k, msg) => {
                if !s.ocr.state.contains_key(&k) || s.ocr.has_live_job(k) {
                    continue;
                }
                tracing::warn!("OCR failed on page {} of document {}: {msg}", k.1 + 1, k.0);
                s.ocr.state.insert(k, State::Failed);
                changed.push(k);
                s.ocr.batch_page_failed(k, WebOcrErrorKind::PageFailed, msg);
            }
            Event::Cancelled(k) => {
                // Only clear when no newer job (e.g. a manual request) is live for this page and
                // the active batch isn't still waiting on it: a stale cancellation from an earlier
                // job can sit ahead of the replacement batch job's Finished/Nothing event.
                let in_batch = s.ocr.batch.as_ref().is_some_and(|b| b.doc.id() == k.0 && b.remaining.contains(&k.1));
                if !in_batch && !s.ocr.has_live_job(k) && matches!(s.ocr.state.get(&k), Some(State::Queued | State::Running)) {
                    s.ocr.state.remove(&k);
                    changed.push(k);
                }
            }
        }
    }
    let mut still_saving = Vec::with_capacity(s.ocr.saving.len());
    let mut completed = Vec::new();
    for mut sv in s.ocr.saving.drain(..) {
        match sv.rx.try_recv() {
            Ok(outcome) => completed.push((sv, outcome)),
            Err(TryRecvError::Disconnected) => completed.push((sv, SaveOutcome::Done(Err("save worker stopped unexpectedly".into())))),
            Err(TryRecvError::Empty) => {
                sv.done = sv.progress.load(Ordering::Acquire).min(sv.total);
                still_saving.push(sv);
            }
        }
    }
    s.ocr.saving = still_saving;
    for (saving, outcome) in completed {
        match outcome {
            SaveOutcome::Cancelled => {}
            SaveOutcome::Done(Ok(())) => {
                let name = crate::files::file_name(&saving.save.target);
                s.ocr.done = Some(DoneToast {
                    kind: DoneKind::Saved,
                    text: reader_i18n::t::ocr_saved_searchable(name),
                    timer: Countdown::new(DONE_LIFE, Instant::now()),
                });
            }
            SaveOutcome::Done(Err(msg)) => {
                tracing::warn!("OCR: couldn't save searchable PDF {}: {msg}", saving.save.target.display());
                let doc_id = saving.save.doc.id();
                s.ocr.failed_save = Some(saving.save);
                s.ocr.error = Some((doc_id, WebOcrErrorKind::SaveFailed, msg, false));
            }
        }
    }
    if std::mem::take(&mut s.ocr.resync_visible) && auto_enabled() && crate::launch::page_shown() {
        let _ = crate::tiles::sync(s);
    }
    changed
}

/// Tools ▸ Recognise text on this page: the page in view recognised whole, whatever text it has,
/// which automatic recognition leaves alone (a screenshot on a text page, a text layer that reads
/// as nonsense). Its words join the page's text as a scan's do. Works even when `auto-ocr` is off.
pub fn recognize_page(s: &mut App) {
    let Some((doc, page)) = s.tab().and_then(|t| Some((t.doc.clone()?, t.view.vis.current))) else { return };
    let key = (doc.id(), page);
    {
        let (lock, cv) = &*s.ocr.shared;
        let mut sh = lock.lock().unwrap();
        sh.forced.insert(key);
        // Already running a forced whole-page read: keep it as manual. A non-forced read may
        // skip the page as having text, so cancel it and queue the forced read instead.
        if let Some(r) = sh.running.iter_mut().find(|r| r.key == key && !r.cancel.is_cancelled()) {
            if r.force {
                r.manual = true;
                return;
            }
            r.cancel.cancel();
        }
        sh.queue.retain(|q| q.key() != key);
        sh.queue.push_front(Queued { doc: doc.clone(), page, manual: true });
        cv.notify_all();
    }
    s.ocr.state.insert(key, State::Queued);
    #[cfg(any(windows, target_os = "linux"))]
    crate::ocr_models::needed();
    doc.hash_file_in_background();
    wake();
}

/// The page in view draws an image (a scan, a screenshot): the only pages `recognize_page` is
/// offered on, so text documents keep their menu as it was. Never reads a page itself.
pub fn can_recognize_page(s: &App) -> bool {
    s.tab().and_then(|t| t.doc.as_ref()?.cached_analysis(t.view.vis.current)).is_some_and(|a| a.images > 0)
}

// -------------------------------------------------------------------------------------------------
// Batch recognition, searchable-PDF export, and their shared pill (`src/ocr_view.rs`).

pub fn web_prompt(s: &App) -> Option<WebOcrPrompt> {
    s.ocr.prompt()
}

/// The completion toast after `recognize_all` or `save_searchable_pdf` finishes, with its
/// `Countdown` bar.
pub fn done_toast(s: &App) -> Option<(DoneKind, &str, &Countdown)> {
    s.ocr.done.as_ref().map(|d| (d.kind, d.text.as_str(), &d.timer))
}

/// Pause or resume the completion toast's countdown when the pointer enters or leaves it.
pub fn hover_done(s: &mut App, over: bool, tx: &mut rune::Tx) {
    if let Some(d) = s.ocr.done.as_mut() {
        d.timer.hover(over, tx);
    }
}

/// Dismiss the completion toast immediately.
pub fn dismiss_done(s: &mut App) {
    s.ocr.done = None;
}

/// Expire the completion toast once its countdown ends, and schedule wakes while a save or toast
/// countdown is active.
pub fn tick(s: &mut App, tx: &mut rune::Tx) -> bool {
    if !s.ocr.saving.is_empty() {
        tx.wake_after(Duration::from_millis(32));
    }
    let Some(until) = s.ocr.done.as_ref().and_then(|d| d.timer.until) else { return false };
    let now = Instant::now();
    if now >= until {
        s.ocr.done = None;
        return true;
    }
    tx.wake_after(until - now);
    false
}

pub fn cancel_download(_s: &mut App) {}

pub fn cancel_batch(s: &mut App) {
    s.ocr.stop_batch();
    // Re-ask automatic recognition for the page in view if a batch had upgraded and dropped it.
    if auto_enabled() && crate::launch::page_shown() {
        let _ = crate::tiles::sync(s);
    }
}

pub fn retry_error(s: &mut App) {
    let centre = s.tab().map_or(0, |t| t.view.vis.current);
    s.ocr.error = None;
    #[cfg(any(windows, target_os = "linux"))]
    if matches!(crate::ocr_models::status(), crate::ocr_models::Status::Missing | crate::ocr_models::Status::Failed(_)) {
        crate::ocr_models::start();
    }
    if let Some(save) = s.ocr.failed_save.take() {
        s.ocr.begin_save(save.doc, save.snapshot, save.source, save.target, centre);
    } else if let Some(doc) = s.ocr.failed_batch.take() {
        s.ocr.begin_recognize(doc, centre);
    }
    wake();
}

pub fn dismiss_error(s: &mut App) {
    s.ocr.error = None;
    s.ocr.failed_save = None;
    s.ocr.failed_batch = None;
}

pub fn toggle_error_details(s: &mut App) {
    if let Some((_, _, _, open)) = &mut s.ocr.error {
        *open = !*open;
    }
}

/// Tools ▸ Recognise all pages: queue every unrecognised page of the active document across the
/// native worker pool, nearest the page in view first. Works even when `auto-ocr` is off.
pub fn recognize_all(s: &mut App) {
    let Some((doc, centre)) = s.tab().and_then(|t| Some((t.doc.clone()?, t.view.vis.current))) else { return };
    s.ocr.begin_recognize(doc, centre);
}

pub fn recognize_for_search(s: &mut App) {
    recognize_all(s);
}

/// File ▸ Save searchable PDF…: ask where to save, recognise any remaining scanned pages if needed,
/// and write a dual-layer searchable copy atomically on a background thread.
pub fn save_searchable_pdf(s: &mut App, tx: &mut rune::Tx) {
    let Some(tab) = s.tab().filter(|tab| tab.doc.as_ref().is_some_and(|d| d.is_editable())) else { return };
    let id = tab.id;
    let options = crate::ocr_types::save_dialog_options(&tab.path, &tab.title);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| {
        save_searchable_tab(s, id, target);
    });
}

/// Save the active tab as a searchable PDF straight to `target` (the headless entry point behind
/// [`save_searchable_pdf`]'s Save dialog).
pub fn save_searchable_to(s: &mut App, target: crate::files::Target) {
    let Some(id) = s.tab().map(|t| t.id) else { return };
    save_searchable_tab(s, id, target);
}

fn save_searchable_tab(s: &mut App, tab_id: u64, target: crate::files::Target) {
    let Some(i) = s.tabs.iter().position(|tab| tab.id == tab_id) else { return };
    if !s.tabs[i].doc.as_ref().is_some_and(|d| d.is_editable()) {
        return;
    }
    if i == s.active {
        crate::edit::commit_typing(s);
    }
    let tab = &s.tabs[i];
    if let Some(doc) = tab.doc.clone() {
        let snapshot = tab.edit.editor.as_ref().map(|ed| ed.doc.clone());
        let source = tab.path.clone();
        let centre = tab.view.vis.current;
        s.ocr.begin_save(doc, snapshot, source, target, centre);
        wake();
    }
}

pub fn has_unread_scans(s: &App) -> bool {
    let Some(doc) = s.tab().and_then(|tab| tab.doc.as_ref()) else { return false };
    (0..doc.page_count()).any(|page| doc.ocr_page(page).is_none() && doc.ocr_regions_known(page).is_some_and(|regions| !regions.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reader_core::{OcrLine, OcrPage, OcrWord, Point, Quad, SearchOptions};

    /// A tiny 2-page PDF where every page is a full-page raster image with no text layer.
    fn scan_pdf(pages: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut offsets = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let push = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, id: usize, body: &[u8]| {
            while offsets.len() < id {
                offsets.push(0);
            }
            offsets[id - 1] = out.len();
            out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };
        let kids: String = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect::<Vec<_>>().join(" ");
        let content_id = 3 + pages;
        let image_id = content_id + 1;
        push(&mut out, &mut offsets, 1, b"<< /Type /Catalog /Pages 2 0 R >>");
        push(&mut out, &mut offsets, 2, format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>").as_bytes());
        for i in 0..pages {
            push(
                &mut out,
                &mut offsets,
                3 + i,
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /XObject << /Im1 {image_id} 0 R >> >> /Contents {content_id} 0 R >>").as_bytes(),
            );
        }
        let stream = b"q 300 0 0 400 0 0 cm /Im1 Do Q";
        let mut c = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        c.extend_from_slice(stream);
        c.extend_from_slice(b"\nendstream");
        push(&mut out, &mut offsets, content_id, &c);
        let pixels = vec![0x7fu8; 64];
        let mut im = format!("<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n", pixels.len()).into_bytes();
        im.extend_from_slice(&pixels);
        im.extend_from_slice(b"\nendstream");
        push(&mut out, &mut offsets, image_id, &im);
        let xref = out.len();
        let count = offsets.len() + 1;
        out.extend_from_slice(format!("xref\n0 {count}\n0000000000 65535 f \n").as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        out
    }

    fn fake_ocr_page(word: &str) -> OcrPage {
        OcrPage {
            engine: "test".into(),
            ms: 1.0,
            regions: Vec::new(),
            lines: vec![OcrLine {
                words: vec![OcrWord {
                    text: word.into(),
                    quad: Quad { points: [Point::new(20.0, 40.0), Point::new(140.0, 40.0), Point::new(140.0, 60.0), Point::new(20.0, 60.0)] },
                    confidence: 0.99,
                }],
                block: 0,
                rtl: false,
                hyphenated: false,
            }],
        }
    }

    /// `auto-ocr` defaults to true, persists cleanly in `settings.toml` (written only when false),
    /// prevents automatic queuing and cancels in-flight auto jobs immediately when turned off,
    /// while manual `recognize_all` and `recognize_page` still queue and survive `auto-ocr = false`.
    #[test]
    fn auto_ocr_toggle_gates_and_cancels_auto_jobs_without_blocking_manual() {
        let mut app = crate::app::init_headless();
        // Zero background workers so queued/running transitions are deterministic and never touch
        // the network or system OCR models.
        app.ocr = Ocr::new(0);
        let doc = Document::from_bytes(scan_pdf(4), None).expect("scan pdf opens");
        let id = doc.id();

        crate::config::with_test("version = 1\n", || {
            assert!(auto_enabled(), "auto-ocr defaults on");
            assert!(crate::config::problems().is_empty());

            // Auto ON: visible queues page 0 and neighbours (1, 2).
            visible(&mut app, &doc, 0..1);
            assert!(app.ocr.auto_enqueued() >= 1);
            assert!(app.ocr.auto_busy());
            assert_eq!(app.ocr.state(id, 0), Some(State::Queued));

            // Simulate an in-flight automatic job on page 0 and a manual job on page 3.
            let auto_cancel = CancelToken::new();
            let manual_cancel = CancelToken::new();
            {
                let mut sh = app.ocr.shared.0.lock().unwrap();
                sh.queue.retain(|q| q.page != 0);
                sh.running.push(Running { key: (id, 0), job: 1, manual: false, force: false, cancel: auto_cancel.clone() });
                sh.forced.insert((id, 3));
                sh.running.push(Running { key: (id, 3), job: 2, manual: true, force: true, cancel: manual_cancel.clone() });
            }
            app.ocr.state.insert((id, 0), State::Running);
            app.ocr.state.insert((id, 3), State::Running);

            // Turning auto-ocr OFF persists `auto-ocr = false`, drains queued auto jobs, cancels
            // the running auto job, and keeps the manual job alive.
            set_auto_enabled(&mut app, false);
            assert!(!auto_enabled());
            assert!(crate::config::export().contains("auto-ocr = false"));
            assert!(crate::config::problems().is_empty());
            assert!(auto_cancel.is_cancelled(), "running auto job cancelled immediately");
            assert!(!manual_cancel.is_cancelled(), "running manual job left untouched");
            assert!(!app.ocr.auto_busy());
            assert_eq!(app.ocr.state(id, 0), None);
            assert_eq!(app.ocr.state(id, 1), None);
            assert_eq!(app.ocr.state(id, 3), Some(State::Running));

            // While OFF, calling visible never queues anything.
            let before = app.ocr.auto_enqueued();
            visible(&mut app, &doc, 0..2);
            assert_eq!(app.ocr.auto_enqueued(), before);
            assert!(!app.ocr.auto_busy());
            assert_eq!(app.ocr.state(id, 0), None);

            // Manual batch (`begin_recognize`) still queues all remaining pages and shows the pill.
            app.ocr.begin_recognize(doc.clone(), 0);
            assert_eq!(app.ocr.auto_enqueued(), before, "manual batch is not counted as auto");
            assert!(!app.ocr.auto_busy());
            assert!(matches!(web_prompt(&app), Some(WebOcrPrompt::Batch { done: 0, total: 4, saving: false })));
            assert_eq!(app.ocr.state(id, 0), Some(State::Queued));

            // Scrolling while OFF does not cancel the manual batch.
            visible(&mut app, &doc, 2..3);
            assert!(matches!(web_prompt(&app), Some(WebOcrPrompt::Batch { done: 0, total: 4, saving: false })));
            assert_eq!(app.ocr.state(id, 0), Some(State::Queued));

            // Cancelling the batch clears its pill and non-forced pages, keeping the forced page 3.
            cancel_batch(&mut app);
            assert_eq!(web_prompt(&app), None);
            assert_eq!(app.ocr.state(id, 0), None);
            assert!(!manual_cancel.is_cancelled());

            // Turning auto-ocr back ON removes the key from settings.toml (default is true).
            set_auto_enabled(&mut app, true);
            assert!(auto_enabled());
            assert!(!crate::config::export().contains("auto-ocr"));
        });
    }

    /// `save_searchable_to` writes a valid dual-layer searchable PDF atomically: re-opening it
    /// with an empty OCR cache finds the embedded words via `Document::search`, and the completion
    /// toast carries a `Countdown` bar.
    #[test]
    fn save_searchable_pdf_embeds_searchable_text_layer() {
        let dir = std::env::temp_dir().join(format!("reader-ocr-save-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("scan.pdf");
        let dst = dir.join("scan-searchable.pdf");
        std::fs::write(&src, scan_pdf(2)).unwrap();

        let mut app = crate::app::init_headless();
        app.ocr = Ocr::new(0);
        let doc = Document::open(&src).expect("open scan");
        // Both pages already have recognised words: save proceeds straight to writing.
        doc.set_ocr(0, fake_ocr_page("QUARTZITE")).unwrap();
        doc.set_ocr(1, fake_ocr_page("VERDIGRIS")).unwrap();
        app.ocr.begin_save(doc, None, src.clone(), dst.clone(), 0);

        let start = std::time::Instant::now();
        while !app.ocr.saving.is_empty() && start.elapsed() < Duration::from_secs(10) {
            let _ = finished(&mut app);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.ocr.saving.is_empty(), "save completed");
        assert_eq!(web_prompt(&app), None, "no error pill");
        let (kind, toast, timer) = done_toast(&app).expect("completion toast shown");
        assert_eq!(kind, DoneKind::Saved);
        assert!(toast.contains("scan-searchable.pdf"), "toast names file: {toast}");
        assert!(timer.until.is_some(), "countdown running");

        // Re-open fresh (no OCR cache, no `set_ocr`): both words are searchable in the PDF itself.
        let reopened = Document::open(&dst).expect("reopen searchable pdf");
        assert_eq!(reopened.page_count(), 2);
        assert!(reopened.ocr_page(0).is_none());
        let cancel = CancelToken::new();
        let mut pages0 = Vec::new();
        reopened
            .search("QUARTZITE", SearchOptions::default(), 0..2, &cancel, |p, hits| {
                if !hits.is_empty() {
                    pages0.push(p);
                }
                true
            })
            .expect("search p0");
        let mut pages1 = Vec::new();
        reopened
            .search("VERDIGRIS", SearchOptions::default(), 0..2, &cancel, |p, hits| {
                if !hits.is_empty() {
                    pages1.push(p);
                }
                true
            })
            .expect("search p1");
        assert_eq!(pages0, [0], "found QUARTZITE on page 0");
        assert_eq!(pages1, [1], "found VERDIGRIS on page 1");

        // Re-saving with an overlapping OCR word plus a new non-overlapping word must not double
        // the already-embedded QUARTZITE, while still embedding OBSIDIAN.
        let mut mixed = fake_ocr_page("QUARTZITE");
        mixed.lines.push(OcrLine {
            words: vec![OcrWord {
                text: "OBSIDIAN".into(),
                quad: Quad { points: [Point::new(20.0, 200.0), Point::new(140.0, 200.0), Point::new(140.0, 220.0), Point::new(20.0, 220.0)] },
                confidence: 0.99,
            }],
            block: 1,
            rtl: false,
            hyphenated: false,
        });
        reopened.set_ocr(0, mixed).unwrap();
        let resaved_bytes = crate::ocr_types::build_searchable(&reopened, None, &dst, &cancel, |_, _| {}).expect("resave");
        let resaved = Document::from_bytes(resaved_bytes, None).expect("reopen resaved");
        let p0_text = resaved.text_page(0).unwrap().text();
        assert_eq!(p0_text.matches("QUARTZITE").count(), 1, "no duplicate QUARTZITE: {p0_text:?}");
        assert_eq!(p0_text.matches("OBSIDIAN").count(), 1, "added OBSIDIAN: {p0_text:?}");

        // An accepted pending save on doc A survives begin_recognize on a done doc B and survives
        // carry() (an edit preview replacing doc A).
        let doc_a = Document::from_bytes(scan_pdf(2), None).unwrap();
        let doc_b = Document::from_bytes(scan_pdf(1), None).unwrap();
        doc_b.set_ocr(0, fake_ocr_page("DONE")).unwrap();
        let dst_a = dir.join("a-searchable.pdf");
        app.ocr.begin_save(doc_a.clone(), None, src.clone(), dst_a, 0);
        assert!(app.ocr.pending_save.is_some());
        app.ocr.begin_recognize(doc_b, 0);
        assert!(app.ocr.pending_save.is_some(), "done doc B must not clear doc A's pending save");
        app.ocr.carry(doc_a.id(), doc_a.id() + 9999, &[(0, 0), (1, 1)]);
        assert!(app.ocr.pending_save.is_some(), "carry must keep doc A's pending save");
        assert_eq!(app.ocr.state(doc_a.id(), 0), Some(State::Queued), "carry keeps old state for pending save");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Running `Save searchable PDF…` shows the progress bar with advancing per-page progress and
    /// Cancel across both the OCR batch and the embed/write phase, survives a stale cancellation
    /// queued ahead of a finished batch page, and clears cleanly on cancel, tab close, error and
    /// completion.
    #[test]
    fn save_searchable_pdf_progress_cancel_error_and_tab_close() {
        const FRAME: f64 = 1.0 / 60.0;
        let dir = std::env::temp_dir().join(format!("reader-ocr-progress-test-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("scan.pdf");
        let dst = dir.join("scan-searchable.pdf");
        std::fs::write(&src, scan_pdf(3)).unwrap();

        let window = (1180.0, 800.0);
        let mut rt = crate::build_headless_app(window).headless_runtime(window, rune::Env::new(false, 1.0));
        let (ev_tx, ev_rx) = channel();
        rt.state.settle = true;
        rt.state.ocr = Ocr::new(0);
        rt.state.ocr.events = ev_rx;
        rt.frame(FRAME);
        rt.update(|s, _| {
            s.tabs.clear();
            s.open_path(src.clone());
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while rt.state.tab().is_none_or(|t| t.doc.is_none()) {
            assert!(std::time::Instant::now() < deadline, "timed out opening scan");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        rt.frame(FRAME);

        let bar_ratio = |rt: &rune::Runtime<App>| -> Option<(f32, String)> {
            let els = rt.elements();
            let line = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("ocr-web-line"))?;
            let fill = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some("ocr-web-fill"))?;
            assert_eq!(line.role, "progressbar");
            assert!(line.rect[2] > 20.0 && line.rect[3] >= 2.0, "bad bar rect: {:?}", line.rect);
            Some((fill.rect[2] / line.rect[2], line.label.clone().unwrap_or_default()))
        };
        let has = |rt: &rune::Runtime<App>, key: &str| rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some(key));
        let click = |rt: &mut rune::Runtime<App>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(FRAME);
        };

        // 1. Trigger Save searchable PDF via save_searchable_pdf (and confirm the command itself
        //    stays disabled until an OCR layer exists on the document).
        assert!(!crate::commands::by_id("save-searchable-pdf").expect("command").is_enabled(&rt.state));
        rt.update(|s, tx| {
            save_searchable_pdf(s, tx);
        });
        rt.frame(FRAME);
        rt.resolve_file_dialog(Some(dst.clone())).expect("save dialog open");
        rt.frame(FRAME);

        let doc_id = rt.state.tab().unwrap().doc.as_ref().unwrap().id();
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Batch { done: 0, total: 3, saving: true }));
        assert!(has(&rt, "ocr-web-batch") && has(&rt, "ocr-web-batch-cancel"));
        let (r0, _) = bar_ratio(&rt).expect("batch progress bar mounted");
        assert!(r0 < 0.01, "r0={r0}");

        // 2. A stale Cancelled event queued ahead of a replacement Finished event must not drop
        //    the page or leave the batch progress bar stuck.
        rt.state.ocr.shared.0.lock().unwrap().queue.retain(|q| q.key() != (doc_id, 0));
        ev_tx.send(Event::Cancelled((doc_id, 0))).unwrap();
        ev_tx.send(Event::Finished((doc_id, 0), 1, 1.0)).unwrap();
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Batch { done: 1, total: 3, saving: true }));
        let (r1, _) = bar_ratio(&rt).expect("batch progress bar updated");
        assert!((r1 - 1.0 / 3.0).abs() < 0.02, "r1={r1}");

        // 3. Cancel during the OCR batch clears the progress bar and writes nothing.
        click(&mut rt, "ocr-web-batch-cancel");
        assert_eq!(web_prompt(&rt.state), None);
        assert!(rt.state.ocr.pending_save.is_none());
        assert!(!has(&rt, "ocr-web-batch") && bar_ratio(&rt).is_none());
        assert!(!dst.exists());

        // 4. Closing the tab during a pending save batch clears the progress bar immediately.
        rt.update(|s, _| save_searchable_to(s, dst.clone()));
        rt.frame(FRAME);
        assert!(matches!(web_prompt(&rt.state), Some(WebOcrPrompt::Batch { saving: true, .. })));
        rt.update(|s, _| s.close_tab(0));
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), None);
        assert!(rt.state.ocr.pending_save.is_none());
        assert!(!has(&rt, "ocr-web-batch") && bar_ratio(&rt).is_none());

        // 5. Reopen and verify the Saving (embed + write) phase: progress latches in `finished`
        //    so `app::poll` redraws without manual invalidation, advances per page, and cancels.
        rt.update(|s, _| s.open_path(src.clone()));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while rt.state.tab().is_none_or(|t| t.doc.is_none()) {
            assert!(std::time::Instant::now() < deadline, "timed out reopening scan");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        let doc = rt.state.tab().unwrap().doc.clone().unwrap();
        let save_cancel = CancelToken::new();
        let progress = Arc::new(AtomicUsize::new(0));
        let (save_tx, save_rx) = channel();
        rt.update(|s, _| {
            s.ocr.saving.push(Saving {
                save: PendingSave { doc: doc.clone(), snapshot: None, source: src.clone(), target: dst.clone() },
                cancel: save_cancel.clone(),
                progress: progress.clone(),
                done: 0,
                total: 4,
                rx: save_rx,
            });
        });
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 0, total: 4 }));
        assert!(has(&rt, "ocr-web-saving") && has(&rt, "ocr-web-saving-cancel"));
        let (s0, l0) = bar_ratio(&rt).expect("saving progress bar mounted");
        assert!(s0 < 0.01 && l0 == reader_i18n::t::ocr_web_saving_progress(0, 4), "s0={s0} l0={l0:?}");

        progress.store(2, Ordering::Release);
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 0, total: 4 }), "latched only in finished()");
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 2, total: 4 }));
        let (s2, l2) = bar_ratio(&rt).expect("saving progress bar advanced");
        assert!((s2 - 2.0 / 5.0).abs() < 0.02 && l2 == reader_i18n::t::ocr_web_saving_progress(2, 4), "s2={s2} l2={l2:?}");

        progress.store(4, Ordering::Release);
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 4, total: 4 }));
        let (s4, l4) = bar_ratio(&rt).expect("saving progress bar in write stage");
        assert!((s4 - 4.0 / 5.0).abs() < 0.02 && l4 == reader_i18n::t::ocr_web_saving(), "s4={s4} l4={l4:?}");

        click(&mut rt, "ocr-web-saving-cancel");
        assert!(save_cancel.is_cancelled());
        assert_eq!(web_prompt(&rt.state), None);
        assert!(!has(&rt, "ocr-web-saving") && bar_ratio(&rt).is_none());
        drop(save_tx);

        // 6. `build_searchable` reports every page and stops early when cancelled.
        for p in 0..3 {
            doc.set_ocr(p, fake_ocr_page(&format!("WORD{p}"))).unwrap();
        }
        let mut seen = Vec::new();
        let ok = crate::ocr_types::build_searchable(&doc, None, &src, &CancelToken::new(), |d, t| seen.push((d, t)));
        assert!(ok.is_ok());
        assert_eq!(seen, [(1, 3), (2, 3), (3, 3)]);

        let mid_cancel = CancelToken::new();
        let mut seen_cancel = Vec::new();
        let err = crate::ocr_types::build_searchable(&doc, None, &src, &mid_cancel, |d, t| {
            seen_cancel.push((d, t));
            if d == 1 {
                mid_cancel.cancel();
            }
        });
        assert!(err.is_err());
        assert_eq!(seen_cancel, [(1, 3)]);

        // 7. A failed write replaces the Saving progress bar with the error pill (never stuck).
        let bad_dst = dir.join("no-such-dir").join("out.pdf");
        rt.update(|s, _| save_searchable_to(s, bad_dst));
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 0, total: 3 }));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !rt.state.ocr.saving.is_empty() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for failed save");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        rt.frame(FRAME);
        assert!(matches!(web_prompt(&rt.state), Some(WebOcrPrompt::Error { kind: WebOcrErrorKind::SaveFailed, .. })));
        assert!(!has(&rt, "ocr-web-saving") && bar_ratio(&rt).is_none() && has(&rt, "ocr-web-error"));
        click(&mut rt, "ocr-web-error-close");
        assert_eq!(web_prompt(&rt.state), None);
        assert!(!has(&rt, "ocr-web-error"));

        // 8. A successful write clears the Saving progress bar and shows the completion pill.
        rt.update(|s, _| save_searchable_to(s, dst.clone()));
        assert_eq!(web_prompt(&rt.state), Some(WebOcrPrompt::Saving { done: 0, total: 3 }));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !rt.state.ocr.saving.is_empty() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for save");
            rt.frame(FRAME);
            std::thread::yield_now();
        }
        rt.frame(FRAME);
        assert_eq!(web_prompt(&rt.state), None);
        assert!(!has(&rt, "ocr-web-saving") && bar_ratio(&rt).is_none() && has(&rt, "ocr-saved-pill"));
        assert!(dst.exists());

        drop(rt);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
