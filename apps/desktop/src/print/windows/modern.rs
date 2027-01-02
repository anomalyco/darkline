//! The Windows 11 print dialog (`IPrintManagerInterop`), with its preview drawn by us.
//!
//! The dialog runs in PrintDialog.exe and asks the print document source we hand it for pages:
//! `Paginate` when its settings change (we say how many sheets), `MakePage` for each sheet it
//! previews (our renderer's pixels, as a texture) and `MakeDocument` on Print, where the job's
//! sheets go into the job as XPS pages of PNG bands. Preview and job
//! are the same print-ready PDF's pages (`reader_ops::print`, laid out on the dialog's paper by
//! core's `place`), so what the preview shows is what prints. The driver applies copies, two-sided,
//! the paper's tray and colour from the PrintTicket; we apply the pages, the layout and our two
//! options among the dialog's settings: Scale (Windows has none of its own) and Comments and markups.

use super::super::windows_outcome::{
    Completion, ModernRun, Outcome, SCALE_ACTUAL, SCALE_FIT, SCALE_SHRINK, WaitSnapshot, WaitStop,
    decide, poll_wait, scale_of, supports_modern_dialog,
};
use super::super::{Job, Layout, prepare, trace};
use reader_core::{CancelToken, Document, PixelRect, RenderRequest};
use reader_i18n::t;
use reader_ops::edit::EditDoc;
use reader_ops::print::spool::windows::MAX_DPI;
use reader_ops::print::{LOW_QUALITY_DPI, PrintOptions, PrintPermission, Scale, Sheet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Foundation::{IPropertyValue, PropertyValue, TypedEventHandler};
use windows::Graphics::Printing::OptionDetails::{PrintTaskOptionChangedEventArgs, PrintTaskOptionDetails};
use windows::Graphics::Printing::{
    IPrintDocumentSource, IPrintDocumentSource_Impl, PrintColorMode, PrintManager, PrintOrientation, PrintTask, PrintTaskCompletedEventArgs, PrintTaskCompletion, PrintTaskOptions,
    PrintTaskRequestedEventArgs, PrintTaskSourceRequestedHandler, StandardPrintTaskOptions,
};
use windows::Win32::Foundation::{E_FAIL, HWND};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat8bppGray, GUID_WICPixelFormat24bppBGR, IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::Graphics::Printing::{FinalPageCount, IPrintPreviewDxgiPackageTarget};
use windows::Win32::Storage::Xps::Printing::{ID_DOCUMENTPACKAGETARGET_MSXPS, IPrintDocumentPackageTarget};
use windows::Win32::Storage::Xps::{IXpsDocumentPackageTarget, XPS_IMAGE_TYPE_PNG, XPS_POINT, XPS_RECT, XPS_SEGMENT_TYPE_LINE, XPS_SIZE};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IStream, STREAM_SEEK_SET};
use windows::Win32::System::WinRT::Printing::{
    IPrintDocumentPageSource, IPrintDocumentPageSource_Impl, IPrintManagerInterop, IPrintPreviewPageCollection, IPrintPreviewPageCollection_Impl,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GWL_STYLE, GetWindowLongW, IsWindow, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage, WS_DISABLED,
};
use windows::core::{HSTRING, IInspectable, Interface, Ref, implement};
use windows_future::{AsyncStatus, IAsyncOperation};

/// Pixels rendered and sent at once.
const BAND_BYTES: usize = 16 << 20;
/// Our options' ids among the dialog's.
const MARKUPS: &str = "markups";
const SCALE: &str = "scale";

/// Rasteriser threads for a band: one render at a time, so all but one core (the window's).
fn threads() -> u16 {
    std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1)) as u16
}

/// `MakePage`'s "the page the app shows first": the dialog's preview opens on it, and its
/// "Current page" prints it.
const JOB_PAGE_APPLICATION_DEFINED: u32 = u32::MAX;
/// Maximum wait after `ShowPrintUIForWindowAsync` succeeds before giving up if Windows never even
/// raises `PrintTaskRequested`.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum wait after `PrintTaskRequested` before giving up if Windows never connects to our
/// document source (`GetPreviewPageCollection` or `MakeDocument`). Once connected, the dialog can
/// stay open indefinitely.
const SOURCE_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Grace period after the owner window is re-enabled while still waiting for Windows to connect
/// to our document source, so a normal `PrintTask::Completed` event can arrive before treating a
/// stalled panel as dismissed.
const DISMISS_GRACE: Duration = Duration::from_millis(500);

#[repr(C)]
struct RtlOsVersionInfoW {
    dw_os_version_info_size: u32,
    dw_major_version: u32,
    dw_minor_version: u32,
    dw_build_number: u32,
    dw_platform_id: u32,
    sz_csd_version: [u16; 128],
}

/// Real Windows `(major, minor, build)` from `ntdll!RtlGetVersion`, unaffected by manifest
/// compatibility shims that cap `GetVersionExW` at 6.2.
#[allow(unsafe_code)]
fn windows_version() -> Option<(u32, u32, u32)> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    const NTDLL: [u16; 10] = [
        b'n' as u16, b't' as u16, b'd' as u16, b'l' as u16, b'l' as u16,
        b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;

    // SAFETY: `NTDLL` is NUL-terminated UTF-16; `ntdll.dll` is mapped in every Windows process.
    let module = unsafe { GetModuleHandleW(NTDLL.as_ptr()) };
    if module.is_null() {
        return None;
    }
    // SAFETY: `module` is a valid loaded module handle and `"RtlGetVersion"` is NUL-terminated.
    let proc = unsafe { GetProcAddress(module, c"RtlGetVersion".as_ptr().cast()) }?;
    // SAFETY: `ntdll!RtlGetVersion` has signature `NTSTATUS (WINAPI *)(PRTL_OSVERSIONINFOW)`.
    let rtl_get_version: RtlGetVersionFn = unsafe { std::mem::transmute(proc) };
    let mut info = RtlOsVersionInfoW {
        dw_os_version_info_size: size_of::<RtlOsVersionInfoW>() as u32,
        dw_major_version: 0,
        dw_minor_version: 0,
        dw_build_number: 0,
        dw_platform_id: 0,
        sz_csd_version: [0; 128],
    };
    // SAFETY: `info` is valid for writes and `dw_os_version_info_size` equals its exact byte size.
    let status = unsafe { rtl_get_version(&mut info) };
    (status == 0).then_some((info.dw_major_version, info.dw_minor_version, info.dw_build_number))
}

