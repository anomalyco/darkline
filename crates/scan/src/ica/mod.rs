//! ImageCaptureCore, macOS's own scanner stack: AirScan (eSCL) scanners on the network and
//! over USB, and every scanner whose maker ships an ICA driver. It leads on macOS; our eSCL client
//! stays for network scanners when ICA can't be used (a process whose main thread doesn't run its
//! run loop), and a scanner both reach is listed once, as ICA's (`Scanners::discover`).
//!
//! What ICA does that its documentation doesn't say, seen against the fake eSCL scanner on
//! macOS 26.7 (`tests/it/ica.rs`):
//! - Its callbacks come only on the main thread's run loop (`main_loop`).
//! - A scanner just opened reports a placeholder functional unit first (`objc::populated`).
//! - An empty feeder isn't an error: ICA reads the scanner's status, starts no job and reports the
//!   scan complete with no page. `documentLoaded` is what ICA's last read of the scanner's status
//!   said: maybe one as the session opens (or none, the value left from an earlier session), the
//!   next within three seconds, then every three, and sometimes one on selecting a functional
//!   unit, each followed by `didReceiveStatusInformation` with an empty dictionary
//!   (`Ica::feeder_loaded`).
//! - A jam, and other trouble with the paper, comes as `didEncounterError` -9933 ("received
//!   unsolicited scanner error info") with words for it ("The document feeder is jammed."), and
//!   then the scan completes with no error, the pages before it delivered (`map_error`).
//! - `cancelScan` lets the page in transfer finish (ICA fetches it but doesn't hand it over),
//!   reports the scan complete with no error, then again with -9924.
//! - In file mode ICA hands over an AirScan scanner's own JPEG, byte for byte. (A maker's driver
//!   gives ICA pixels, and ICA encodes the JPEG asked for.)

mod main_loop;
mod objc;

pub use main_loop::run;

use crate::ica_session::{CLOSE_COOLDOWN, CloseTracker, OPEN, OpenAction, OpenWait, decide_open, next_wait_slice};
use crate::*;
use objc::{Chan, Ev, FEEDER, FLATBED};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSIndexSet, NSPoint, NSRect, NSSize, NSString};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A call into ICA: the main thread runs it at once unless its run loop isn't running.
const CALL: Duration = Duration::from_secs(5);
/// Selecting a functional unit (a slow scanner reads its state first).
const SELECT: Duration = Duration::from_secs(30);
/// A scanner seen before is listed at once; a network one ICA hasn't seen yet takes about 0.1 s,
/// longer on a busy network.
const APPEAR: Duration = Duration::from_secs(8);
/// No word from a scan in progress for this long: the scanner is gone.
const SILENT: Duration = Duration::from_secs(300);
/// ICA reads an open scanner's status this often (above), so `documentLoaded` is never older
/// than this once a read has come.
const STATUS_POLL: Duration = Duration::from_secs(3);
/// How long dropping a scanner waits for ICA to close its session.
const CLOSE: Duration = Duration::from_secs(5);
/// How long a feeder run's clean end waits for an error that may come after it (`scan`).
const TRAILING_ERROR: Duration = Duration::from_millis(300);

/// When each device's session last closed, so a reopen waits for the scanner and ICA to let go.
static LAST_CLOSED: std::sync::Mutex<CloseTracker> = std::sync::Mutex::new(CloseTracker::new());

/// Scanners through ImageCaptureCore. Nothing loads until a discovery or an open.
#[derive(Default)]
pub struct Backend;

impl Backend {
    pub fn new() -> Self {
        Self
    }
}

/// ICA, loaded, its browser running, and the main thread there to answer.
fn ready() -> Result<()> {
    objc::load()?;
    match main_loop::call(CALL, objc::start_browser) {
        Some(true) => Ok(()),
        Some(false) => Err(Error::new(ErrorKind::Io, "ImageCaptureCore couldn't start browsing")),
        None => Err(Error::new(ErrorKind::Io, "ImageCaptureCore answers only on the main thread's run loop, and this program's isn't running (reader_scan::main_loop runs it)")),
    }
}

