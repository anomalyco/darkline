//! The in-app updater, a client of Anomaly's release service (https://anoma.ly/release), ported
//! from Hex's (`anomalyco/hex` `src/updater.rs`, `docs/plans/release-service.md`). One worker polls
//! the channel's manifest (`<app>/desktop/<channel>.json`) 10 seconds after the first page is up,
//! then hourly (the dev channel every 10 minutes) or on Check for updates, and decides with the
//! protocol's client rules (`protocol.rs`). For an install that can replace itself it downloads the
//! target (at once, or when the person picks Update now with automatic downloads off), checks its
//! size and SHA-256 against the manifest and its signature (macOS: Anomaly's notarized Developer
//! ID; Linux: the release key's signature over the release's SHA256SUMS), and stages it. It
//! installs when the person says (Install updates: when they quit or restart, when asked, or right
//! away when nothing's unsaved), and never over unsaved work: the quit asks first. Checks go on while an update waits, so a newer release
//! replaces it, and Restart to update checks once more before the app quits into it. Versions are
//! display text and never compared: whenever the channel's current release isn't this version,
//! the app takes it, and another channel only once the person confirms the switch.
//!
//! Where Hex differs, this app doesn't need it yet: no package managers (it ships through none), no
//! beta channel, no old clients to migrate, no dev notes (the release notes are in a private
//! repository). Windows builds aren't signed yet, so Windows never applies an update: it links to
//! the installer (`windows.rs`). Source builds (no `READER_VERSION` stamp), `READER_DISABLE_UPDATES=1`
//! and installs whose administrator set `DisableUpdates` never check.

mod protocol;
mod transport;
#[cfg_attr(target_os = "macos", path = "macos.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(all(unix, not(target_os = "macos")), path = "linux.rs")]
mod platform;
pub mod view;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use protocol::Decision;

const ARTIFACT: &str = "desktop";
const ORIGIN: &str = "https://anoma.ly/release";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// build.rs: set when the Release workflow stamped this build's version (`READER_VERSION`). A
/// build from a checkout has none, and never checks.
const RELEASE_BUILD: bool = option_env!("READER_RELEASE_BUILD").is_some();
/// Whether this build ever checks, for the menus: a release build.
pub const BUILT: bool = RELEASE_BUILD;
const STARTUP_DELAY: Duration = Duration::from_secs(10);
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Dev builds land on every push to dev, so the dev channel checks often.
const DEV_CHECK_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Failed checks back off, but never past hourly: the service counts a running install from at
/// least one check an hour.
const MAX_BACKOFF: Duration = CHECK_INTERVAL;
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
/// Restart to update's final check: an unreachable service mustn't hold the restart for long.
const RESTART_MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How long quitting waits for the worker to stop a download.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// The setting naming the channel to follow (`stable` or `dev`); unset, the build's own.
pub const CHANNEL_SETTING: &str = "updates.channel";
pub const CHANNELS: [&str; 2] = ["stable", "dev"];
/// Whether a new release downloads by itself (on unless set off).
pub const DOWNLOAD_SETTING: &str = "updates.download";
/// When a staged update installs: §quit§ (the default), §ask§ or §now§ (§Install§).
pub const INSTALL_SETTING: &str = "updates.install";

/// When a staged update installs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Install {
    /// At any quit, or Restart to update.
    Quit,
    /// Only when the person says: Update now or Restart to update. A quit leaves it staged.
    Ask,
    /// As soon as it's staged and no document has unsaved changes (the app restarts into it).
    Now,
}

impl Install {
    pub const ALL: [Install; 3] = [Install::Quit, Install::Ask, Install::Now];

    pub fn id(self) -> &'static str {
        match self {
            Install::Quit => "quit",
            Install::Ask => "ask",
            Install::Now => "now",
        }
    }

    pub fn setting() -> Install {
        let id = crate::config::string(INSTALL_SETTING);
        Install::ALL.into_iter().find(|i| Some(i.id()) == id.as_deref()).unwrap_or(Install::Quit)
    }
}

/// Whether a new release downloads by itself.
pub fn auto_download() -> bool {
    crate::config::switch(DOWNLOAD_SETTING).unwrap_or(true)
}

/// The service's name for the app, as the Release workflow publishes it (`release-service.sh`).
fn app() -> String {
    crate::brand::NAME.to_lowercase()
}