#[allow(unsafe_code)]
fn owner_alive(hwnd: HWND) -> bool {
    // SAFETY: `IsWindow` safely validates any HWND.
    unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

#[allow(unsafe_code)]
fn owner_disabled(hwnd: HWND) -> bool {
    // SAFETY: `GetWindowLongW` safely reads the window style flags for `hwnd` (returns 0 if invalid).
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    (style & WS_DISABLED.0) != 0
}

/// How the dialog went.
pub enum Shown {
    /// It showed: printed, cancelled, or the job failed.
    Done(Result<(), String>),
    /// This Windows has no such dialog for the window (why): the classic one is next.
    Unavailable(Box<Job>, String),
}

/// What the dialog's settings print.
#[derive(Clone)]
struct Plan {
    /// The document's pages (0-based), one a sheet.
    pages: Vec<usize>,
    sheet: Sheet,
    dpi: f32,
    grey: bool,
    markups: bool,
}

/// Fast lifecycle signals polled by the STA `pump()` loop. Never held across COM calls, I/O, or
/// rendering so the STA message pump can never stall on a worker callback.
#[derive(Default)]
struct Signal {
    /// `PrintTaskRequested` was invoked by Windows.
    requested: bool,
    /// When `PrintTaskRequested` fired, for bounding `SOURCE_CONNECT_TIMEOUT`.
    requested_at: Option<Instant>,
    /// Windows connected to our document source (`GetPreviewPageCollection` or `MakeDocument`).
    source_connected: bool,
    /// `CreatePrintTask` and `task.Completed` succeeded.
    task_registered: bool,
    /// Setup error in `PrintTaskRequested` before `task.Completed` was registered.
    setup_error: Option<String>,
    /// Number of in-flight `MakeDocument` calls (so `show()` waits for `st.failed` before exiting).
    document_active: usize,
    completion: Option<Completion>,
}

/// Shared by the dialog's callbacks, which come from the print system's threads.
/// Lock discipline: never acquire `state` and `signal` while holding the other, and never hold
/// either mutex across outbound COM calls, COM `Release`, I/O, or rendering.
struct Shared {
    state: Mutex<State>,
    signal: Mutex<Signal>,
    owner: isize,
}

struct State {
    /// Taken back when the dialog can't show or fails before `MakeDocument`.
    job: Option<Job>,
    /// The modern panel's orientation seed (All pages, unlike classic's Selection), kept separate
    /// from `job.layout` so classic fallback preserves the selection-based orientation seed.
    layout: Layout,
    markups: bool,
    scale: Scale,
    suggested: bool,
    /// `MakeDocument` was entered (the user clicked Print).
    submitted: bool,
    /// The last `Paginate`'s settings, which `MakePage` draws.
    plan: Option<Plan>,
    preview: Option<IPrintPreviewDxgiPackageTarget>,
    /// The preview's textures' device.
    device: Option<ID3D11Device>,
    preview_error: Option<String>,
    failed: Option<String>,
}

// SAFETY: the COM objects here are the print system's preview target, which it calls from its
// own threads, and a Direct3D 11 device, which is thread-safe; references are cloned/taken under
// the lock and called/dropped outside it.
#[allow(unsafe_code)]
unsafe impl Send for State {}

/// Keeps `signal.document_active > 0` for the full lifetime of a `MakeDocument` invocation.
struct DocumentGuard(Arc<Shared>);

impl DocumentGuard {
    fn enter(shared: &Arc<Shared>) -> Self {
        let mut sig = shared.signal.lock().unwrap();
        sig.document_active += 1;
        sig.source_connected = true;
        drop(sig);
        Self(shared.clone())
    }
}

impl Drop for DocumentGuard {
    fn drop(&mut self) {
        let mut sig = self.0.signal.lock().unwrap();
        sig.document_active = sig.document_active.saturating_sub(1);
    }
}

fn fail(e: impl std::fmt::Display) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, e.to_string())
}

fn string(v: &IInspectable) -> windows::core::Result<String> {
    Ok(v.cast::<IPropertyValue>()?.GetString()?.to_string())
}

fn map_completion(c: PrintTaskCompletion) -> Completion {
    match c {
        PrintTaskCompletion::Abandoned => Completion::Abandoned,
        PrintTaskCompletion::Canceled => Completion::Canceled,
        PrintTaskCompletion::Failed => Completion::Failed,
        PrintTaskCompletion::Submitted => Completion::Submitted,
        _ => Completion::Failed,
    }
}