impl crate::Backend for Backend {
    fn name(&self) -> &'static str {
        "ica"
    }

    fn discover(&self, timeout: Duration, cancel: &Cancel, found: &mut dyn FnMut(DeviceInfo)) -> Result<()> {
        ready()?;
        cancel.on_cancel(|| {
            let _g = objc::PRESENT.lock();
            objc::PRESENT_CHANGED.notify_all();
        });
        let deadline = Instant::now() + timeout;
        let mut told: Vec<DeviceId> = Vec::new();
        loop {
            let new = main_loop::wait(&objc::PRESENT, &objc::PRESENT_CHANGED, deadline, |p| {
                let new: Vec<DeviceInfo> = p.iter().filter(|d| !told.contains(&d.id)).cloned().collect();
                (!new.is_empty() || cancel.is_cancelled()).then_some(new)
            });
            let Some(new) = new else { return Ok(()) };
            for d in new {
                told.push(d.id.clone());
                found(d);
            }
            if cancel.is_cancelled() {
                return Ok(());
            }
        }
    }

    fn open(&self, id: &DeviceId) -> Result<Box<dyn Device>> {
        ready()?;
        let key = id.key().to_string();
        let info = main_loop::wait(&objc::PRESENT, &objc::PRESENT_CHANGED, Instant::now() + APPEAR, |p| p.iter().find(|d| d.id.key().eq_ignore_ascii_case(&key)).cloned())
            .ok_or_else(|| Error::new(ErrorKind::NotFound, format!("ImageCaptureCore doesn't see the scanner {id}")))?;
        let uuid = info.uuid.clone().unwrap_or_else(|| key.clone());
        // A scanner closed just now is still exiting in AirScanScanner and icdd may still be
        // reaping its PID: wait out the cooldown before asking for a new session. If it leaves the
        // browser during the wait, open_session below reports NotFound cleanly.
        let wait = LAST_CLOSED.lock().unwrap_or_else(|e| e.into_inner()).cooldown_remaining(&uuid, Instant::now(), CLOSE_COOLDOWN);
        if !wait.is_zero() {
            let _ = main_loop::wait(&objc::PRESENT, &objc::PRESENT_CHANGED, Instant::now() + wait, |p| {
                (!p.iter().any(|d| d.id.key().eq_ignore_ascii_case(&key))).then_some(())
            });
        }
        let chan = Arc::new(Chan::default());
        let (u, c) = (uuid.clone(), chan.clone());
        main_loop::call(CALL, move || objc::open_session(&u, c)).ok_or_else(not_answering)??;
        let d = Ica { info, uuid, chan, caps: None, units: Vec::new(), opened: Instant::now() };
        let name = d.info.name.clone();
        // A session another process left open (it exited before closing it) makes ICA fail the
        // next open with -21345 until it notices: seen against the fake when a second process
        // opened the scanner just after the first exited. We close ours before exiting (`Drop`);
        // for others', ask again a few times. A session that closes or goes silent while opening is
        // reopened too; one total OPEN deadline bounds every attempt.
        let mut tries = 0;
        let deadline = Instant::now() + OPEN;
        let opened: Result<()> = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let opened_ack = {
                let e = d.chan.m.lock().unwrap_or_else(|e| e.into_inner());
                !e.closed && !e.removed && matches!(e.opened, Some(Ok(())))
            };
            let slice = next_wait_slice(opened_ack, remaining);
            let outcome = match d.wait(slice, |e| {
                if e.removed {
                    Some(OpenWait::Removed)
                } else if e.closed {
                    Some(OpenWait::ClosedDuringOpen(e.close_error.clone()))
                } else {
                    match (&e.opened, e.ready) {
                        (Some(Err(err)), _) => Some(OpenWait::OpenError(err.0, err.1.clone())),
                        (Some(Ok(())), true) => Some(OpenWait::Ready),
                        _ => None,
                    }
                }
            }) {
                Some(outcome) => outcome,
                None => {
                    let opened_ack = {
                        let e = d.chan.m.lock().unwrap_or_else(|e| e.into_inner());
                        !e.closed && !e.removed && matches!(e.opened, Some(Ok(())))
                    };
                    let u = d.uuid.clone();
                    let has_open_session = main_loop::call(CALL, move || objc::has_open_session(&u)).ok_or_else(not_answering)?;
                    OpenWait::TimedOut { opened_ack, has_open_session }
                }
            };
            let rem_after = deadline.saturating_duration_since(Instant::now());
            match decide_open(outcome, tries, rem_after) {
                OpenAction::Connected => break Ok(()),
                OpenAction::Fail(code, text) => break Err(map_error(code, &text, &name, false, 0)),
                OpenAction::Timeout { opened_ack } => break Err(Error::new(ErrorKind::Offline, format!("{name} didn't answer (ImageCaptureCore {})", if opened_ack { "opened a session but the scanner never became ready" } else { "didn't open a session" }))),
                OpenAction::Retry { reopen: false, .. } => continue,
                OpenAction::Retry { delay, reopen: true } => {
                    tries += 1;
                    if !delay.is_zero() {
                        let _ = d.wait(delay.min(rem_after), |e| (e.removed || (!e.closed && matches!(e.opened, Some(Ok(()))))).then_some(()));
                    }
                    enum Reopen {
                        Connected,
                        Removed,
                        Wait,
                        Reopened,
                    }
                    let (u, chan) = (d.uuid.clone(), d.chan.clone());
                    let step = main_loop::call(CALL, move || {
                        let mut e = chan.m.lock().unwrap_or_else(|e| e.into_inner());
                        if e.removed {
                            return Reopen::Removed;
                        }
                        if !e.closed && matches!(e.opened, Some(Ok(()))) {
                            return if e.ready { Reopen::Connected } else { Reopen::Wait };
                        }
                        if !e.closed && objc::has_open_session(&u) {
                            return Reopen::Wait;
                        }
                        e.opened = None;
                        e.ready = false;
                        e.closed = false;
                        e.close_error = None;
                        e.status_reads = 0;
                        drop(e);
                        objc::reopen_session(&u);
                        Reopen::Reopened
                    })
                    .ok_or_else(not_answering)?;
                    match step {
                        Reopen::Connected => break Ok(()),
                        Reopen::Removed => break Err(map_error(0, "it went away", &name, false, 0)),
                        Reopen::Wait | Reopen::Reopened => {}
                    }
                }
            }
        };
        opened?;
        let mut d = d;
        d.opened = Instant::now();
        let u = d.uuid.clone();
        d.units = main_loop::call(CALL, move || objc::with_opened(&u, objc::unit_types).unwrap_or_default()).unwrap_or_default();
        Ok(Box::new(d))
    }
}

