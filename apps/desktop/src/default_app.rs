//! The default PDF reader: whether this app is it, and making it so. Where the system lets an app
//! set it, it's set (macOS Launch Services, Linux's xdg-mime); Windows lets only the person choose,
//! so its Default apps opens on the app instead. Settings has a row for it, and a toast offers it
//! once, paced as OpenCode's tips are (opencode-rune `features/tips/src/queue.rs`): nothing in the
//! first [`STARTUP_DELAY`] after the window opens, nor before [`FIRST_OFFER_DELAY_MS`] after the app
//! was first seen and [`DOCUMENTS`] documents were opened, and checked only when the person acts (a
//! document opens or is switched to, the window gains focus), never on a timer. Closed or used, it
//! doesn't come back.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use rune::time::Instant;
use std::time::Duration;

use reader_i18n::t;
use rune::{El, Transition, Tx};
use rune_kit::{Kit, Toast};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::brand::NAME;

/// `queue.rs` `STARTUP_DELAY`.
const STARTUP_DELAY: Duration = Duration::from_secs(2 * 60);
/// `queue.rs` `FIRST_TIP_DELAY_MS`.
const FIRST_OFFER_DELAY_MS: i64 = 60 * 60 * 1000;
/// Documents opened before it's offered: the app in real use.
const DOCUMENTS: u32 = 2;
/// The machine's state (`config::state`): the offer's [`History`].
const PREF: &str = "default-pdf-offer";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Status {
    Default,
    Other,
    /// This copy can't be chosen: on Windows it's the portable app, on Linux it has
    /// no desktop entry or there's no xdg-mime.
    Unavailable,
}

/// What the last Set as default came to, under Settings' row (and in the toast while it's up).
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    /// Windows: Default apps is open on the app, for the person to choose it.
    Choose,
    Failed(String),
}

struct Shared {
    status: Option<Status>,
    checking: bool,
    busy: bool,
    note: Option<Note>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared { status: None, checking: false, busy: false, note: None });

/// What Settings' row shows: the status (`None` until first known), a Set as default running, its note.
pub fn state() -> (Option<Status>, bool, Option<Note>) {
    let sh = SHARED.lock().unwrap();
    (sh.status, sh.busy, sh.note.clone())
}

/// A worker changed what's shown (`poll` asks, so the view is built again).
static NEWS: AtomicBool = AtomicBool::new(false);

/// Whether a worker changed what's shown since the last poll.
pub fn news() -> bool {
    NEWS.swap(false, Ordering::Relaxed)
}

fn spawn(f: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new().name("default-app".into()).spawn(move || {
        f();
        NEWS.store(true, Ordering::Relaxed);
        crate::ocr::wake();
    });
    if let Err(e) = spawned {
        tracing::warn!("can't check the default PDF reader: {e}");
    }
}

/// Look again, off the main thread (xdg-mime is a script): the person may have chosen in the
/// system's settings since.
pub fn refresh() {
    if cfg!(feature = "mas") {
        return;
    }
    {
        let mut sh = SHARED.lock().unwrap();
        if sh.checking {
            return;
        }
        sh.checking = true;
    }
    spawn(|| {
        let status = system::status();
        let mut sh = SHARED.lock().unwrap();
        sh.status = Some(status);
        sh.checking = false;
    });
}

/// Settings' Set as default and the toast's: set where the system lets the app, else open the
/// system's settings on it. Either way the offer is answered.
pub fn set(s: &mut App) {
    if cfg!(feature = "mas") {
        return;
    }
    answer(s);
    {
        let mut sh = SHARED.lock().unwrap();
        if sh.busy {
            return;
        }
        sh.busy = true;
        sh.note = None;
    }
    spawn(|| {
        let result = system::set();
        let status = system::status();
        let mut sh = SHARED.lock().unwrap();
        sh.busy = false;
        sh.status = Some(status);
        sh.note = match result {
            Ok(()) => system::CHOOSES.then_some(Note::Choose),
            Err(why) => {
                tracing::warn!("couldn't make this the default PDF reader: {why}");
                Some(Note::Failed(why))
            }
        };
    });
}

/// The toast's pacing, in the app's state.
pub struct Offer {
    window_opened: Instant,
    history: Option<History>,
    /// Documents opened before the first frame, counted once the prefs are read (`settle`).
    early_documents: u32,
    showing: bool,
}

impl Default for Offer {
    fn default() -> Self {
        Offer { window_opened: Instant::now(), history: None, early_documents: 0, showing: false }
    }
}

/// Kept in the machine's state, not the settings: what was offered here.
#[derive(Clone, Default, Serialize, Deserialize)]
struct History {
    /// Epoch milliseconds the app was first seen (`queue.rs` `first_seen`).
    first_seen: i64,
    /// Documents opened, up to [`DOCUMENTS`].
    documents: u32,
    /// Closed, or its button pressed: never again.
    answered: bool,
}