fn finish(
    shared: &Shared,
    hwnd: HWND,
    wait_start: Instant,
    owner_was_disabled: &mut bool,
    show_error: Option<String>,
    mut stop: WaitStop,
) -> Shown {
    // Atomically decide "re-wait vs. close" under `shared.state` (never holding `state` and
    // `signal` together). If a live panel raced into `GetPreviewPageCollection` or `MakeDocument`
    // as `wait_for_task` exited on a timeout/dismissal, mark `source_connected` and resume waiting
    // for `PrintTask::Completed` rather than tearing down an active print job.
    let (job, was_submitted) = loop {
        let mut st = shared.state.lock().unwrap();
        if show_error.is_none() && stop != WaitStop::Done && (st.submitted || st.preview.is_some()) {
            drop(st);
            shared.signal.lock().unwrap().source_connected = true;
            stop = wait_for_task(shared, hwnd, wait_start, owner_was_disabled);
            continue;
        }
        let was_submitted = st.submitted;
        let job = st.job.take();
        let preview = st.preview.take();
        let device = st.device.take();
        drop(st);
        // Drop COM handles outside both mutexes so `IUnknown::Release` never runs under a lock.
        drop((preview, device));
        break (job, was_submitted);
    };
    if was_submitted {
        // `st.job` is now `None`, so no second `MakeDocument` can start; wait for any in-flight
        // `MakeDocument` to finish writing `st.failed` before deciding the outcome.
        pump(|| shared.signal.lock().unwrap().document_active == 0);
    }
    let (setup_error, completion) = {
        let mut sig = shared.signal.lock().unwrap();
        (sig.setup_error.take(), sig.completion.take())
    };
    let (preview_error, spool_error) = {
        let mut st = shared.state.lock().unwrap();
        (st.preview_error.take(), st.failed.take())
    };
    let run = ModernRun {
        show_error,
        setup_error,
        preview_error,
        submitted: was_submitted,
        spool_error,
        completion,
        source_timed_out: stop == WaitStop::SourceConnectTimeout,
        stalled_dismissed: stop == WaitStop::StalledDismissed,
    };
    trace(&format!("print task {completion:?} (submitted: {was_submitted}, stop: {stop:?})"));
    match decide(run) {
        Outcome::Ok => Shown::Done(Ok(())),
        Outcome::FallbackToClassic(why) => match job {
            Some(job) => Shown::Unavailable(Box::new(job), why),
            None => Shown::Done(Err(why)),
        },
        Outcome::Error(err) => Shown::Done(Err(err)),
    }
}

/// Pump STA messages until the print task completes, fails setup, times out before connecting
/// to our document source (when no modal panel is holding `owner` disabled), or is dismissed
/// while stalled without delivering `Completed`.
fn wait_for_task(shared: &Shared, hwnd: HWND, wait_start: Instant, owner_was_disabled: &mut bool) -> WaitStop {
    let mut owner_reenabled_at: Option<Instant> = None;
    let mut stop = WaitStop::Continue;
    pump(|| {
        let (document_active, requested, requested_at, source_connected, has_completion, has_setup_error) = {
            let sig = shared.signal.lock().unwrap();
            (
                sig.document_active,
                sig.requested,
                sig.requested_at,
                sig.source_connected,
                sig.completion.is_some(),
                sig.setup_error.is_some(),
            )
        };
        let now = Instant::now();
        let request_timed_out = !requested && now.saturating_duration_since(wait_start) >= REQUEST_TIMEOUT;
        let (panel_active, stalled_dismissed) = if requested && !source_connected {
            if !owner_alive(hwnd) {
                (false, true)
            } else if owner_disabled(hwnd) {
                *owner_was_disabled = true;
                owner_reenabled_at = None;
                (true, false)
            } else if *owner_was_disabled {
                let since = *owner_reenabled_at.get_or_insert(now);
                let dismissed = now.saturating_duration_since(since) >= DISMISS_GRACE;
                (!dismissed, dismissed)
            } else {
                (false, false)
            }
        } else {
            (false, false)
        };
        let source_timed_out = requested
            && !source_connected
            && !panel_active
            && requested_at.is_some_and(|t| now.saturating_duration_since(t.max(wait_start)) >= SOURCE_CONNECT_TIMEOUT);
        stop = poll_wait(WaitSnapshot {
            document_active,
            requested,
            source_connected,
            has_completion,
            has_setup_error,
            request_timed_out,
            panel_active,
            source_timed_out,
            stalled_dismissed,
        });
        stop != WaitStop::Continue
    });
    stop
}