/// Why this copy never checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Off {
    /// Built from a checkout, or a test build.
    Source,
    /// `READER_DISABLE_UPDATES=1` for this launch (benchmarks, test runs).
    Disabled,
    /// An administrator turned updates off (`DisableUpdates`).
    Managed,
}

/// Why this install can't replace itself, so an update links to its download instead. Each
/// platform names its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Why {
    /// Windows builds aren't signed yet: the app won't run an unsigned update.
    Unsigned,
    /// macOS: the app is somewhere it can't replace itself (read-only, or translocated).
    ReadOnly,
    /// Linux: not installed by the installer (no receipt), or by a package.
    NotInstalled,
}

/// How this install receives updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    /// The app downloads, checks and stages updates itself (not yet on Windows).
    #[cfg_attr(windows, allow(dead_code))]
    Direct,
    /// An update links to its download, and why.
    DownloadOnly(Why),
}

/// What the window shows of the updater.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Off(Off),
    Checking,
    /// Nothing to do: `checked` once a check finished this launch.
    Current { checked: bool },
    Failed(String),
    /// A release this install can apply, not downloaded (automatic downloads are off).
    Available { version: String },
    Downloading { version: String, percent: Option<u32> },
    Ready { version: String },
    /// A release this install can't apply itself: Download update.
    Download { version: String, why: Why },
    /// The channel setting names another channel, whose release waits for the person to confirm.
    Switch { channel: String, version: String },
}

#[derive(Clone, Debug)]
enum Phase {
    Off(Off),
    Idle,
    /// Checking the channel's manifest. `confirmed` holds the SHA-256 of a release the person just
    /// asked for (another channel's, or one not downloaded yet), for this one check.
    Checking { confirmed: Option<String> },
    Available(Available),
    Downloading { version: String },
    /// `Core::staged` waits for a restart.
    Staged,
    /// Installed at quit; terminal, so no later check can undo it.
    Applied,
    Error(String),
}

#[derive(Clone, Debug)]
enum Available {
    /// Not downloaded until the person picks Update now.
    Update { version: String, sha256: String },
    Download { version: String, url: String, why: Why },
    Switch { channel: String, version: String, sha256: String },
}

/// A staged update and the SHA-256 of the target it came from, which tells a later check whether
/// the channel still offers that release.
#[derive(Clone, Debug)]
struct StagedUpdate {
    staged: platform::Staged,
    sha256: String,
    version: String,
}

/// What Update now does at this stage.
#[derive(Debug, PartialEq, Eq)]
pub enum UpdateNow {
    /// It downloads (or is downloading), then installs: `take_install` says when.
    Wait,
    /// It's staged: restart into it (the quit asks about unsaved changes first).
    Restart,
    /// This install can't update itself: open its download.
    Open(String),
    Nothing,
}

#[derive(Debug, Default)]
enum Restart {
    #[default]
    Idle,
    /// Restart to update was pressed: the worker checks once more, then says the app may quit.
    Requested,
    Done(Result<(), String>),
}

/// All mutable updater state under one lock, so phase changes, staging, switch confirmation and
/// restarts are atomic (Hex's `Core`).
struct Core {
    phase: Phase,
    staged: Option<StagedUpdate>,
    /// The channel the latest check looked at.
    last_channel: Option<String>,
    checked: bool,
    restart: Restart,
    /// Update now was picked before the update was staged: install it once it is.
    install_requested: bool,
    /// Check for updates, a switch confirmed, or a check asked for mid-download; cleared when the
    /// worker wakes.
    check_requested: bool,
    stop: bool,
}

impl Core {
    fn restarting(&self) -> bool {
        matches!(self.restart, Restart::Requested)
    }

    fn status(&self, progress: (u64, u64)) -> Status {
        let ready = || Status::Ready { version: self.staged.as_ref().map(|s| s.version.clone()).unwrap_or_default() };
        match &self.phase {
            Phase::Off(off) => Status::Off(*off),
            Phase::Applied | Phase::Staged => ready(),
            // A staged update stays offered while a check or download looks for a newer one, and
            // through Restart to update's final check (the window shows it restarting).
            Phase::Checking { .. } | Phase::Downloading { .. } if self.staged.is_some() => ready(),
            Phase::Checking { .. } => Status::Checking,
            Phase::Idle => Status::Current { checked: self.checked },
            Phase::Error(why) => Status::Failed(why.clone()),
            Phase::Downloading { version } => {
                let (done, total) = progress;
                Status::Downloading { version: version.clone(), percent: (total > 0).then(|| (done * 100 / total).min(99) as u32) }
            }
            Phase::Available(Available::Update { version, .. }) => Status::Available { version: version.clone() },
            Phase::Available(Available::Download { version, why, .. }) => Status::Download { version: version.clone(), why: *why },
            Phase::Available(Available::Switch { channel, version, .. }) => Status::Switch { channel: channel.clone(), version: version.clone() },
        }
    }