fn not_answering() -> Error {
    Error::new(ErrorKind::Io, "ImageCaptureCore stopped answering (the main thread's run loop isn't running)")
}

/// One scanner, with a session open for as long as this lives.
struct Ica {
    info: DeviceInfo,
    uuid: String,
    chan: Arc<Chan>,
    caps: Option<Capabilities>,
    /// ICA's functional unit types the scanner has (flatbed 0, feeder 3, film 1 and 2).
    units: Vec<usize>,
    /// When the session became ready.
    opened: Instant,
}

impl Drop for Ica {
    /// Closes the session and waits for ICA to say so: a process that exits with it open leaves
    /// the scanner unopenable for the next one for a while (`Backend::open`).
    fn drop(&mut self) {
        let already_removed = self.chan.m.lock().unwrap_or_else(|e| e.into_inner()).removed;
        let closing = if already_removed {
            false
        } else {
            let (u, chan) = (self.uuid.clone(), self.chan.clone());
            main_loop::call(CALL, move || {
                let mut e = chan.m.lock().unwrap_or_else(|e| e.into_inner());
                if e.removed {
                    return false;
                }
                let active = (matches!(e.opened, Some(Ok(()))) && !e.closed) || objc::has_open_session(&u);
                if !active {
                    return false;
                }
                e.closed = false;
                e.close_error = None;
                drop(e);
                objc::close_session(&u);
                true
            })
            .unwrap_or(false)
        };
        if closing {
            let _ = self.wait(CLOSE, |e| (e.closed || e.removed).then_some(()));
        }
        let (uuid, chan) = (self.uuid.clone(), self.chan.clone());
        let _ = main_loop::call(CALL, move || objc::forget(&uuid, &chan));
        LAST_CLOSED.lock().unwrap_or_else(|e| e.into_inner()).record_close(&self.uuid, Instant::now());
    }
}