/// The dialog over `owner`, and the job it asks for.
#[allow(unsafe_code)]
pub fn show(job: Job, owner: isize) -> Shown {
    if owner == 0 {
        return Shown::Unavailable(Box::new(job), "no window".into());
    }
    match windows_version() {
        Some((major, minor, build)) if !supports_modern_dialog(major, minor, build) => {
            return Shown::Unavailable(
                Box::new(job),
                format!("modern print dialog requires Windows 11 (found {major}.{minor}.{build})"),
            );
        }
        None => {
            return Shown::Unavailable(Box::new(job), "could not determine Windows version".into());
        }
        Some(_) => {}
    }
    match PrintManager::IsSupported() {
        Ok(true) => {}
        Ok(false) => {
            return Shown::Unavailable(Box::new(job), "PrintManager::IsSupported returned false".into());
        }
        Err(e) => {
            return Shown::Unavailable(Box::new(job), format!("PrintManager::IsSupported: {}", e.message()));
        }
    }
    let hwnd = HWND(owner as *mut _);
    let interop = match windows::core::factory::<PrintManager, IPrintManagerInterop>() {
        Ok(i) => i,
        Err(e) => return Shown::Unavailable(Box::new(job), e.message()),
    };
    // SAFETY: the app's window, alive while it owns the dialog.
    let manager: PrintManager = match unsafe { interop.GetForWindow(hwnd) } {
        Ok(m) => m,
        Err(e) => return Shown::Unavailable(Box::new(job), format!("GetForWindow: {}", e.message())),
    };
    let initial_layout = job.layout;
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            job: Some(job),
            layout: initial_layout,
            markups: true,
            scale: Scale::Printable,
            suggested: false,
            submitted: false,
            plan: None,
            preview: None,
            device: None,
            preview_error: None,
            failed: None,
        }),
        signal: Mutex::new(Signal::default()),
        owner,
    });
    let s = shared.clone();
    let handler = TypedEventHandler::<PrintManager, PrintTaskRequestedEventArgs>::new(move |_, args| requested(&s, args));
    let token = match manager.PrintTaskRequested(&handler) {
        Ok(t) => t,
        Err(e) => return Shown::Unavailable(Box::new(shared.state.lock().unwrap().job.take().unwrap()), e.message()),
    };
    let t0 = rune::time::now();
    let mut owner_was_disabled = false;
    // SAFETY: as GetForWindow.
    let op = unsafe { interop.ShowPrintUIForWindowAsync::<IAsyncOperation<bool>>(hwnd) };
    let shown = op.map_err(|e| e.message()).and_then(|op| {
        pump(|| {
            if owner_disabled(hwnd) {
                owner_was_disabled = true;
            }
            !matches!(op.Status(), Ok(AsyncStatus::Started))
        });
        match op.Status() {
            Ok(AsyncStatus::Completed) if op.GetResults().unwrap_or(false) => Ok(()),
            s => Err(format!("ShowPrintUIForWindowAsync: {s:?}, {}", op.ErrorCode().map_or(String::new(), |e| e.message()))),
        }
    });
    let wait_start = Instant::now();
    if let Err(why) = shown {
        let _ = manager.RemovePrintTaskRequested(token);
        return finish(&shared, hwnd, wait_start, &mut owner_was_disabled, Some(why), WaitStop::Done);
    }
    trace(&format!("print dialog shown in {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0));
    // The dialog is modeless and the job spools after it closes: pump until the task finishes,
    // setup fails, or the host stalls before connecting to our document source. Only lock
    // `shared.signal` inside the loop so the STA pump never stalls on worker rendering/spooling.
    let mut stop = wait_for_task(&shared, hwnd, wait_start, &mut owner_was_disabled);
    let _ = manager.RemovePrintTaskRequested(token);
    // If PrintTaskRequested raced right before RemovePrintTaskRequested (after REQUEST_TIMEOUT),
    // wait with the same bounded rules rather than abandoning a live print task or hanging.
    let raced_in_flight = stop == WaitStop::Done && {
        let sig = shared.signal.lock().unwrap();
        sig.requested && sig.setup_error.is_none() && sig.completion.is_none()
    };
    if raced_in_flight {
        stop = wait_for_task(&shared, hwnd, wait_start, &mut owner_was_disabled);
    }
    finish(&shared, hwnd, wait_start, &mut owner_was_disabled, None, stop)
}

/// This thread's messages (the dialog's calls to us arrive as messages) until `done`; completion
/// events come from pool threads without one, so it looks every 50 ms too.
#[allow(unsafe_code)]
fn pump(mut done: impl FnMut() -> bool) {
    let mut msg = MSG::default();
    while !done() {
        // SAFETY: waits on no handles, only for this thread's messages; then dispatches them.
        unsafe {
            MsgWaitForMultipleObjectsEx(None, 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// The dialog wants a print task: its pages are ours, its options the standard ones and ours.
fn requested(shared: &Arc<Shared>, args: Ref<PrintTaskRequestedEventArgs>) -> windows::core::Result<()> {
    let res = requested_inner(shared, args);
    if let Err(e) = &res {
        let mut sig = shared.signal.lock().unwrap();
        if !sig.task_registered && sig.setup_error.is_none() {
            sig.setup_error = Some(format!("PrintTaskRequested: {}", e.message()));
        }
    }
    res
}

fn requested_inner(shared: &Arc<Shared>, args: Ref<PrintTaskRequestedEventArgs>) -> windows::core::Result<()> {
    {
        let mut sig = shared.signal.lock().unwrap();
        if sig.requested {
            return Err(E_FAIL.into());
        }
        sig.requested = true;
        sig.requested_at = Some(Instant::now());
    }
    let args = args.ok()?;
    // This panel opens on All, unlike the classic dialog's Selection. Seed `st.layout` without
    // mutating `job.layout`, so classic fallback keeps the selection-based seed if this dialog
    // fails before submission.
    let (title, landscape) = {
        let mut st = shared.state.lock().unwrap();
        let job = st.job.as_ref().ok_or(E_FAIL)?;
        let title = job.title.clone();
        let layout = if job.selected.is_empty() { job.layout } else { job.layout.mode.layout(&job.sizes, &[]) };
        st.layout = layout;
        (title, layout.landscape)
    };
    let s = shared.clone();
    let source = PrintTaskSourceRequestedHandler::new(move |a| {
        if s.state.lock().unwrap().job.is_none() {
            return Err(E_FAIL.into());
        }
        let source: IPrintDocumentSource = Source(s.clone()).into();
        a.ok()?.SetSource(&source)
    });
    let task = args.Request()?.CreatePrintTask(&HSTRING::from(title), &source)?;
    // Register Completed immediately after CreatePrintTask so any error while configuring optional
    // panel controls below can never leave `pump()` waiting forever for a completion callback.
    let s = shared.clone();
    task.Completed(&TypedEventHandler::<_, PrintTaskCompletedEventArgs>::new(move |_, e| {
        let completion = e.ok().and_then(|e| e.Completion()).map(map_completion).unwrap_or(Completion::Failed);
        s.signal.lock().unwrap().completion = Some(completion);
        Ok(())
    }))?;
    shared.signal.lock().unwrap().task_registered = true;
    if let Err(e) = configure_options(shared, &task, landscape) {
        trace(&format!("print dialog option setup skipped: {}", e.message()));
    }
    Ok(())
}

/// Best-effort setup for orientation seed, page range controls, and our Scale and
/// Comments and markups lists. Failures here must not abort `PrintTaskRequested` or prevent printing.
fn configure_options(shared: &Arc<Shared>, task: &PrintTask, landscape: bool) -> windows::core::Result<()> {
    let options = task.Options()?;
    let suggested = options.SetOrientation(if landscape { PrintOrientation::Landscape } else { PrintOrientation::Portrait }).is_ok();
    shared.state.lock().unwrap().suggested = suggested;
    if let Ok(ranges) = options.PageRangeOptions() {
        let _ = ranges.SetAllowAllPages(true);
        let _ = ranges.SetAllowCurrentPage(true);
        let _ = ranges.SetAllowCustomSetOfPages(true);
    }
    let details = PrintTaskOptionDetails::GetFromPrintTaskOptions(&options)?;
    // Gather standard option ids and snapshot the existing list before clearing `DisplayedOptions`
    // so an unsupported option or Append error on an older/LTSC build never leaves the panel empty.
    let standard = [
        StandardPrintTaskOptions::Copies()?,
        StandardPrintTaskOptions::CustomPageRanges()?,
        StandardPrintTaskOptions::Orientation()?,
        StandardPrintTaskOptions::MediaSize()?,
        StandardPrintTaskOptions::ColorMode()?,
        StandardPrintTaskOptions::Duplex()?,
    ];
    let shown = details.DisplayedOptions()?;
    let existing: Vec<HSTRING> = (0..shown.Size().unwrap_or(0)).filter_map(|i| shown.GetAt(i).ok()).collect();
    shown.Clear()?;
    let mut added = 0usize;
    for o in standard {
        if shown.Append(&o).is_ok() {
            added += 1;
        }
    }
    if added == 0 {
        for o in existing {
            let _ = shown.Append(&o);
        }
        return Err(E_FAIL.into());
    }
    // Each list starts on its first choice, as `State` does. One that can't be added doesn't
    // take the other with it.
    let add = |id: &str, label: &str, choices: &[(&str, &str)]| -> windows::core::Result<()> {
        let list = details.CreateItemListOption(&HSTRING::from(id), &HSTRING::from(label))?;
        for (value, label) in choices {
            list.AddItem(&HSTRING::from(*value), &HSTRING::from(*label))?;
        }
        if let Some((first, _)) = choices.first() {
            list.TrySetValue(&PropertyValue::CreateString(&HSTRING::from(*first))?)?;
        }
        shown.Append(&HSTRING::from(id))
    };
    let scale = add(
        SCALE,
        t::print_scale(),
        &[
            (SCALE_SHRINK, t::print_scale_shrink()),
            (SCALE_FIT, t::print_scale_fit()),
            (SCALE_ACTUAL, t::print_scale_actual()),
        ],
    );
    if let Err(ref e) = scale {
        trace(&format!("print dialog scale option skipped: {}", e.message()));
    }
    let markups = add(MARKUPS, t::print_markups(), &[("on", t::print_on()), ("off", t::print_off())]);
    if let Err(ref e) = markups {
        trace(&format!("print dialog markups option skipped: {}", e.message()));
    }
    if scale.is_err() && markups.is_err() {
        return scale;
    }
    let s = shared.clone();
    details.OptionChanged(&TypedEventHandler::<PrintTaskOptionDetails, PrintTaskOptionChangedEventArgs>::new(move |d, e| {
        let id = string(&e.ok()?.OptionId()?)?;
        if id != MARKUPS && id != SCALE {
            return Ok(());
        }
        let value = string(&d.ok()?.Options()?.Lookup(&HSTRING::from(id.as_str()))?.Value()?)?;
        let preview = {
            let mut st = s.state.lock().unwrap();
            let changed = if id == MARKUPS {
                let next = value == "on";
                let diff = st.markups != next;
                st.markups = next;
                diff
            } else {
                let next = scale_of(&value);
                let diff = st.scale != next;
                st.scale = next;
                diff
            };
            if changed { st.preview.clone() } else { None }
        };
        // SAFETY: the dialog's preview target: it paginates again.
        #[allow(unsafe_code)]
        preview.map_or(Ok(()), |p| unsafe { p.InvalidatePreview() })
    }))?;
    Ok(())
}

/// The dialog's settings for `doc`: its pages (the Pages choice: none listed is all), the paper
/// and printable area of its first sheet, the printer's resolution and colour.
fn plan(doc: &EditDoc, permission: PrintPermission, layout: Layout, options: &PrintTaskOptions, markups: bool, scale: Scale, suggested: bool) -> windows::core::Result<Plan> {
    let d = options.GetPageDescription(1)?;
    let pt = |dip: f32| dip as f64 * 72.0 / 96.0;
    let (w, h, r) = (d.PageSize.Width, d.PageSize.Height, d.ImageableRect);
    // The selected printer can change after SetOrientation. Flipped modes
    // are explicit panel choices even when the dimensions did not swap.
    let orientation = options.Orientation().ok();
    let can_choose = match orientation {
        Some(PrintOrientation::NotAvailable) => false,
        Some(PrintOrientation::Portrait | PrintOrientation::Landscape) => true,
        _ => suggested,
    };
    let mut sheet = layout.sheet(Sheet::new(pt(w), pt(h)), can_choose);
    if matches!(orientation, Some(PrintOrientation::PortraitFlipped | PrintOrientation::LandscapeFlipped)) {
        sheet.auto_rotate = false;
    }
    sheet.scale = scale;
    sheet.margins = [pt(r.X), pt(r.Y), pt(w - r.X - r.Width), pt(h - r.Y - r.Height)].map(|m| m.max(0.0));
    let n = doc.page_count();
    let mut pages = Vec::new();
    if let Ok(ranges) = options.CustomPageRanges() {
        for i in 0..ranges.Size().unwrap_or(0) {
            if let Ok(r) = ranges.GetAt(i)
                && let (Ok(first), Ok(last)) = (r.FirstPageNumber(), r.LastPageNumber())
            {
                let (a, b) = (first.max(1) as usize, (last.max(0) as usize).min(n));
                pages.extend((a - 1)..b);
            }
        }
    }
    if pages.is_empty() {
        pages = (0..n).collect();
    }
    let low = permission == PrintPermission::LowQuality;
    let dpi = (d.DpiX.max(d.DpiY).max(72) as f32).min(if low { LOW_QUALITY_DPI } else { MAX_DPI });
    let grey = matches!(options.ColorMode().ok(), Some(PrintColorMode::Grayscale | PrintColorMode::Monochrome));
    Ok(Plan { pages, sheet, dpi, grey, markups })
}

/// The document source the dialog prints from.
#[implement(IPrintDocumentSource, IPrintDocumentPageSource)]
struct Source(Arc<Shared>);

impl IPrintDocumentSource_Impl for Source_Impl {}

#[allow(unsafe_code)]
impl IPrintDocumentPageSource_Impl for Source_Impl {
    fn GetPreviewPageCollection(&self, target: Ref<IPrintDocumentPackageTarget>) -> windows::core::Result<IPrintPreviewPageCollection> {
        if self.0.state.lock().unwrap().job.is_none() {
            return Err(E_FAIL.into());
        }
        // SAFETY: the dialog's package target, asked for its preview's (outside any mutex).
        let preview: IPrintPreviewDxgiPackageTarget = match target.ok().and_then(|t| unsafe { t.GetPackageTarget(&IPrintPreviewDxgiPackageTarget::IID) }) {
            Ok(p) => p,
            Err(e) => {
                self.0.state.lock().unwrap().preview_error = Some(format!("GetPreviewPageCollection: {}", e.message()));
                return Err(e);
            }
        };
        let (accepted, _old) = {
            let mut st = self.0.state.lock().unwrap();
            if st.job.is_some() {
                (true, st.preview.replace(preview))
            } else {
                (false, Some(preview))
            }
        };
        if !accepted {
            return Err(E_FAIL.into());
        }
        self.0.signal.lock().unwrap().source_connected = true;
        Ok(Collection(self.0.clone()).into())
    }

    fn MakeDocument(&self, options: Ref<IInspectable>, target: Ref<IPrintDocumentPackageTarget>) -> windows::core::Result<()> {
        let _active = DocumentGuard::enter(&self.0);
        let (doc, permission, layout, markups, scale, suggested) = {
            let mut st = self.0.state.lock().unwrap();
            let Some(job) = st.job.as_ref() else {
                return Err(E_FAIL.into());
            };
            let (doc, permission) = (job.doc.clone(), job.permission);
            // Mark submitted as soon as MakeDocument starts so any failure while planning or
            // spooling reports the real error instead of reopening the classic print dialog.
            st.submitted = true;
            (doc, permission, st.layout, st.markups, st.scale, st.suggested)
        };
        let r = (|| -> Result<(), (String, windows::core::Error)> {
            let options: PrintTaskOptions = options.ok().and_then(|o| o.cast()).map_err(|e| (e.message(), e))?;
            let plan = plan(&doc, permission, layout, &options, markups, scale, suggested).map_err(|e| (e.message(), e))?;
            let target = target.ok().map_err(|e| (e.message(), e))?;
            print(&doc, &plan, target).map_err(|msg| {
                let err = fail(&msg);
                (msg, err)
            })
        })();
        if let Err((msg, err)) = r {
            self.0.state.lock().unwrap().failed = Some(msg);
            return Err(err);
        }
        Ok(())
    }
}

/// The preview's pages.
#[implement(IPrintPreviewPageCollection)]
struct Collection(Arc<Shared>);

#[allow(unsafe_code)]
impl IPrintPreviewPageCollection_Impl for Collection_Impl {
    fn Paginate(&self, _current: u32, options: Ref<IInspectable>) -> windows::core::Result<()> {
        let (doc, permission, layout, markups, scale, suggested, preview) = {
            let st = self.0.state.lock().unwrap();
            let Some(job) = st.job.as_ref() else {
                return Err(E_FAIL.into());
            };
            (job.doc.clone(), job.permission, st.layout, st.markups, st.scale, st.suggested, st.preview.clone())
        };
        let r = (|| -> windows::core::Result<Plan> {
            let options: PrintTaskOptions = options.ok()?.cast()?;
            let plan = plan(&doc, permission, layout, &options, markups, scale, suggested)?;
            let preview = preview.ok_or_else(|| fail("no preview target"))?;
            trace(&format!(
                "print preview: {} sheets of {:.0}x{:.0} pt, margins {:?}, scale {:?}, {} dpi{}{}",
                plan.pages.len(),
                plan.sheet.width,
                plan.sheet.height,
                plan.sheet.margins.map(|m| m.round()),
                plan.sheet.scale,
                plan.dpi,
                if plan.grey { ", grey" } else { "" },
                if plan.markups { "" } else { ", no markups" }
            ));
            let n = plan.pages.len() as u32;
            // SAFETY: the dialog's preview target (called outside any mutex).
            unsafe { preview.SetJobPageCount(FinalPageCount, n) }?;
            Ok(plan)
        })();
        let mut st = self.0.state.lock().unwrap();
        match r {
            Ok(plan) => {
                if st.job.is_some() {
                    st.plan = Some(plan);
                    st.preview_error = None;
                }
                Ok(())
            }
            Err(e) => {
                st.preview_error = Some(format!("Paginate: {}", e.message()));
                Err(e)
            }
        }
    }

    fn MakePage(&self, page: u32, width: f32, height: f32) -> windows::core::Result<()> {
        let t0 = rune::time::now();
        let (doc, current, plan, preview, mut d3d) = {
            let st = self.0.state.lock().unwrap();
            let Some(job) = st.job.as_ref() else {
                return Err(E_FAIL.into());
            };
            (job.doc.clone(), job.current, st.plan.clone(), st.preview.clone(), st.device.clone())
        };
        let r = (|| -> windows::core::Result<()> {
            let plan = plan.ok_or_else(|| fail("not paginated"))?;
            let preview = preview.ok_or_else(|| fail("no preview target"))?;
            // The sheet of the page the view is on (else the first, as the pages chosen may leave it out).
            let page = if page == JOB_PAGE_APPLICATION_DEFINED { plan.pages.iter().position(|&p| p == current).map_or(1, |i| i as u32 + 1) } else { page };
            let Some(&index) = page.checked_sub(1).and_then(|i| plan.pages.get(i as usize)) else { return Ok(()) };
            // The sheet fills the preview's box (in DIPs), in the window's pixels.
            // SAFETY: the app's window.
            let px = unsafe { GetDpiForWindow(HWND(self.0.owner as *mut _)) }.max(96) as f64 / 96.0;
            let fit = (width as f64 / (plan.sheet.width * 96.0 / 72.0)).min(height as f64 / (plan.sheet.height * 96.0 / 72.0));
            let scale = (fit * px * 96.0 / 72.0) as f32;
            let o = PrintOptions { pages: vec![index], markups: plan.markups, sheet: Some(plan.sheet), as_image: None, drawn_by_us: true };
            let grey = plan.grey;
            let handoff = prepare(&doc, &o).map_err(fail)?;
            let bmp = Document::open(handoff.path()).map_err(|e| fail(reader_log::chain(&e))).and_then(|sheets| {
                let mut req = RenderRequest::page(0, scale);
                req.threads = threads();
                sheets.render_complete(&req, &CancelToken::new()).map_err(|e| fail(super::super::print_error(e)))
            });
            handoff.done();
            let bmp = bmp?;
            let pixels = bgra(&bmp.data, grey);
            let dev = match d3d.take() {
                Some(d) => d,
                None => {
                    let created = device().map_err(fail)?;
                    let _discarded = {
                        let mut st = self.0.state.lock().unwrap();
                        if st.job.is_some() && st.device.is_none() {
                            st.device = Some(created.clone());
                            None
                        } else {
                            Some(created.clone())
                        }
                    };
                    created
                }
            };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: bmp.width,
                Height: bmp.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: bmp.width * 4, SysMemSlicePitch: 0 };
            let mut texture = None;
            // SAFETY: `pixels` holds the texture's rows as `desc` and `data` describe.
            unsafe { dev.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }?;
            let surface: IDXGISurface = texture.ok_or_else(|| fail("no texture"))?.cast()?;
            let dpi = scale * 72.0;
            // SAFETY: the dialog's preview target, given the page's pixels (called outside any mutex).
            unsafe { preview.DrawPage(page, &surface, dpi, dpi) }?;
            trace(&format!("print preview page {page}: {}x{} px in {:.0} ms (box {width:.0}x{height:.0})", bmp.width, bmp.height, t0.elapsed().as_secs_f64() * 1000.0));
            Ok(())
        })();
        let mut st = self.0.state.lock().unwrap();
        match &r {
            Ok(()) => st.preview_error = None,
            Err(e) => st.preview_error = Some(format!("MakePage: {}", e.message())),
        }
        r
    }
}

/// A Direct3D 11 device: the GPU's, else WARP's.
#[allow(unsafe_code)]
fn device() -> windows::core::Result<ID3D11Device> {
    let make = |kind: D3D_DRIVER_TYPE| {
        let mut device = None;
        // SAFETY: a device of its own, with Direct2D's BGRA.
        unsafe { D3D11CreateDevice(None, kind, Default::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, None) }
            .and_then(|()| device.ok_or_else(|| E_FAIL.into()))
    };
    make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP))
}

/// RGBA as BGRA, or as grey (Rec. 709 luma, as `dib`).
fn bgra(rgba: &[u8], grey: bool) -> Vec<u8> {
    let (px, _) = rgba.as_chunks::<4>();
    if grey {
        px.iter().flat_map(|p| {
            let v = ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8) as u8;
            [v, v, v, 255]
        }).collect()
    } else {
        px.iter().flat_map(|p| [p[2], p[1], p[0], 255]).collect()
    }
}

/// The job's sheets into `target` as XPS: each sheet rendered in bands at `plan.dpi`, each band
/// a PNG (24-bit, or 8-bit grey) filling its strip of the page. The job holds only compressed
/// pages: Direct2D's print control hands the spooler raw bitmaps, some 135 MB a letter page at
/// 600 dpi with three in flight (535 MB at the peak against GDI's 353 for the same 15 pages).
#[allow(unsafe_code)]
fn print(doc: &EditDoc, plan: &Plan, target: &IPrintDocumentPackageTarget) -> Result<(), String> {
    let options = PrintOptions { pages: plan.pages.clone(), markups: plan.markups, sheet: Some(plan.sheet), as_image: None, drawn_by_us: true };
    trace(&format!(
        "print job: {} pages on {:.0}x{:.0} pt at {} dpi, margins {:?}, scale {:?}{}",
        options.pages.len(),
        plan.sheet.width,
        plan.sheet.height,
        plan.dpi,
        plan.sheet.margins.map(|m| m.round()),
        plan.sheet.scale,
        if plan.grey { ", grey" } else { "" }
    ));
    let handoff = prepare(doc, &options)?;
    let sheets = Document::open(handoff.path()).map_err(|e| reader_log::chain(&e));
    let e = |e: windows::core::Error| e.message();
    let r = sheets.and_then(|sheets| {
        let t0 = rune::time::now();
        let mut spent = [0.0f64; 3];
        let scale = plan.dpi / 72.0;
        let dip = 96.0 / plan.dpi;
        let cancel = CancelToken::new();
        // SAFETY: the job's XPS writer and WIC's PNG encoder, given buffers that outlive each call.
        unsafe {
            let xps: IXpsDocumentPackageTarget = target.GetPackageTarget(&ID_DOCUMENTPACKAGETARGET_MSXPS).map_err(e)?;
            let f = xps.GetXpsOMFactory().map_err(e)?;
            let part = |name: &str| f.CreatePartUri(&HSTRING::from(name)).map_err(e);
            let writer = xps.GetXpsOMPackageWriter(&part("/FixedDocumentSequence.fdseq")?, None).map_err(e)?;
            writer.StartNewDocument(&part("/Documents/1/FixedDocument.fdoc")?, None, None, None, None).map_err(e)?;
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e)?;
            for i in 0..sheets.page_count() {
                let size = sheets.page_size(i).map_err(|e| reader_log::chain(&e))?;
                let (w, h) = ((size.w * scale).round().max(1.0) as u32, (size.h * scale).round().max(1.0) as u32);
                let rows = ((BAND_BYTES / (w as usize * 4)).max(1) as u32).min(h);
                let paper = XPS_SIZE { width: size.w * 96.0 / 72.0, height: size.h * 96.0 / 72.0 };
                let page = f.CreatePage(&paper, &HSTRING::from("und"), &part(&format!("/Documents/1/Pages/{}.fpage", i + 1))?).map_err(e)?;
                let visuals = page.GetVisuals().map_err(e)?;
                let (mut y, mut band) = (0, 0);
                while y < h {
                    let bh = rows.min(h - y);
                    let t = rune::time::now();
                    let mut req = RenderRequest::page(i, scale).region(PixelRect::new(0, y, w, bh));
                    req.threads = threads();
                    let bmp = sheets.render_complete(&req, &cancel).map_err(super::super::print_error)?;
                    spent[0] += t.elapsed().as_secs_f64() * 1000.0;
                    let t = rune::time::now();
                    let png = png(&wic, &bmp.data, bmp.width, bmp.height, plan.grey).map_err(e)?;
                    spent[1] += t.elapsed().as_secs_f64() * 1000.0;
                    band += 1;
                    let image = f.CreateImageResource(&png, XPS_IMAGE_TYPE_PNG, &part(&format!("/Documents/1/Resources/Images/{}-{band}.png", i + 1))?).map_err(e)?;
                    // The PNG has no resolution: 96 dpi, so its box is its pixels.
                    let viewbox = XPS_RECT { x: 0.0, y: 0.0, width: bmp.width as f32, height: bmp.height as f32 };
                    let (top, bottom, right) = (y as f32 * dip, (y + bh) as f32 * dip, w as f32 * dip);
                    let viewport = XPS_RECT { x: 0.0, y: top, width: right, height: bottom - top };
                    let brush = f.CreateImageBrush(&image, &viewbox, &viewport).map_err(e)?;
                    let figure = f.CreateGeometryFigure(&XPS_POINT { x: 0.0, y: top }).map_err(e)?;
                    let corners = [right, top, right, bottom, 0.0, bottom];
                    figure.SetSegments(3, 6, [XPS_SEGMENT_TYPE_LINE; 3].as_ptr(), corners.as_ptr(), [true.into(); 3].as_ptr()).map_err(e)?;
                    figure.SetIsClosed(true).map_err(e)?;
                    figure.SetIsFilled(true).map_err(e)?;
                    let geometry = f.CreateGeometry().map_err(e)?;
                    geometry.GetFigures().map_err(e)?.Append(&figure).map_err(e)?;
                    let path = f.CreatePath().map_err(e)?;
                    path.SetGeometryLocal(&geometry).map_err(e)?;
                    path.SetFillBrushLocal(&brush).map_err(e)?;
                    visuals.Append(&path).map_err(e)?;
                    y += bh;
                }
                let t = rune::time::now();
                writer.AddPage(&page, &paper, None, None, None, None).map_err(e)?;
                spent[2] += t.elapsed().as_secs_f64() * 1000.0;
            }
            writer.Close().map_err(e)?;
        }
        trace(&format!(
            "print job spooled: {} sheets in {:.0} ms (rendering {:.0} ms, PNG {:.0} ms, to the job {:.0} ms)",
            sheets.page_count(),
            t0.elapsed().as_secs_f64() * 1000.0,
            spent[0],
            spent[1],
            spent[2]
        ));
        Ok(())
    });
    // The sheets' file is mapped while it's open: closed first, then removed.
    handoff.done();
    r
}