    /// Asks for a check now. Mid-download it's queued without leaving `Downloading`.
    fn request_check(&mut self) -> bool {
        match &self.phase {
            Phase::Off(_) | Phase::Applied => return false,
            Phase::Staged | Phase::Downloading { .. } | Phase::Checking { .. } => {}
            Phase::Idle | Phase::Error(_) | Phase::Available(_) => self.phase = Phase::Checking { confirmed: None },
        }
        self.check_requested = true;
        true
    }

    fn confirm_switch(&mut self) -> bool {
        let Phase::Available(Available::Switch { sha256, .. }) = &self.phase else { return false };
        self.phase = Phase::Checking { confirmed: Some(sha256.clone()) };
        self.check_requested = true;
        true
    }

    /// Update now: what it does at this stage.
    fn update_now(&mut self) -> UpdateNow {
        if self.staged.is_some() && !matches!(self.phase, Phase::Available(_)) {
            return UpdateNow::Restart;
        }
        match &self.phase {
            Phase::Available(Available::Update { sha256, .. } | Available::Switch { sha256, .. }) => {
                self.phase = Phase::Checking { confirmed: Some(sha256.clone()) };
                self.install_requested = true;
                self.check_requested = true;
                UpdateNow::Wait
            }
            Phase::Downloading { .. } | Phase::Checking { .. } => {
                self.install_requested = true;
                UpdateNow::Wait
            }
            Phase::Available(Available::Download { url, .. }) => UpdateNow::Open(url.clone()),
            Phase::Off(_) | Phase::Idle | Phase::Error(_) | Phase::Staged | Phase::Applied => UpdateNow::Nothing,
        }
    }

    fn request_restart(&mut self) -> bool {
        if self.restarting() || matches!(self.phase, Phase::Applied) {
            return false;
        }
        let ready = matches!(self.phase, Phase::Staged) || (self.staged.is_some() && matches!(self.phase, Phase::Checking { .. } | Phase::Downloading { .. }));
        if !ready {
            return false;
        }
        self.restart = Restart::Requested;
        self.install_requested = false;
        if matches!(self.phase, Phase::Staged) {
            self.phase = Phase::Checking { confirmed: None };
        }
        self.check_requested = true;
        true
    }

    fn begin_check(&mut self) -> (bool, Option<StagedUpdate>, Option<String>) {
        let confirmed = match &mut self.phase {
            Phase::Checking { confirmed } => confirmed.take(),
            Phase::Off(_) | Phase::Applied => None,
            _ => {
                self.phase = Phase::Checking { confirmed: None };
                None
            }
        };
        (self.restarting(), self.staged.clone(), confirmed)
    }

    /// Adopts a newly staged release unless a quit already installed another.
    fn adopt(&mut self, update: StagedUpdate) -> bool {
        if matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            return false;
        }
        self.staged = Some(update);
        true
    }

    fn finish_check(&mut self, next: Phase) {
        self.checked = true;
        // Restart to update was pressed during this check: the next check, which starts at once,
        // is its final one.
        if self.restarting() || matches!(self.phase, Phase::Applied | Phase::Off(_)) {
            return;
        }
        self.phase = next;
    }

    /// Restart to update's final check ran, whatever it found: the app may quit into the newest
    /// staged update (`on_quit` installs it).
    fn finish_restart(&mut self, next: Phase) {
        self.checked = true;
        self.restart = Restart::Done(if self.staged.is_some() { Ok(()) } else { Err("no update is ready".into()) });
        if !matches!(self.phase, Phase::Applied) {
            self.phase = if self.staged.is_some() { Phase::Staged } else { next };
        }
    }
}

