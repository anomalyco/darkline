//! Follow the path because typesetters can truncate a file in place or rename over it.
//! One worker samples just the open files. It never scans their folders (which can be huge on
//! a network volume) or wakes the window while they are unchanged.

use crate::app::App;
use crate::edit::{self, reload::Reload};
use crate::tab::Tab;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    inode: u64,
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl Stamp {
    pub fn read(path: &Path) -> Option<Self> {
        let m = std::fs::symlink_metadata(path).ok()?;
        if !m.is_file() {
            return None;
        }
        Some(Self {
            len: m.len(),
            modified: m.modified().ok()?,
            #[cfg(unix)]
            inode: std::os::unix::fs::MetadataExt::ino(&m),
            #[cfg(not(unix))]
            created: m.created().ok(),
        })
    }
}

/// A tab owns the only lasting reference. Closing it, saving (also Save As) or opening another
/// document drops the slot, so an earlier read finishing late can never replace a newer save.
#[derive(Default)]
pub(crate) struct Inbox {
    ready: AtomicBool,
    latest: Mutex<Option<Reload>>,
}

struct File {
    path: PathBuf,
    seen: Option<Stamp>,
    pending: Option<Stamp>,
    failed: Option<Instant>,
    inbox: Weak<Inbox>,
}

#[derive(Default)]
pub(crate) struct Watcher(Option<Sender<File>>);

impl Watcher {
    pub fn follow(&mut self, tab: &mut Tab, stamp: Option<Stamp>) {
        tab.inbox = None;
        if tab.edit.untitled {
            return;
        }
        let tx = match &self.0 {
            Some(tx) => tx,
            None => {
                let (tx, rx) = mpsc::channel();
                if let Err(e) = std::thread::Builder::new().name("watch-pdfs".into()).spawn(move || run(rx)) {
                    tracing::warn!("cannot watch open PDFs: {e}");
                    return;
                }
                self.0.insert(tx)
            }
        };
        let inbox = Arc::new(Inbox::default());
        let file = File { path: tab.path.clone(), seen: stamp, pending: stamp, failed: None, inbox: Arc::downgrade(&inbox) };
        if tx.send(file).is_ok() {
            tab.inbox = Some(inbox);
        } else {
            tracing::warn!("PDF watcher stopped");
            self.0 = None;
        }
    }
}

fn run(rx: Receiver<File>) {
    let mut files = Vec::new();
    loop {
        if files.is_empty() {
            let Ok(file) = rx.recv() else { break };
            files.push(file);
        }
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(file) => files.push(file),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => files.retain_mut(File::check),
        }
    }
}

impl File {
    fn check(&mut self) -> bool {
        let Some(inbox) = self.inbox.upgrade() else { return false };
        let stamp = Stamp::read(&self.path);
        // Wait for two equal samples. A failed read (including a missing trailer) leaves the
        // old document in place. Check again when the writer finishes.
        if stamp != self.pending {
            self.pending = stamp;
            self.failed = None;
            if inbox.latest.lock().unwrap().take().is_some() {
                // A dialog held up the previous delivery. If the very same file comes back
                // after a rename, the tab still needs it.
                self.seen = None;
                inbox.ready.store(false, Ordering::Release);
            }
        } else if let Some(stamp) = stamp
            && Some(stamp) != self.seen
            && self.failed.is_none_or(|at| at.elapsed() >= Duration::from_secs(5))
        {
            if let Some(reload) = Reload::read(&self.path)
                && Stamp::read(&self.path) == Some(stamp)
            {
                self.seen = Some(stamp);
                *inbox.latest.lock().unwrap() = Some(reload);
                inbox.ready.store(true, Ordering::Release);
                crate::boot::wake();
            } else {
                // Back off for a locked or invalid file. A new stamp always retries at once.
                self.failed = Some(Instant::now());
            }
        }
        true
    }
}

pub(super) fn poll(s: &mut App, tx: &rune::Tx) -> bool {
    let mut changed = false;
    for i in 0..s.tabs.len() {
        let tab = &s.tabs[i];
        let Some(inbox) = &tab.inbox else { continue };
        if !inbox.ready.load(Ordering::Acquire) {
            continue;
        }
        // Don't interrupt an operation, a choice, or typing into a sidebar row. A dirty tab
        // in the background gets its question when it becomes active, without stealing focus.
        if crate::keymap::document_blocked(s, tx)
            || crate::scan::scanning(s)
            || s.edit.ol.renaming.is_some()
            || s.edit.nt.editing.is_some()
            || s.edit.drag.is_some()
        {
            break;
        }
        if tab.edit.untitled || s.edit.rd.marked(tab.id) || s.edit.cr.on || edit::markup::dragging(s) {
            continue;
        }
        let dirty = tab.edit.dirty() || edit::has_uncommitted(s);
        if dirty && i != s.active {
            continue;
        }
        inbox.ready.store(false, Ordering::Release);
        let Some(reload) = inbox.latest.lock().unwrap().take() else { continue };
        if dirty {
            crate::recovery::file_changed(s, i);
        } else {
            reload.apply(s, i);
        }
        changed = true;
    }
    changed
}