/// RGBA pixels as a PNG in memory: 24-bit BGR, or 8-bit grey (Rec. 709 luma, as `dib`).
#[allow(unsafe_code)]
fn png(wic: &IWICImagingFactory, rgba: &[u8], w: u32, h: u32, grey: bool) -> windows::core::Result<IStream> {
    let (px, _) = rgba.as_chunks::<4>();
    let (bits, mut format, stride) = if grey {
        (px.iter().map(|p| ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8) as u8).collect::<Vec<_>>(), GUID_WICPixelFormat8bppGray, w)
    } else {
        (px.iter().flat_map(|p| [p[2], p[1], p[0]]).collect(), GUID_WICPixelFormat24bppBGR, w * 3)
    };
    let wanted = format;
    // SAFETY: a memory stream of our own, encoded into from `bits`.
    unsafe {
        let stream = SHCreateMemStream(None).ok_or_else(|| fail("no memory for a PNG"))?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        encoder.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| fail("no PNG frame"))?;
        frame.Initialize(None)?;
        frame.SetSize(w, h)?;
        frame.SetPixelFormat(&mut format)?;
        if format != wanted {
            return Err(fail("WIC's PNG encoder changed the pixel format"));
        }
        frame.WritePixels(h, stride, &bits)?;
        frame.Commit()?;
        encoder.Commit()?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_version_and_print_manager_support_probe() {
        let (major, minor, build) = windows_version().expect("ntdll!RtlGetVersion should succeed on Windows");
        assert!(major >= 10 && build > 0, "unexpected Windows version: {major}.{minor}.{build}");
        assert_eq!(supports_modern_dialog(major, minor, build), major > 10 || build >= 22000);
        // Exercise the WinRT capability probe without assuming a desktop shell is present
        // (headless Server / LTSC runners may return Ok(false) or an activation error).
        let _ = PrintManager::IsSupported();
    }
}