struct Shared {
    core: Mutex<Core>,
    signal: Condvar,
    /// Set when quitting, so a download stops at once.
    canceled: AtomicBool,
    /// The running download's bytes so far and its size.
    progress: (AtomicU64, AtomicU64),
    method: Method,
    worker_done: Mutex<bool>,
    worker_done_signal: Condvar,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

fn shared() -> &'static Arc<Shared> {
    SHARED.get_or_init(|| {
        let off = if !RELEASE_BUILD {
            Some(Off::Source)
        } else if std::env::var_os(crate::brand::env_var("DISABLE_UPDATES")).is_some_and(|v| v == "1") {
            Some(Off::Disabled)
        } else if platform::updates_disabled_by_policy() {
            Some(Off::Managed)
        } else {
            None
        };
        let method = if off.is_some() { Method::DownloadOnly(Why::NotInstalled) } else { platform::method() };
        tracing::info!(?off, ?method, version = VERSION, "updates");
        Arc::new(Shared {
            core: Mutex::new(Core { phase: off.map_or(Phase::Idle, Phase::Off), staged: None, last_channel: None, checked: false, restart: Restart::Idle, install_requested: false, check_requested: false, stop: false }),
            signal: Condvar::new(),
            canceled: AtomicBool::new(false),
            progress: (AtomicU64::new(0), AtomicU64::new(0)),
            method,
            worker_done: Mutex::new(true),
            worker_done_signal: Condvar::new(),
        })
    })
}

static WAKER: Mutex<Option<rune::Waker>> = Mutex::new(None);
/// The status changed on the worker (`news` tells the window to build again).
static NEWS: AtomicBool = AtomicBool::new(false);

pub fn set_waker(w: rune::Waker) {
    *lock(&WAKER) = Some(w);
}

fn tell() {
    NEWS.store(true, Ordering::Release);
    if let Some(w) = lock(&WAKER).as_ref() {
        w();
    }
}

/// Whether the status changed since the last poll.
pub fn news() -> bool {
    NEWS.swap(false, Ordering::AcqRel)
}

/// Starts the worker, once: after the first page is up (DESIGN.md: slow work starts after the
/// first frame), and it waits 10 seconds more before it looks.
pub fn start() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    let shared = shared().clone();
    if matches!(lock(&shared.core).phase, Phase::Off(_)) || STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    *lock(&shared.worker_done) = false;
    let worker = shared.clone();
    let spawned = std::thread::Builder::new().name("updater".into()).spawn(move || {
        platform::finish_on_launch();
        run(&worker);
        *lock(&worker.worker_done) = true;
        worker.worker_done_signal.notify_all();
    });
    if let Err(e) = spawned {
        tracing::error!("can't start the updater: {e}");
        *lock(&shared.worker_done) = true;
        lock(&shared.core).phase = Phase::Error(e.to_string());
    }
}

pub fn status() -> Status {
    status_of(shared())
}

fn status_of(s: &Shared) -> Status {
    let progress = (s.progress.0.load(Ordering::Relaxed), s.progress.1.load(Ordering::Relaxed));
    lock(&s.core).status(progress)
}

/// The status, once something asked for it (§status§ looks at the install first).
pub fn peek() -> Option<Status> {
    SHARED.get().map(|s| status_of(s))
}

/// Whether Restart to update is under way (its final check, then the quit).
pub fn restarting() -> bool {
    lock(&shared().core).restarting()
}

/// Whether this copy checks (not built from source, nor turned off).
pub fn checks() -> bool {
    !matches!(status(), Status::Off(_))
}

fn wake_if(asked: bool) {
    if asked {
        shared().signal.notify_all();
        tell();
    }
}

/// Checks now instead of at the next interval.
pub fn check_now() {
    wake_if(lock(&shared().core).request_check());
}

/// The person agreed to switch to the other channel's release: download and stage it now.
pub fn confirm_switch() {
    wake_if(lock(&shared().core).confirm_switch());
}

/// Update now: downloads and checks the update if it isn't yet, then `take_install` says to
/// restart into it.
pub fn update_now() -> UpdateNow {
    let now = lock(&shared().core).update_now();
    wake_if(now == UpdateNow::Wait);
    now
}

/// Update now was picked and the update is now staged: once, true.
pub fn take_install() -> bool {
    let mut core = lock(&shared().core);
    let ready = core.install_requested && core.staged.is_some() && matches!(core.phase, Phase::Staged);
    if ready {
        core.install_requested = false;
    }
    ready
}

