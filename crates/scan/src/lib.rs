//! Scanners, UI-free and portable: find them, read what they can do and how they are, and scan
//! page by page. Everything a scanner does goes through two traits, [`Backend`] (a way of reaching
//! scanners: eSCL, SANE, ImageCaptureCore, WIA) and [`Device`] (one scanner, opened), so the app,
//! the CLI and the tests drive every backend the same way.
//!
//! Nothing here runs until it's called: no backend loads, listens or starts a thread before
//! [`Scanners::discover`] or [`Scanners::open`].
//!
//! ```text
//! let scanners = Scanners::platform();
//! let found = scanners.discover(Duration::from_secs(3), &Cancel::new(), &mut |d| println!("{}", d.name));
//! let mut device = scanners.open(&found[0].id)?;
//! let settings = Settings { source: Source::Feeder, duplex: true, ..Settings::default() };
//! device.scan(&settings, &Cancel::new(), &mut |event| { /* Event::Page(page) ... */ })?;
//! ```

mod cancel;
pub mod detect;
mod device;
mod error;
pub mod escl;
#[cfg(target_os = "macos")]
pub mod ica;
#[cfg(any(target_os = "macos", test))]
mod ica_session;
pub mod lock;
pub mod same;
mod silhouette;
mod track;
#[cfg(feature = "process")]
pub mod process;
#[cfg(target_os = "linux")]
pub mod sane;

pub use cancel::Cancel;
pub use device::*;
pub use error::{Error, ErrorKind, Result};

use std::sync::Arc;
use std::time::Duration;

/// The backends of a platform, in order of preference, as one set of scanners.
#[derive(Clone)]
pub struct Scanners {
    backends: Vec<Arc<dyn Backend>>,
}

impl Scanners {
    /// This platform's backends. ImageCaptureCore leads on macOS (it reaches AirScan scanners on
    /// the network and over USB, and makers' ICA drivers), with eSCL after it for when ICA can't
    /// be used. eSCL comes first everywhere else; SANE follows on Linux for scanners only their
    /// maker's driver reaches.
    ///
    /// Slots: WIA follows eSCL on Windows.
    // Pushed one by one: which backends there are, and in which order, depends on the platform.
    #[allow(clippy::vec_init_then_push)]
    pub fn platform() -> Self {
        let mut backends: Vec<Arc<dyn Backend>> = Vec::new();
        #[cfg(target_os = "macos")]
        backends.push(Arc::new(ica::Backend::new()));
        backends.push(Arc::new(escl::Backend::new()));
        #[cfg(target_os = "linux")]
        backends.push(Arc::new(sane::Backend::new()));
        Self { backends }
    }

    /// Exactly these backends, in this order of preference.
    pub fn with(backends: Vec<Arc<dyn Backend>>) -> Self {
        Self { backends }
    }

    pub fn backends(&self) -> &[Arc<dyn Backend>] {
        &self.backends
    }

    /// Look for scanners for up to `timeout` (or until `cancel`), every backend at once, calling
    /// `found` for each scanner as it turns up (on this thread). A scanner several backends see
    /// (its eSCL `uuid` the same) is listed once, as the most preferred backend's: reported by
    /// the first to find it, and reported again (the same `uuid`, replacing it) if a backend
    /// preferred over that one finds it later. A backend that fails (no network, its library
    /// missing, ImageCaptureCore without a main run loop) finds nothing; the others go on.
    ///
    /// For discovery that keeps running while a scanner list is open, give a long timeout and
    /// cancel it when the list closes.
    pub fn discover(&self, timeout: Duration, cancel: &Cancel, found: &mut dyn FnMut(&DeviceInfo)) -> Vec<DeviceInfo> {
        let (tx, rx) = std::sync::mpsc::channel::<DeviceInfo>();
        let mut seen: Vec<DeviceInfo> = Vec::new();
        std::thread::scope(|s| {
            for b in &self.backends {
                let (tx, cancel) = (tx.clone(), cancel.clone());
                s.spawn(move || {
                    let _ = b.discover(timeout, &cancel, &mut |d| {
                        let _ = tx.send(d);
                    });
                });
            }
            drop(tx);
            let rank = |id: &DeviceId| self.backends.iter().position(|b| b.name() == id.backend()).unwrap_or(usize::MAX);
            for d in rx {
                let dup = seen.iter().position(|s| s.id == d.id || (d.uuid.is_some() && s.uuid.as_deref().map(normal_uuid) == d.uuid.as_deref().map(normal_uuid)));
                match dup {
                    None => {
                        found(&d);
                        seen.push(d);
                    }
                    Some(i) if rank(&d.id) < rank(&seen[i].id) => {
                        found(&d);
                        seen[i] = d;
                    }
                    Some(_) => {}
                }
            }
        });
        seen
    }

    /// Open the scanner `id` names: one a discovery found, or one remembered from before (an
    /// eSCL scanner by its address needs no discovery). `NotFound` when no backend here has it.
    pub fn open(&self, id: &DeviceId) -> Result<Box<dyn Device>> {
        match self.backends.iter().find(|b| b.name() == id.backend()) {
            Some(b) => b.open(id),
            None => Err(Error::new(ErrorKind::NotFound, format!("no scanner backend here reaches {id}"))),
        }
    }
}

/// Run `f` with this process able to use every backend: on macOS, called on the main thread,
/// `f` runs on a thread of its own while the main thread runs its run loop, which
/// ImageCaptureCore answers on (see `ica`). A program that scans from its main thread, or with no
/// run loop of its own there (a CLI), wraps its work in this; an app's main thread already runs
/// one. Elsewhere, and off the main thread, it just calls `f`.
pub fn main_loop<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    #[cfg(target_os = "macos")]
    return ica::run(f);
    #[cfg(not(target_os = "macos"))]
    f()
}

/// UUIDs compared without case, dashes or a `urn:uuid:` prefix (devices and backends differ).
fn normal_uuid(u: &str) -> String {
    let u = u.trim();
    let u = u.strip_prefix("urn:uuid:").unwrap_or(u);
    u.chars().filter(|c| *c != '-').flat_map(char::to_lowercase).collect()
}