fn now_ms() -> i64 {
    rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn save(h: &History) {
    if let Err(e) = crate::config::state().set(PREF, h) {
        tracing::warn!("couldn't keep the default PDF reader offer's state: {e:?}");
    }
}

/// Read once a launch; the first launch is remembered as soon as it's read (`tips/lib.rs`).
fn history(o: &mut Offer) -> &mut History {
    o.history.get_or_insert_with(|| {
        let mut h: History = crate::config::state().get(PREF).unwrap_or_default();
        if h.first_seen == 0 {
            h.first_seen = now_ms();
            save(&h);
        }
        h
    })
}

fn answer(s: &mut App) {
    s.default_app.showing = false;
    let h = history(&mut s.default_app);
    if !h.answered {
        h.answered = true;
        save(h);
    }
}

/// Nothing here before the window's first frame: reading and writing the prefs at the first
/// poll held the first frame back until the first page's tiles were in it (the window up at
/// ~100 ms rather than ~24 on a UHD 620). The offer can't be due before 2 minutes anyway.
fn ready() -> bool {
    !rune::is_headless() && crate::launch::first_frame()
}

/// After the first frame: the history read (the first launch remembered) and the documents
/// opened before it counted.
pub fn settle(s: &mut App) {
    if !ready() {
        return;
    }
    let o = &mut s.default_app;
    let early = std::mem::take(&mut o.early_documents);
    let h = history(o);
    if early > 0 && h.documents < DOCUMENTS {
        h.documents = (h.documents + early).min(DOCUMENTS);
        save(h);
    }
}

/// A document opened: towards real use, and the person acting.
pub fn opened(s: &mut App) {
    s.default_app.early_documents += 1;
    acted(s);
}

/// The window gained focus: look again (the person may have been in the system's settings).
pub fn focused(s: &mut App) {
    if !ready() {
        return;
    }
    refresh();
    acted(s);
}

/// The person acted: show an offer if one is due (this one first, then the queue's next).
pub fn acted(s: &mut App) {
    own(s);
    crate::offers::acted(s);
}

impl Offer {
    #[cfg(all(feature = "agents", not(feature = "mas")))]
    pub fn showing(&self) -> bool {
        self.showing
    }
}

/// The app in real use: past the first launch's first hour and two minutes into this one, with
/// documents opened.
#[cfg(all(feature = "agents", not(feature = "mas")))]
pub fn in_real_use(s: &mut App) -> bool {
    if !ready() {
        return false;
    }
    settle(s);
    let o = &mut s.default_app;
    let started = o.window_opened.elapsed() >= STARTUP_DELAY;
    let h = history(o);
    started && h.documents >= DOCUMENTS && now_ms() >= h.first_seen + FIRST_OFFER_DELAY_MS
}

/// This offer still to come: not answered, and another app opens PDFs (or it isn't known yet).
#[cfg(all(feature = "agents", not(feature = "mas")))]
pub fn due(s: &mut App) -> bool {
    !history(&mut s.default_app).answered && SHARED.lock().unwrap().status.is_none_or(|st| st == Status::Other)
}

fn own(s: &mut App) {
    if cfg!(feature = "mas") {
        return;
    }
    if !ready() {
        return;
    }
    settle(s);
    let o = &mut s.default_app;
    let h = history(o);
    let due = !h.answered && h.documents >= DOCUMENTS && now_ms() >= h.first_seen + FIRST_OFFER_DELAY_MS;
    if o.showing || !due || o.window_opened.elapsed() < STARTUP_DELAY {
        return;
    }
    // Not looked yet (no focus since the launch): look now, once, rather than miss this moment.
    let known = SHARED.lock().unwrap().status;
    let status = known.unwrap_or_else(|| {
        let status = system::status();
        SHARED.lock().unwrap().status = Some(status);
        status
    });
    // The queue's turn: a day after any other offer showed.
    if status == Status::Other && crate::offers::quiet(s) {
        s.default_app.showing = true;
        crate::offers::shown(s);
    }
}

/// The toast: bottom right as OpenCode's (Sonner's: 32 in from the right, 48 up from the bottom,
/// 320 wide; at 600 or narrower, 16 in from the sides and the bottom). Whole on its first frame,
/// it fades when it goes. It stays until it's closed or its button is pressed.
pub fn toast(s: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    if cfg!(feature = "mas") {
        return None;
    }
    if !s.default_app.showing {
        return None;
    }
    let (status, _, note) = state();
    if status == Some(Status::Default) {
        return None;
    }
    let about = match note {
        Some(Note::Failed(why)) => t::default_app_failed(NAME, why),
        _ => t::default_app_toast_about().to_string(),
    };
    // The kit's toast sets its actions in from the icon's column.
    let toast = Toast::new("default-app-toast", t::default_app_toast(NAME))
        .icon(k, &rune_theme_opencode::icons::FILE_DOCUMENT)
        .description(about)
        .action(k, t::default_app_set(), true, |s: &mut App, _: &mut Tx| set(s))
        .on_close(|s: &mut App| answer(s))
        .build(k)
        .transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}

#[cfg(windows)]
mod system {
    use super::Status;
    use crate::brand::{BUNDLE_ID, NAME};
    use windows_registry::CURRENT_USER;

    /// [`set`] opens Default apps for the person to choose.
    pub const CHOOSES: bool = true;

    pub fn status() -> Status {
        // The portable app is never registered (it writes nothing to the registry): another copy
        // that is would be the one Default apps offers.
        if crate::portable::on() {
            return Status::Unavailable;
        }
        if CURRENT_USER.open(r"Software\RegisteredApplications").and_then(|k| k.get_string(NAME)).is_err() {
            return Status::Unavailable;
        }
        // Windows 11 24H2 keeps the choice in UserChoiceLatest, earlier ones in UserChoice.
        let exts = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.pdf";
        let chosen = [format!(r"{exts}\UserChoiceLatest\ProgId"), format!(r"{exts}\UserChoice")].iter().find_map(|key| CURRENT_USER.open(key).and_then(|k| k.get_string("ProgId")).ok());
        if chosen.is_some_and(|p| p == format!("{BUNDLE_ID}.pdf")) { Status::Default } else { Status::Other }
    }

    /// Windows lets only the person choose: Default apps, on this app.
    #[allow(unsafe_code)]
    pub fn set() -> Result<(), String> {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, w};
        let uri = HSTRING::from(format!("ms-settings:defaultapps?registeredAppUser={NAME}"));
        // SAFETY: COM for this thread, as ShellExecute asks; then a settings URI opened with the
        // shell, the strings outliving the call.
        let opened = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            ShellExecuteW(None, w!("open"), &uri, None, None, SW_SHOWNORMAL)
        };
        // ShellExecute's success is a value over 32.
        if opened.0 as isize > 32 { Ok(()) } else { Err(format!("Default apps didn't open ({})", opened.0 as isize)) }
    }
}