/// What a functional unit says about itself (read on the main thread).
struct UnitProps {
    resolutions: Vec<u32>,
    bit_depths: Vec<u32>,
    /// Its largest area, in points.
    size: Size,
    duplex: bool,
    loaded: bool,
    busy: bool,
}

fn props(unit: &AnyObject) -> UnitProps {
    // SAFETY: ICScannerFunctionalUnit's properties, on the main thread. Inches are among every
    // unit's measurement units (ICA's own default here was centimetres).
    unsafe {
        let _: () = msg_send![unit, setMeasurementUnit: 0usize];
        let size: NSSize = msg_send![unit, physicalSize];
        let res: Option<Retained<NSIndexSet>> = msg_send![unit, supportedResolutions];
        let depths: Option<Retained<NSIndexSet>> = msg_send![unit, supportedBitDepths];
        let busy: bool = msg_send![unit, scanInProgress];
        let feeder = objc::unit_type(unit) == FEEDER;
        let (duplex, loaded) = if feeder { (msg_send![unit, supportsDuplexScanning], msg_send![unit, documentLoaded]) } else { (false, false) };
        UnitProps { resolutions: objc::indexes(res), bit_depths: objc::indexes(depths), size: Size { w: (size.width * 72.0) as f32, h: (size.height * 72.0) as f32 }, duplex, loaded, busy }
    }
}

impl Ica {
    fn wait<R>(&self, timeout: Duration, ready: impl FnMut(&mut Ev) -> Option<R>) -> Option<R> {
        main_loop::wait(&self.chan.m, &self.chan.cv, Instant::now() + timeout, ready)
    }

