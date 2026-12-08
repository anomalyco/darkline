//! Decoding one 3D annotation off the UI thread: threads of the app's own on desktop,
//! Rune's task queue between frames in the browser (`crate::background`).

use crate::scene3d::AnnotKey;
use reader_core::{CancelToken, Document};
use reader_render_3d::reader_3d::{Limits, Viewer3D};
use rune::Waker;
use std::sync::mpsc::{Receiver, TryRecvError};

/// A decode in flight. Dropping it cancels the work, as deactivating the viewport does.
pub struct Pending {
    key: AnnotKey,
    cancel: CancelToken,
    rx: Receiver<Result<Box<Viewer3D>, String>>,
}

impl Pending {
    /// The key its result belongs to.
    pub fn key(&self) -> AnnotKey {
        self.key
    }

    /// The result, once; `None` while the worker is still decoding.
    pub fn poll(&self) -> Option<Result<Box<Viewer3D>, String>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            // The worker went away without a result (the process is ending): a failure, not a
            // viewport that loads forever.
            Err(TryRecvError::Disconnected) => Some(Err("the 3D decode stopped".into())),
        }
    }

    /// Stop the work. Safe after it finished: the flag is only read by the decoder.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Start decoding `key`'s annotation. The worker wakes the window through `waker` when its
/// result is in, a `Loading` viewport until `scene3d::poll` takes it.
pub fn start(doc: Document, key: AnnotKey, waker: Option<Waker>) -> Pending {
    let cancel = CancelToken::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let fallback = tx.clone();
    let (worker_cancel, (page, annot)) = (cancel.clone(), (key.page, key.annot));
    let spawned = crate::background::spawn("scene-3d", move || {
        // A desktop viewer's limits, in the browser too: WebGPU's own texture limits bound
        // what can be uploaded, and the scene is shared by every window of the session.
        let result = doc
            .open_viewer_3d(page, annot, &Limits::DESKTOP, &worker_cancel)
            .map(Box::new)
            .map_err(|error| error.to_string());
        // A closed window dropped the receiver: nothing to wake.
        if tx.send(result).is_ok()
            && let Some(waker) = waker
        {
            waker();
        }
    });
    if let Err(error) = spawned {
        let _ = fallback.send(Err(error.to_string()));
    }
    Pending { key, cancel, rx }
}