#[cfg(all(target_os = "macos", not(feature = "mas")))]
mod system {
    use super::Status;
    use crate::brand::BUNDLE_ID;
    use objc2_core_foundation::{CFRetained, CFString};
    use std::ptr::NonNull;

    #[allow(unsafe_code)]
    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn LSCopyDefaultRoleHandlerForContentType(content_type: &CFString, role: u32) -> Option<NonNull<CFString>>;
        fn LSSetDefaultRoleHandlerForContentType(content_type: &CFString, role: u32, handler: &CFString) -> i32;
    }

    pub const CHOOSES: bool = false;

    /// `kLSRolesAll`.
    const ROLES_ALL: u32 = 0xFFFF_FFFF;

    fn pdf() -> CFRetained<CFString> {
        CFString::from_str("com.adobe.pdf")
    }

    #[allow(unsafe_code)]
    pub fn status() -> Status {
        // Launch Services knows the app only as a bundle, not a bare binary (in development).
        if !std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/")) {
            return Status::Unavailable;
        }
        // SAFETY: a CFString that lives through the call; the handler is returned retained (Copy).
        let handler = unsafe { LSCopyDefaultRoleHandlerForContentType(&pdf(), ROLES_ALL).map(|p| CFRetained::from_raw(p)) };
        if handler.is_some_and(|h| h.to_string().eq_ignore_ascii_case(BUNDLE_ID)) { Status::Default } else { Status::Other }
    }

    #[allow(unsafe_code)]
    pub fn set() -> Result<(), String> {
        // SAFETY: two CFStrings that live through the call.
        let err = unsafe { LSSetDefaultRoleHandlerForContentType(&pdf(), ROLES_ALL, &CFString::from_str(BUNDLE_ID)) };
        if err == 0 { Ok(()) } else { Err(format!("Launch Services refused ({err})")) }
    }
}

/// App Sandbox forbids changing the default PDF reader (Launch Services returns -54), so there
/// is nothing to look up or set. Settings hides the row and the offer never shows.
#[cfg(all(target_os = "macos", feature = "mas"))]
mod system {
    use super::Status;

    pub const CHOOSES: bool = false;

    pub fn status() -> Status {
        Status::Unavailable
    }

    pub fn set() -> Result<(), String> {
        Err("unavailable".to_string())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod system {
    use super::Status;
    use std::path::PathBuf;

    pub const CHOOSES: bool = false;
    use std::process::{Command, Stdio};

    fn entry() -> String {
        format!("{}.desktop", crate::brand::app_id())
    }

    /// The desktop entry is installed where desktops look (the XDG data folders).
    fn installed() -> bool {
        let home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let dirs = std::env::var("XDG_DATA_DIRS").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        home.into_iter().chain(dirs.split(':').map(PathBuf::from)).any(|d| d.join("applications").join(entry()).is_file())
    }

    pub fn status() -> Status {
        if !installed() {
            return Status::Unavailable;
        }
        match Command::new("xdg-mime").args(["query", "default", "application/pdf"]).stderr(Stdio::null()).output() {
            Ok(o) if o.status.success() => if String::from_utf8_lossy(&o.stdout).trim() == entry() { Status::Default } else { Status::Other },
            _ => Status::Unavailable,
        }
    }

    pub fn set() -> Result<(), String> {
        let out = Command::new("xdg-mime").args(["default", &entry(), "application/pdf"]).stdin(Stdio::null()).output().map_err(|e| format!("xdg-mime: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if why.is_empty() { format!("xdg-mime {}", out.status) } else { why })
    }
}