    /// Run `f` on the scanner, on the main thread.
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&AnyObject) -> R + Send + 'static) -> Result<R> {
        let uuid = self.uuid.clone();
        main_loop::call(CALL, move || objc::with_opened(&uuid, f)).ok_or_else(not_answering)?.ok_or_else(|| Error::new(ErrorKind::Offline, format!("{} went away", self.info.name)))
    }

    /// Select functional unit `unit` and wait until ICA has it (not its placeholder).
    fn select(&self, unit: usize) -> Result<()> {
        let name = self.info.name.clone();
        self.chan.update_with(|e| {
            e.want = Some(unit);
            e.selected = None;
        });
        let already = self.on(move |dev| {
            let cur = objc::selected_unit(dev);
            if cur.as_deref().is_some_and(|u| objc::unit_type(u) == unit && objc::populated(u)) {
                return true;
            }
            // SAFETY: ICScannerDevice's requestSelectFunctionalUnit, on the main thread.
            unsafe { msg_send![dev, requestSelectFunctionalUnit: unit] }
            false
        })?;
        if already {
            return Ok(());
        }
        match self.wait(SELECT, |e| if e.removed { Some(Err((0, "it went away".into()))) } else { e.selected.take() }) {
            Some(Ok(())) => Ok(()),
            Some(Err((code, text))) => Err(map_error(code, &text, &name, false, 0)),
            None => Err(Error::new(ErrorKind::Offline, format!("{name} didn't switch to its {}", if unit == FEEDER { "document feeder" } else { "glass" }))),
        }
    }

    /// The selected unit's properties.
    fn props(&self) -> Result<UnitProps> {
        self.on(|dev| objc::selected_unit(dev).map(|u| props(&u)))?.ok_or_else(|| Error::new(ErrorKind::Failed, format!("{} has no functional unit selected", self.info.name)))
    }

    fn caps(&mut self) -> Result<Capabilities> {
        if let Some(c) = &self.caps {
            return Ok(c.clone());
        }
        let mut sources = Vec::new();
        for (unit, source) in [(FLATBED, Source::Flatbed), (FEEDER, Source::Feeder)] {
            if !self.units.contains(&unit) {
                continue;
            }
            self.select(unit)?;
            let p = self.props()?;
            let mut colour_modes = vec![ColourMode::Colour, ColourMode::Grey];
            if p.bit_depths.contains(&1) {
                colour_modes.push(ColourMode::BlackAndWhite);
            }
            sources.push(SourceCaps { source, duplex: p.duplex, colour_modes, resolutions: p.resolutions, min_size: Size::default(), max_size: p.size, feeder_capacity: None });
        }
        let c = Capabilities { sources };
        self.caps = Some(c.clone());
        Ok(c)
    }

    /// Whether paper is in the feeder (selected). Once ICA has read the scanner's status in this
    /// session, or could have (the session older than one poll), `documentLoaded` is as fresh as
    /// ICA gets, so an empty feeder answers at once. Just after opening it may still be a value
    /// left from an earlier session (once, against the fake, ICA skipped a job on such a stale
    /// "empty" in a new session), so an empty feeder waits for ICA's first read, which comes
    /// within three seconds of opening.
    fn feeder_loaded(&self) -> Result<bool> {
        let reads = self.chan.m.lock().unwrap_or_else(|e| e.into_inner()).status_reads;
        match paper(self.props()?.loaded, reads, self.opened.elapsed()) {
            Paper::Loaded => Ok(true),
            Paper::Empty => Ok(false),
            Paper::WaitForRead(left) => {
                let _ = self.wait(left + Duration::from_millis(500), |e| (e.status_reads > 0 || e.removed).then_some(()));
                Ok(self.props()?.loaded)
            }
        }
    }
}

/// What `documentLoaded` means now (`Ica::feeder_loaded`).
#[derive(Debug, PartialEq)]
enum Paper {
    Loaded,
    /// Empty, as fresh as ICA knows.
    Empty,
    /// Empty by what may be a value from before this session: wait up to this long for ICA's first
    /// read of the status.
    WaitForRead(Duration),
}

fn paper(loaded: bool, status_reads: u32, since_open: Duration) -> Paper {
    if loaded {
        Paper::Loaded
    } else if status_reads > 0 || since_open >= STATUS_POLL {
        Paper::Empty
    } else {
        Paper::WaitForRead(STATUS_POLL - since_open)
    }
}