/// Whether this install replaces itself (the download and install settings apply).
pub fn updates_itself() -> bool {
    !checks_off() && shared().method == Method::Direct
}

fn checks_off() -> bool {
    matches!(lock(&shared().core).phase, Phase::Off(_))
}

/// The channel setting changed: look at once.
pub fn channel_changed() {
    check_now();
}

/// Restart to update: the worker checks the channel once more, so a release published since this
/// one was staged replaces it, then `take_restart` says the app may quit into it.
pub fn restart() {
    wake_if(lock(&shared().core).request_restart());
}

/// Restart to update's outcome, once: `Ok` when the app should quit now, into the update.
pub fn take_restart() -> Option<Result<(), String>> {
    let mut core = lock(&shared().core);
    if !matches!(core.restart, Restart::Done(_)) {
        return None;
    }
    match std::mem::take(&mut core.restart) {
        Restart::Done(r) => Some(r),
        _ => None,
    }
}

/// The app is quitting: stop the worker, and install what's staged (unless Install updates is
/// Ask me), opening it once this process has gone when `relaunch` (Restart to update).
pub fn on_quit(relaunch: bool) {
    let install = relaunch || Install::setting() != Install::Ask;
    let s = shared();
    s.canceled.store(true, Ordering::Release);
    lock(&s.core).stop = true;
    s.signal.notify_all();
    {
        let done = lock(&s.worker_done);
        let _ = s.worker_done_signal.wait_timeout_while(done, STOP_WAIT, |d| !*d);
    }
    let mut core = lock(&s.core);
    if matches!(core.phase, Phase::Applied | Phase::Off(_)) {
        return;
    }
    if let Some(update) = &core.staged {
        if !install {
            tracing::info!(version = update.version, "the staged update waits: Install updates is Ask me");
            return;
        }
        match platform::install(&update.staged, relaunch) {
            Ok(()) => tracing::info!(version = update.version, relaunch, "installed the update at quit"),
            Err(e) => tracing::warn!("can't install the update at quit: {e}"),
        }
        core.phase = Phase::Applied;
    }
}

/// Waits `delay` or until woken; true when the worker should stop.
fn wait(shared: &Shared, delay: Duration) -> bool {
    let mut core = lock(&shared.core);
    let deadline = std::time::Instant::now() + delay;
    while !core.check_requested && !core.stop {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        core = shared.signal.wait_timeout(core, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
    core.check_requested = false;
    core.stop
}

fn check_interval(channel: &str) -> Duration {
    if channel == "dev" { DEV_CHECK_INTERVAL } else { CHECK_INTERVAL }
}

fn run(shared: &Shared) {
    let mut cache = transport::ManifestCache::default();
    let mut failures = 0;
    if wait(shared, STARTUP_DELAY) {
        return;
    }
    loop {
        let (restarting, staged, confirmed) = lock(&shared.core).begin_check();
        tell();
        let result = check(shared, &mut cache, staged.as_ref(), restarting, confirmed.as_deref());
        let delay = {
            let mut core = lock(&shared.core);
            let interval = core.last_channel.as_deref().map_or(CHECK_INTERVAL, check_interval);
            let (next, delay) = match result {
                Ok(next) => {
                    failures = 0;
                    (next, interval)
                }
                Err(why) => {
                    tracing::warn!("update check failed: {why}");
                    failures = (failures + 1).min(8);
                    let next = if core.staged.is_some() { Phase::Staged } else { Phase::Error(why) };
                    (next, (interval * 2u32.pow(failures)).min(MAX_BACKOFF))
                }
            };
            if restarting { core.finish_restart(next) } else { core.finish_check(next) }
            delay
        };
        tell();
        if wait(shared, delay) {
            return;
        }
    }
}

/// The channel this build belongs to: dev for a dev build (`0.0.0-dev-<run>`, as the Release
/// workflow numbers them), else stable. Hex reads a stamp first; the version says it here.
fn home_channel() -> &'static str {
    if VERSION.starts_with("0.0.0-dev-") { "dev" } else { "stable" }
}

/// The channel to check: the setting, else the build's own. Another than the build's makes the
/// decision a switch, which waits for the person.
pub fn channel() -> String {
    crate::config::string(CHANNEL_SETTING).filter(|c| CHANNELS.contains(&c.as_str())).unwrap_or_else(|| home_channel().to_owned())
}

/// `READER_RELEASE_BASE_URL` (HTTPS only) points a build at another service origin, for tests
/// against a fixture service.
fn manifest_url(artifact: &str, channel: &str) -> String {
    let origin = std::env::var(crate::brand::env_var("RELEASE_BASE_URL")).ok().filter(|o| o.starts_with("https://"));
    format!("{}/{}/{artifact}/{channel}.json", origin.as_deref().unwrap_or(ORIGIN).trim_end_matches('/'), app())
}

/// What the platform's checks need to fetch more of the release (Linux: its signed checksums).
pub(crate) struct Fetch<'a> {
    pub user_agent: &'a str,
    pub dir: &'a Path,
    pub channel: &'a str,
    pub canceled: &'a AtomicBool,
}

