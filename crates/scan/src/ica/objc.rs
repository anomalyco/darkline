//! ImageCaptureCore's objects, on the main thread only: the browser, the scanners it sees, and our
//! delegates, which turn ICA's callbacks into events other threads wait for.
//!
//! The framework is loaded with dlopen on first use and its classes looked up by name, rather than
//! linked through objc2-image-capture-core, whose link attribute would load ImageCaptureCore (and
//! what it loads) at launch in every process that links this crate, scanning or not.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, NSObject, NSObjectProtocol};
use objc2::{define_class, msg_send, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, Message};
use objc2_foundation::{NSArray, NSError, NSIndexSet, NSNumber, NSString, NSURL};

use crate::{Connection, DeviceInfo, Error, ErrorKind, Result};

const FRAMEWORK: &CStr = c"/System/Library/Frameworks/ImageCaptureCore.framework/ImageCaptureCore";

// ICDeviceTypeMask and ICDeviceLocationTypeMask: scanners, wherever they are.
const BROWSE_SCANNERS: usize = 0x2 | 0x100 | 0x200 | 0x400 | 0x800 | 0xFE00;
pub(crate) const FLATBED: usize = 0;
pub(crate) const FEEDER: usize = 3;

/// Load ImageCaptureCore (once) and declare our delegates' protocols.
pub(crate) fn load() -> Result<()> {
    static LOADED: OnceLock<bool> = OnceLock::new();
    let ok = *LOADED.get_or_init(|| {
        // SAFETY: a system framework path; the handle is kept for the process.
        let h = unsafe { libc::dlopen(FRAMEWORK.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if h.is_null() || AnyClass::get(c"ICDeviceBrowser").is_none() {
            return false;
        }
        // Declared at run time: the protocols exist only once the framework is loaded.
        conform(BrowserDelegate::class(), &[c"ICDeviceBrowserDelegate"]);
        conform(DeviceDelegate::class(), &[c"ICDeviceDelegate", c"ICScannerDeviceDelegate"]);
        true
    });
    if ok { Ok(()) } else { Err(Error::new(ErrorKind::Io, "ImageCaptureCore couldn't be loaded")) }
}

fn conform(cls: &AnyClass, names: &[&CStr]) {
    for n in names {
        if let Some(p) = AnyProtocol::get(n) {
            // SAFETY: adding a protocol the class's methods implement; the class is ours.
            unsafe { objc2::ffi::class_addProtocol((cls as *const AnyClass).cast_mut(), p) };
        }
    }
}

/// The scanners the browser sees now, for every thread.
pub(crate) static PRESENT: Mutex<Vec<DeviceInfo>> = Mutex::new(Vec::new());
pub(crate) static PRESENT_CHANGED: Condvar = Condvar::new();

/// What an opened scanner's delegate heard, for the thread waiting on it.
#[derive(Default)]
pub(crate) struct Chan {
    pub m: Mutex<Ev>,
    pub cv: Condvar,
}

#[derive(Default)]
pub(crate) struct Ev {
    /// The session's opening: Ok, or ICA's error.
    pub opened: Option<std::result::Result<(), (isize, String)>>,
    pub ready: bool,
    pub removed: bool,
    pub closed: bool,
    /// The close error, if ICA reported one with `didCloseSessionWithError:`.
    pub close_error: Option<(isize, String)>,
    /// The functional unit a select is waiting for, and its answer.
    pub want: Option<usize>,
    pub selected: Option<std::result::Result<(), (isize, String)>>,
    pub pages: VecDeque<PathBuf>,
    /// Each "scan complete", with its error if it had one.
    pub completed: VecDeque<Option<(isize, String)>>,
    /// Errors the scanner reported meanwhile (a jam comes this way).
    pub errors: Vec<(isize, String)>,
    /// Reads of the scanner's status since the session opened (each one updates
    /// `documentLoaded`).
    pub status_reads: u32,
}

impl Chan {
    fn update(&self, f: impl FnOnce(&mut Ev)) {
        f(&mut self.m.lock().unwrap_or_else(|e| e.into_inner()));
        self.cv.notify_all();
    }
}

fn error_of(e: Option<&NSError>) -> Option<(isize, String)> {
    e.map(|e| (e.code(), e.localizedDescription().to_string()))
}

fn string(s: Option<Retained<NSString>>) -> Option<String> {
    s.map(|s| s.to_string()).filter(|s| !s.is_empty())
}

/// Whether `dev` is a scanner. The browser hands over cameras too, its scanner mask set (macOS
/// 26.7: an iPhone and an iPad on USB), and a scanner's selectors sent to a camera throw an
/// Objective-C exception, which aborts the process: the app died when an agent started a scan.
fn is_scanner(dev: &AnyObject) -> bool {
    // SAFETY: NSObject's isKindOfClass:, with a class ImageCaptureCore defines.
    AnyClass::get(c"ICScannerDevice").is_some_and(|cls| unsafe { msg_send![dev, isKindOfClass: cls] })
}

pub(crate) fn info_of(dev: &AnyObject) -> Option<DeviceInfo> {
    // SAFETY: ICDevice's properties, read on the main thread.
    let (uuid, name, transport) = unsafe {
        let uuid: Option<Retained<NSString>> = msg_send![dev, UUIDString];
        let name: Option<Retained<NSString>> = msg_send![dev, name];
        let transport: Option<Retained<NSString>> = msg_send![dev, transportType];
        (string(uuid)?, string(name), string(transport).unwrap_or_default())
    };
    let connection = if transport.contains("USB") {
        Connection::Usb
    } else if transport.contains("TCPIP") || transport.contains("Bonjour") {
        Connection::Network
    } else {
        Connection::Unknown
    };
    Some(DeviceInfo { id: crate::DeviceId::new("ica", &uuid), name: name.unwrap_or_else(|| "Scanner".into()), connection, uuid: Some(uuid), address: None })
}

/// A functional unit counts as selected once it has resolutions. A scanner just opened first
/// reports an empty placeholder of type 0 (flatbed: no resolutions, no size, even on a feeder
/// scan), then the unit itself; a scan on the placeholder fails with -9933.
pub(crate) fn populated(unit: &AnyObject) -> bool {
    // SAFETY: ICScannerFunctionalUnit's supportedResolutions, on the main thread.
    let r: Option<Retained<NSIndexSet>> = unsafe { msg_send![unit, supportedResolutions] };
    r.is_some_and(|r| r.count() > 0)
}

pub(crate) fn unit_type(unit: &AnyObject) -> usize {
    // SAFETY: ICScannerFunctionalUnit's type.
    unsafe { msg_send![unit, type] }
}

pub(crate) fn selected_unit(dev: &AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: ICScannerDevice's selectedFunctionalUnit.
    unsafe { msg_send![dev, selectedFunctionalUnit] }
}

pub(crate) fn unit_types(dev: &AnyObject) -> Vec<usize> {
    // SAFETY: ICScannerDevice's availableFunctionalUnitTypes.
    let a: Option<Retained<NSArray<NSNumber>>> = unsafe { msg_send![dev, availableFunctionalUnitTypes] };
    a.map(|a| a.iter().map(|n| n.as_usize()).collect()).unwrap_or_default()
}

pub(crate) fn indexes(set: Option<Retained<NSIndexSet>>) -> Vec<u32> {
    let Some(set) = set else { return Vec::new() };
    let mut out = Vec::new();
    let mut i = set.firstIndex();
    // NSNotFound ends it.
    while i != isize::MAX as usize {
        out.push(i as u32);
        i = set.indexGreaterThanIndex(i);
    }
    out
}

pub(crate) fn file_url(path: &std::path::Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ReaderScanIcaBrowserDelegate"]
    pub(crate) struct BrowserDelegate;

    unsafe impl NSObjectProtocol for BrowserDelegate {}

    impl BrowserDelegate {
        #[unsafe(method(deviceBrowser:didAddDevice:moreComing:))]
        fn did_add(&self, _browser: &AnyObject, device: &AnyObject, _more: bool) {
            if !is_scanner(device) {
                return;
            }
            let Some(info) = info_of(device) else { return };
            WORLD.with_borrow_mut(|w| w.present.push(device.retain()));
            let mut p = PRESENT.lock().unwrap_or_else(|e| e.into_inner());
            p.retain(|d| d.id != info.id);
            p.push(info);
            PRESENT_CHANGED.notify_all();
        }

        #[unsafe(method(deviceBrowser:didRemoveDevice:moreGoing:))]
        fn did_remove(&self, _browser: &AnyObject, device: &AnyObject, _more: bool) {
            WORLD.with_borrow_mut(|w| w.present.retain(|d| !std::ptr::eq(&**d, device)));
            if let Some(info) = info_of(device) {
                PRESENT.lock().unwrap_or_else(|e| e.into_inner()).retain(|d| d.id != info.id);
                PRESENT_CHANGED.notify_all();
            }
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ReaderScanIcaDeviceDelegate"]
    #[ivars = Arc<Chan>]
    pub(crate) struct DeviceDelegate;

    unsafe impl NSObjectProtocol for DeviceDelegate {}

    impl DeviceDelegate {
        #[unsafe(method(didRemoveDevice:))]
        fn did_remove(&self, _device: &AnyObject) {
            self.ivars().update(|e| e.removed = true);
        }

        #[unsafe(method(device:didOpenSessionWithError:))]
        fn did_open(&self, _device: &AnyObject, error: Option<&NSError>) {
            let r = error_of(error).map_or(Ok(()), Err);
            self.ivars().update(|e| e.opened = Some(r));
        }

        #[unsafe(method(deviceDidBecomeReady:))]
        fn did_become_ready(&self, _device: &AnyObject) {
            self.ivars().update(|e| e.ready = true);
        }

        #[unsafe(method(device:didCloseSessionWithError:))]
        fn did_close(&self, _device: &AnyObject, error: Option<&NSError>) {
            let err = error_of(error);
            self.ivars().update(|e| {
                e.closed = true;
                e.close_error = err;
            });
        }

        #[unsafe(method(device:didEncounterError:))]
        fn did_encounter_error(&self, _device: &AnyObject, error: Option<&NSError>) {
            if let Some(err) = error_of(error) {
                self.ivars().update(|e| e.errors.push(err));
            }
        }

        /// A read of the scanner's status comes with an empty dictionary (seen as one per eSCL
        /// `ScannerStatus` request, `documentLoaded` already updated); notices such as "warming
        /// up" carry keys.
        #[unsafe(method(device:didReceiveStatusInformation:))]
        fn did_receive_status(&self, _device: &AnyObject, status: &AnyObject) {
            // SAFETY: an NSDictionary's count.
            let n: usize = unsafe { msg_send![status, count] };
            if n == 0 {
                self.ivars().update(|e| e.status_reads += 1);
            }
        }

        #[unsafe(method(scannerDeviceDidBecomeAvailable:))]
        fn did_become_available(&self, _device: &AnyObject) {}

        #[unsafe(method(scannerDevice:didSelectFunctionalUnit:error:))]
        fn did_select(&self, _device: &AnyObject, unit: Option<&AnyObject>, error: Option<&NSError>) {
            let err = error_of(error);
            let got = unit.map(|u| (unit_type(u), populated(u)));
            self.ivars().update(|e| {
                let Some(want) = e.want else { return };
                match (err, got) {
                    (Some(err), _) => e.selected = Some(Err(err)),
                    (None, Some((t, true))) if t == want => e.selected = Some(Ok(())),
                    // The placeholder, or a unit on its way to the one asked for.
                    _ => {}
                }
            });
        }

        #[unsafe(method(scannerDevice:didScanToURL:))]
        fn did_scan_to_url(&self, _device: &AnyObject, url: &NSURL) {
            if let Some(p) = url.path() {
                self.ivars().update(|e| e.pages.push_back(PathBuf::from(p.to_string())));
            }
        }

        #[unsafe(method(scannerDevice:didCompleteOverviewScanWithError:))]
        fn did_complete_overview(&self, _device: &AnyObject, _error: Option<&NSError>) {}

        #[unsafe(method(scannerDevice:didCompleteScanWithError:))]
        fn did_complete_scan(&self, _device: &AnyObject, error: Option<&NSError>) {
            let err = error_of(error);
            self.ivars().update(|e| e.completed.push_back(err));
        }
    }
);

impl DeviceDelegate {
    fn new(mtm: MainThreadMarker, chan: Arc<Chan>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(chan);
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

#[derive(Default)]
struct World {
    browser: Option<(Retained<AnyObject>, Retained<BrowserDelegate>)>,
    present: Vec<Retained<AnyObject>>,
    /// Scanners we have a session with: their uuid, the device and its delegate (which ICA
    /// doesn't retain).
    opened: Vec<(String, Retained<AnyObject>, Retained<DeviceDelegate>)>,
}

thread_local! {
    // Only ever touched on the main thread.
    static WORLD: RefCell<World> = RefCell::default();
}

/// Start browsing for scanners, once (main thread). It goes on for the process: ICA's browser
/// costs nothing while idle, and a scanner seen once opens at once.
pub(crate) fn start_browser() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    WORLD.with_borrow_mut(|w| {
        if w.browser.is_some() {
            return true;
        }
        let Some(cls) = AnyClass::get(c"ICDeviceBrowser") else { return false };
        let delegate: Retained<BrowserDelegate> = {
            let this = BrowserDelegate::alloc(mtm).set_ivars(());
            // SAFETY: NSObject's init.
            unsafe { msg_send![super(this), init] }
        };
        // SAFETY: ICDeviceBrowser's documented setup, on the main thread; the delegate is kept
        // alive in WORLD for as long as the browser.
        let browser: Retained<AnyObject> = unsafe {
            let b: Retained<AnyObject> = msg_send![cls, new];
            let _: () = msg_send![&*b, setDelegate: &*delegate];
            let _: () = msg_send![&*b, setBrowsedDeviceTypeMask: BROWSE_SCANNERS];
            let _: () = msg_send![&*b, start];
            b
        };
        w.browser = Some((browser, delegate));
        true
    })
}

/// Begin a session with the scanner `uuid` (main thread), its events to `chan`.
pub(crate) fn open_session(uuid: &str, chan: Arc<Chan>) -> Result<()> {
    let mtm = MainThreadMarker::new().expect("on the main thread");
    WORLD.with_borrow_mut(|w| {
        let same = |d: &AnyObject| info_of(d).and_then(|i| i.uuid).is_some_and(|u| u.eq_ignore_ascii_case(uuid));
        if w.opened.iter().any(|(u, ..)| u.eq_ignore_ascii_case(uuid)) {
            return Err(Error::new(ErrorKind::Busy, "the scanner is already in use by this program"));
        }
        let dev = w.present.iter().find(|d| same(d)).cloned().ok_or_else(|| Error::new(ErrorKind::NotFound, "ImageCaptureCore no longer sees the scanner"))?;
        let delegate = DeviceDelegate::new(mtm, chan);
        // SAFETY: ICDevice's delegate (kept alive in WORLD until the session closes) and
        // requestOpenSession, on the main thread.
        unsafe {
            let _: () = msg_send![&*dev, setDelegate: &*delegate];
            let _: () = msg_send![&*dev, requestOpenSession];
        }
        w.opened.push((uuid.to_string(), dev, delegate));
        Ok(())
    })
}

/// Run `f` on our open scanner `uuid` (main thread); `None` when it isn't open.
pub(crate) fn with_opened<R>(uuid: &str, f: impl FnOnce(&AnyObject) -> R) -> Option<R> {
    let dev = WORLD.with_borrow(|w| w.opened.iter().find(|(u, ..)| u == uuid).map(|(_, d, _)| d.clone()))?;
    Some(f(&dev))
}

/// Whether ICDevice reports an open session for `uuid` (main thread).
pub(crate) fn has_open_session(uuid: &str) -> bool {
    with_opened(uuid, |dev| {
        // SAFETY: ICDevice's hasOpenSession, on the main thread.
        let open: bool = unsafe { msg_send![dev, hasOpenSession] };
        open
    })
    .unwrap_or(false)
}

/// End our session with `uuid` (main thread).
pub(crate) fn close_session(uuid: &str) {
    // SAFETY: requestCloseSession on the main thread; the delegate stays until `forget`.
    with_opened(uuid, |dev| -> () { unsafe { msg_send![dev, requestCloseSession] } });
}

/// Let go of `uuid`'s device and delegate (main thread), after its session closed or was given
/// up on. Only removes the entry when it is the delegate for `chan` and `uuid`: a late forget
/// can never detach a newer session's delegate.
pub(crate) fn forget(uuid: &str, chan: &Arc<Chan>) {
    let gone = WORLD.with_borrow_mut(|w| {
        let i = w.opened.iter().position(|(u, _, d)| u == uuid && Arc::ptr_eq(d.ivars(), chan))?;
        Some(w.opened.remove(i))
    });
    if let Some((_, dev, _delegate)) = gone {
        // SAFETY: on the main thread; the delegate is cleared before it's released.
        unsafe {
            let _: () = msg_send![&*dev, setDelegate: None::<&AnyObject>];
        }
    }
}

/// Ask for the session again after ICA failed to open it (main thread).
pub(crate) fn reopen_session(uuid: &str) {
    // SAFETY: requestOpenSession on the main thread, its delegate still set.
    with_opened(uuid, |dev| -> () { unsafe { msg_send![dev, requestOpenSession] } });
}