impl Chan {
    fn update_with(&self, f: impl FnOnce(&mut Ev)) {
        f(&mut self.m.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

/// ICA's NSError codes, and for -9933 (the scanner reporting trouble) its words.
///
/// Nothing but the words tells one trouble from another. Against the fake eSCL scanner a jam, an
/// open feeder hatch and a double feed each came as `didEncounterError` with the same domain
/// (com.apple.ImageCaptureCore) and code (-9933), a `userInfo` of `NSLocalizedDescription` alone
/// ("The document feeder is jammed.", "The document feeder hatch is open.", "Check the document
/// feeder for errors."), no status notice, and the same functional unit afterwards: its state
/// back to ready, `documentLoaded` false at ICA's next read, as when the paper runs out. So the
/// kind is told from English words. The words stayed English with `-AppleLanguages (de)` in a
/// command-line process; a bundled app may get them translated, and then, as for words this
/// doesn't know (the double feed's), the kind is `Failed` (`scanner_error`) with the scanner's
/// words as the message and the pages before it kept: the person at the scanner reads what to do
/// either way, and continuing the batch works the same.
fn map_error(code: isize, text: &str, name: &str, feeder: bool, pages: u32) -> Error {
    let after = if pages > 0 { format!(" after page {pages}") } else { String::new() };
    let t = text.to_lowercase();
    let (kind, msg) = match code {
        -9924 => (ErrorKind::Cancelled, "cancelled".to_string()),
        -9925 | -9926 => (ErrorKind::Busy, format!("{name} is in use by {}", if code == -9925 { "someone on this Mac" } else { "another computer" })),
        // Not found, not open, failed to open, session not opened; the session closed under us.
        -9901 | -9902 | -9927 | -9958 | -21349 | -21345 | -21344 => (ErrorKind::Offline, format!("{name} didn't answer: {text}")),
        -9933 if t.contains("jam") => (ErrorKind::PaperJam, format!("paper jam in {name}'s feeder{after}: {text}")),
        -9933 if t.contains("double") || t.contains("multi") => (ErrorKind::DoubleFeed, format!("two sheets may have fed together in {name}{after}: {text}")),
        -9933 if t.contains("cover") || t.contains("door") || t.contains("hatch") || t.contains("lid") => (ErrorKind::CoverOpen, format!("{name}'s cover is open: {text}")),
        -9933 if feeder && (t.contains("no paper") || t.contains("empty") || t.contains("no document")) => (ErrorKind::NoPaper, format!("{name}'s feeder is empty")),
        0 => (ErrorKind::Offline, format!("{name}: {text}")),
        _ => (ErrorKind::Failed, format!("{name}{after}: {text} (ImageCaptureCore {code})")),
    };
    Error::new(kind, msg)
}

/// ICA's paper sizes for a feeder (ICScannerDocumentType), from a size in points.
fn document_type(s: Size) -> Option<usize> {
    let near = |a: Size| (a.w - s.w).abs() < 3.0 && (a.h - s.h).abs() < 3.0;
    [(Size::A4, 1), (Size::LETTER, 3), (Size { w: 612.0, h: 1008.0 }, 4), (Size { w: 419.53, h: 595.28 }, 5)].into_iter().find(|(a, _)| near(*a)).map(|(_, t)| t)
}

/// A folder of our own for ICA to write pages into, removed with this.
struct PageDir(PathBuf);

impl PageDir {
    fn new() -> Result<Self> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("reader-scan-ica-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        crate::lock::private_dir(&d)?;
        Ok(Self(d))
    }
}

impl Drop for PageDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum Step {
    Page(PathBuf),
    Complete(Option<(isize, String)>),
    Removed,
}

impl Device for Ica {
    fn info(&self) -> &DeviceInfo {
        &self.info
    }

    fn capabilities(&mut self) -> Result<Capabilities> {
        self.caps()
    }

    /// ICA says nothing about the scanner's state but whether it's scanning; the feeder's paper
    /// is `documentLoaded` (selecting the feeder to read it), which can't tell a jam from no paper.
    fn status(&mut self) -> Result<Status> {
        let has_feeder = self.units.contains(&FEEDER);
        if has_feeder {
            self.select(FEEDER)?;
        }
        // The feeder's paper as fresh as a scan would take it (`feeder_loaded`).
        let loaded = has_feeder && self.feeder_loaded()?;
        let p = self.props()?;
        Ok(Status { state: if p.busy { State::Busy } else { State::Idle }, feeder: has_feeder.then_some(if loaded { Feeder::Loaded } else { Feeder::Empty }) })
    }

    fn scan(&mut self, settings: &Settings, cancel: &Cancel, sink: &mut dyn FnMut(Event)) -> Result<Done> {
        let name = self.info.name.clone();
        let caps = self.caps()?;
        let feeder = settings.source == Source::Feeder;
        let src = caps.source(settings.source).cloned().ok_or_else(|| Error::new(ErrorKind::Unsupported, format!("{name} has no {}", if feeder { "document feeder" } else { "glass" })))?;
        if feeder && settings.duplex && !src.duplex {
            return Err(Error::new(ErrorKind::Unsupported, format!("{name} scans one side of a sheet only")));
        }
        let dpi = src.resolutions.iter().copied().min_by_key(|r| r.abs_diff(settings.dpi)).unwrap_or(settings.dpi);
        if dpi != settings.dpi {
            sink(Event::Warning(Warning { kind: WarningKind::SettingChanged, message: format!("{name} scans at {dpi} dpi, not {}", settings.dpi) }));
        }
        self.select(if feeder { FEEDER } else { FLATBED })?;
        if feeder && !self.feeder_loaded()? {
            return Err(Error::new(ErrorKind::NoPaper, format!("{name}'s feeder is empty")));
        }
        let doc_type = match (feeder, settings.size) {
            (true, Some(s)) => {
                let t = document_type(s);
                if t.is_none() {
                    sink(Event::Warning(Warning { kind: WarningKind::SettingChanged, message: format!("{name}'s feeder scans its own paper sizes; the size asked for isn't one") }));
                }
                t
            }
            _ => None,
        };
        // Black and white comes as grey and is thresholded after, as with eSCL.
        let rgb = settings.colour == ColourMode::Colour;
        let area = settings.size.unwrap_or(src.max_size);
        let area = Size { w: area.w.min(src.max_size.w), h: area.h.min(src.max_size.h) };
        let dir = PageDir::new()?;
        let (duplex, path) = (feeder && settings.duplex, dir.0.clone());
        self.chan.update_with(|e| {
            e.pages.clear();
            e.completed.clear();
            e.errors.clear();
        });
        self.on(move |dev| {
            let Some(unit) = objc::selected_unit(dev) else { return };
            // SAFETY: ICScannerFunctionalUnit's and ICScannerDevice's settings, then requestScan, on
            // the main thread. Sizes in inches (props set the unit to them); the scan area's
            // origin is the glass's top left.
            unsafe {
                let _: () = msg_send![&*unit, setMeasurementUnit: 0usize];
                let _: () = msg_send![&*unit, setResolution: dpi as usize];
                let _: () = msg_send![&*unit, setBitDepth: 8usize];
                let _: () = msg_send![&*unit, setPixelDataType: if rgb { 2usize } else { 1usize }];
                if feeder {
                    if let Some(t) = doc_type {
                        let _: () = msg_send![&*unit, setDocumentType: t];
                    }
                    let _: () = msg_send![&*unit, setDuplexScanningEnabled: duplex];
                } else {
                    let r = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(area.w as f64 / 72.0, area.h as f64 / 72.0));
                    let _: () = msg_send![&*unit, setScanArea: r];
                }
                let _: () = msg_send![dev, setTransferMode: 0usize];
                let _: () = msg_send![dev, setDownloadsDirectory: &*objc::file_url(&path)];
                let _: () = msg_send![dev, setDocumentName: &*NSString::from_str("page")];
                let _: () = msg_send![dev, setDocumentUTI: &*NSString::from_str("public.jpeg")];
                let _: () = msg_send![dev, requestScan];
            }
        })?;
        let uuid = self.uuid.clone();
        let chan = self.chan.clone();
        cancel.on_cancel(move || {
            chan.cv.notify_all();
            main_loop::post(move || {
                objc::with_opened(&uuid, |dev| {
                    // SAFETY: ICScannerDevice's cancelScan, on the main thread.
                    let _: () = unsafe { msg_send![dev, cancelScan] };
                });
            });
        });

        let mut pages = 0u32;
        let mut cancelled_at: Option<Instant> = None;
        let result = loop {
            if cancelled_at.is_none() && cancel.is_cancelled() {
                cancelled_at = Some(Instant::now());
            }
            // After a cancel ICA says complete twice, the second with -9924; give it a few
            // seconds for the page in transfer.
            if cancelled_at.is_some_and(|t| t.elapsed() > Duration::from_secs(15)) {
                break Err(Error::cancelled());
            }
            let step = self.wait(if cancelled_at.is_some() { Duration::from_millis(500) } else { SILENT }, |e| {
                if let Some(p) = e.pages.pop_front() {
                    Some(Step::Page(p))
                } else if let Some(c) = e.completed.pop_front() {
                    Some(Step::Complete(c))
                } else if e.removed {
                    Some(Step::Removed)
                } else if cancel.is_cancelled() && cancelled_at.is_none() {
                    Some(Step::Complete(Some((-1, String::new()))))
                } else {
                    None
                }
            });
            match step {
                None if cancelled_at.is_some() => continue,
                None => break Err(Error::new(ErrorKind::Offline, format!("{name} stopped answering{}", if pages > 0 { format!(" after page {pages}") } else { String::new() }))),
                Some(Step::Removed) => break Err(Error::new(ErrorKind::Offline, format!("{name} went away"))),
                Some(Step::Page(p)) => {
                    // The file stays until the run ends (`PageDir`): ICA names a page after the
                    // first name free in the folder, so removing each as it's read had it write
                    // the next page to a name just read, under load before its callback for it.
                    let data = std::fs::read(&p);
                    if cancelled_at.is_some() {
                        continue;
                    }
                    let image = match data.ok().and_then(Image::jpeg) {
                        Some(i) => i,
                        None => break Err(Error::new(ErrorKind::Failed, format!("{name} sent page {} as something other than a JPEG", pages + 1))),
                    };
                    let side = if duplex && pages % 2 == 1 { Side::Back } else { Side::Front };
                    sink(Event::PageStarted { page: pages, side });
                    sink(Event::Page(Page { page: pages, side, image, dpi: [dpi as f32; 2], blank: None }));
                    pages += 1;
                }
                // Our own wake-up for a cancel: go round and note it.
                Some(Step::Complete(Some((-1, _)))) => continue,
                Some(Step::Complete(Some((-9924, _)))) => break Err(Error::cancelled()),
                Some(Step::Complete(_)) if cancelled_at.is_some() => continue,
                Some(Step::Complete(Some((code, text)))) => break Err(map_error(code, &text, &name, feeder, pages)),
                Some(Step::Complete(None)) => {
                    // ICA's error for the trouble that ended a run usually comes before its
                    // "complete", but not always: with many sessions at once it came 1.6 ms
                    // after. A clean end is taken once a short wait brings no error.
                    if feeder {
                        let _ = self.wait(TRAILING_ERROR, |e| (!e.errors.is_empty() || e.removed).then_some(()));
                    }
                    let reported = std::mem::take(&mut self.chan.m.lock().unwrap_or_else(|e| e.into_inner()).errors);
                    if let Some((code, text)) = reported.into_iter().next() {
                        break Err(map_error(code, &text, &name, feeder, pages));
                    }
                    break match (pages, feeder) {
                        (0, true) => Err(Error::new(ErrorKind::NoPaper, format!("{name}'s feeder is empty"))),
                        (0, false) => Err(Error::new(ErrorKind::Failed, format!("{name} sent no page"))),
                        _ => Ok(()),
                    };
                }
            }
        };
        drop(dir);
        result.map(|()| {
            let d = Done { pages };
            sink(Event::Done(d));
            d
        })
    }
}