impl Fetch<'_> {
    /// The current manifest of another of the app's artifacts on this channel.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    pub fn manifest(&self, artifact: &str) -> Result<(String, protocol::Manifest), String> {
        let url = manifest_url(artifact, self.channel);
        let text = transport::ManifestCache::default().fetch(&url, self.user_agent, self.dir, MANIFEST_TIMEOUT)?;
        let manifest = protocol::parse_manifest(&text).ok_or_else(|| format!("the {artifact} manifest was rejected: malformed"))?;
        Ok((url, manifest))
    }

    /// A target of `manifest` (at `url`), checked against its size and SHA-256.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    pub fn file(&self, url: &str, target: &protocol::Target) -> Result<PathBuf, String> {
        let at = protocol::resolve_url(url, &target.url).ok_or_else(|| format!("the URL {} is not usable", target.url))?;
        transport::download(&at, self.user_agent, target, self.dir, &|_| {}, self.canceled)
    }
}

fn check(shared: &Shared, cache: &mut transport::ManifestCache, staged: Option<&StagedUpdate>, restarting: bool, confirmed_switch: Option<&str>) -> Result<Phase, String> {
    let updates = updates_dir()?;
    // Read at each check, so a change in Settings or the file applies at the next.
    let home = home_channel();
    let channel = channel();
    let user_agent = transport::user_agent(&app(), home, VERSION);
    lock(&shared.core).last_channel = Some(channel.clone());
    let url = manifest_url(ARTIFACT, &channel);
    let timeout = if restarting { RESTART_MANIFEST_TIMEOUT } else { MANIFEST_TIMEOUT };
    let manifest = cache.fetch(&url, &user_agent, &updates, timeout).map_err(|e| if e == transport::NOT_FOUND { format!("there's no {channel} release yet") } else { e })?;
    let install = protocol::Install {
        version: VERSION.into(),
        target: platform::TARGET.into(),
        // An install that can't replace itself is still the direct distribution: its update is
        // the platform's download (Hex's DownloadOnly).
        distribution: "direct".into(),
        rollout_bucket: rollout_bucket()?,
        // The targets are archives (a zipped bundle, a tarball), which the running build can't
        // reproduce, so it's identified by its exact version.
        sha256: None,
        channel: Some(home.into()),
    };
    let decision = protocol::decide(&app(), ARTIFACT, &channel, &manifest, &install);
    tracing::info!(?decision, "update decision");
    let download_only = match shared.method {
        Method::DownloadOnly(why) => Some(why),
        Method::Direct => None,
    };
    match decision {
        Decision::Reject { reason } => Err(format!("the update manifest was rejected: {reason}")),
        Decision::None { .. } | Decision::Install { .. } if staged.is_some_and(|s| !replaces_staged(&decision, &s.sha256)) => Ok(Phase::Staged),
        Decision::None { .. } => {
            transport::prune(&updates, None);
            Ok(Phase::Idle)
        }
        // Only for another distribution than direct, which this app never names.
        Decision::Notify { version, .. } => Ok(Phase::Available(Available::Download { version, url: crate::brand::WEBSITE.into(), why: download_only.unwrap_or(Why::NotInstalled) })),
        Decision::Install { reason: protocol::Reason::Switch, version, target } if download_only.is_none() && confirmed_switch != Some(target.sha256.as_str()) => {
            Ok(Phase::Available(Available::Switch { channel, version, sha256: target.sha256 }))
        }
        // Automatic downloads off: offered until the person picks Update now (Restart to update's
        // final check takes it, since they asked to update).
        Decision::Install { version, target, .. } if download_only.is_none() && !auto_download() && !restarting && confirmed_switch != Some(target.sha256.as_str()) => {
            Ok(Phase::Available(Available::Update { version, sha256: target.sha256 }))
        }
        Decision::Install { version, target, .. } => {
            if let Some(why) = download_only {
                let link = platform::download_target().and_then(|name| protocol::parse_manifest(&manifest)?.release.target(name).and_then(|t| protocol::resolve_url(&url, &t.url)));
                let link = link.unwrap_or_else(|| crate::brand::WEBSITE.into());
                tracing::info!(?why, %link, "this install can't update itself: Update now opens the download");
                return Ok(Phase::Available(Available::Download { version, url: link, why }));
            }
            let at = protocol::resolve_url(&url, &target.url).ok_or_else(|| format!("the update URL {} is not usable", target.url))?;
            {
                let mut core = lock(&shared.core);
                if !matches!(core.phase, Phase::Applied | Phase::Off(_)) {
                    core.phase = Phase::Downloading { version: version.clone() };
                }
            }
            shared.progress.0.store(0, Ordering::Relaxed);
            shared.progress.1.store(target.size, Ordering::Relaxed);
            tell();
            transport::prune(&updates, Some(&target.sha256));
            let fetch = Fetch { user_agent: &user_agent, dir: &updates, channel: &channel, canceled: &shared.canceled };
            platform::check_signed(&fetch, &at, &target, &version)?;
            let shown = AtomicU64::new(u64::MAX);
            let progress = |done: u64| {
                shared.progress.0.store(done, Ordering::Relaxed);
                // The window builds again only when the percentage changes.
                let percent = done * 100 / target.size.max(1);
                if shown.swap(percent, Ordering::Relaxed) != percent {
                    tell();
                }
            };
            let file = transport::download(&at, &user_agent, &target, &updates, &progress, &shared.canceled)?;
            let staged = platform::stage(&file, &version).map_err(|e| format!("can't stage {} {version}: {e}", crate::brand::NAME))?;
            let kept = staged.clone();
            if !lock(&shared.core).adopt(StagedUpdate { staged, sha256: target.sha256, version }) {
                platform::discard(&kept);
                return Ok(Phase::Applied);
            }
            platform::remove_superseded(&kept);
            Ok(Phase::Staged)
        }
    }
}

/// Whether `decision` replaces the staged update: only a different release this install takes by
/// itself does. A rollout that hasn't reached it, an unconfirmed switch or the same release keeps it.
fn replaces_staged(decision: &Decision, staged_sha256: &str) -> bool {
    matches!(decision, Decision::Install { reason: protocol::Reason::Update | protocol::Reason::Required, target, .. } if target.sha256 != staged_sha256)
}

fn updates_dir() -> Result<PathBuf, String> {
    let dirs = crate::app::app_dirs().ok_or("there's no folder for downloads")?;
    let updates = dirs.cache().join("updates");
    std::fs::create_dir_all(&updates).map_err(|e| format!("can't make {}: {e}", updates.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&updates, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    Ok(updates)
}

/// This install's rollout bucket, 0–99: drawn once and kept with the machine's state. It never
/// leaves the device. The standard library's hasher keys come from the OS's random source.
fn rollout_bucket() -> Result<u64, String> {
    use std::hash::{BuildHasher, Hasher};
    let dirs = crate::app::app_dirs().ok_or("there's no folder for the app's state")?;
    let path = dirs.state().join("update-bucket");
    if let Some(n) = std::fs::read_to_string(&path).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
        return Ok(u64::from(n) % 100);
    }
    let n = std::collections::hash_map::RandomState::new().build_hasher().finish() as u32;
    std::fs::create_dir_all(dirs.state()).map_err(|e| e.to_string())?;
    let partial = path.with_extension("partial");
    std::fs::write(&partial, format!("{n}\n")).and_then(|()| std::fs::rename(&partial, &path)).map_err(|e| e.to_string())?;
    Ok(u64::from(n) % 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(channel: &str, version: &str, sha: char) -> String {
        let sha = sha.to_string().repeat(64);
        serde_json::json!({
            "schema": 1, "app": app(), "artifact": "desktop", "channel": channel, "sequence": 1,
            "published_at": "2026-12-04T00:00:00Z",
            "release": {
                "version": version, "rollout_percent": 100, "distributions": [{ "kind": "direct" }],
                "targets": { "linux-x64": { "url": format!("/release/{}/files/{sha}/app.tar.gz", app()), "sha256": sha, "size": 1 } }
            }
        })
        .to_string()
    }

    fn install(version: &str, channel: &str) -> protocol::Install {
        protocol::Install { version: version.into(), target: "linux-x64".into(), distribution: "direct".into(), rollout_bucket: 50, sha256: None, channel: Some(channel.into()) }
    }

    /// The decisions this app acts on: the channel's release when it isn't this version; another
    /// channel's only as a switch the person confirms; a staged update replaced only by a
    /// different release this install takes by itself.
    #[test]
    fn decisions_and_what_replaces_a_staged_update() {
        let dev = manifest("dev", "0.0.0-dev-45", 'b');
        let update = protocol::decide(&app(), "desktop", "dev", &dev, &install("0.0.0-dev-44", "dev"));
        assert!(matches!(&update, Decision::Install { reason: protocol::Reason::Update, version, .. } if version == "0.0.0-dev-45"));
        assert!(matches!(protocol::decide(&app(), "desktop", "dev", &dev, &install("0.0.0-dev-45", "dev")), Decision::None { reason: "up_to_date" }));
        let stable = manifest("stable", "0.2.0", 'c');
        let switch = protocol::decide(&app(), "desktop", "stable", &stable, &install("0.0.0-dev-45", "dev"));
        assert!(matches!(switch, Decision::Install { reason: protocol::Reason::Switch, .. }));
        assert!(matches!(protocol::decide(&app(), "desktop", "stable", &dev, &install("0.0.0-dev-44", "dev")), Decision::Reject { reason: "wrong_channel" }));
        assert!(matches!(protocol::decide("hex", "desktop", "dev", &dev, &install("0.0.0-dev-44", "dev")), Decision::Reject { reason: "wrong_app" }));

        assert!(replaces_staged(&update, &"a".repeat(64)));
        assert!(!replaces_staged(&update, &"b".repeat(64)));
        assert!(!replaces_staged(&switch, &"a".repeat(64)));
        assert!(!replaces_staged(&Decision::None { reason: "up_to_date" }, &"a".repeat(64)));
    }

    fn core(phase: Phase) -> Core {
        Core { phase, staged: None, last_channel: None, checked: false, restart: Restart::Idle, install_requested: false, check_requested: false, stop: false }
    }

    /// A switch, or an update with automatic downloads off, downloads nothing until it's
    /// confirmed, and then only the release confirmed; Restart to update needs a staged update and
    /// checks once more first.
    #[test]
    fn switches_wait_for_the_person_and_restarts_check_first() {
        let mut c = core(Phase::Idle);
        assert!(!c.confirm_switch());
        c.phase = Phase::Available(Available::Switch { channel: "stable".into(), version: "0.2.0".into(), sha256: "c".repeat(64) });
        assert!(c.confirm_switch());
        assert!(matches!(c.begin_check(), (false, None, Some(sha)) if sha == "c".repeat(64)));
        // The confirmation is for that one check.
        assert!(matches!(c.begin_check(), (false, None, None)));
        // Update now on an update not downloaded: that release, then install once staged.
        c.phase = Phase::Available(Available::Update { version: "0.0.0-dev-45".into(), sha256: "b".repeat(64) });
        assert_eq!(c.update_now(), UpdateNow::Wait);
        assert!(c.install_requested && matches!(c.begin_check(), (false, None, Some(sha)) if sha == "b".repeat(64)));

        let mut c = core(Phase::Idle);
        assert!(!c.request_restart());
        c.staged = Some(StagedUpdate { staged: platform::Staged::dummy(), sha256: "b".repeat(64), version: "0.0.0-dev-45".into() });
        c.phase = Phase::Staged;
        assert!(c.request_restart() && c.check_requested && c.restarting());
        assert!(matches!(c.status((0, 0)), Status::Ready { .. }));
        c.finish_restart(Phase::Idle);
        assert!(matches!(c.restart, Restart::Done(Ok(()))) && matches!(c.phase, Phase::Staged));
        // Installed at quit: nothing staged later replaces it.
        c.phase = Phase::Applied;
        assert!(!c.adopt(StagedUpdate { staged: platform::Staged::dummy(), sha256: "d".repeat(64), version: "0.0.0-dev-46".into() }));
    }
}
