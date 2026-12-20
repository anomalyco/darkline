//! Each instance has its own thread. Even a worker finishing after revocation holds a slot
//! until it exits, so repeatedly reloading a slow tool cannot bypass the process-wide cap.
use crate::{Capability, Engine, Event, Fault, Frame, Package, Storage};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static LIVE: AtomicUsize = AtomicUsize::new(0);
struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::Release);
    }
}

pub(super) struct Worker {
    request: Sender<(Event, Storage)>,
    response: Receiver<Result<Frame, Fault>>,
    cancelled: Arc<AtomicBool>,
}

impl Worker {
    pub fn new(package: Package, grants: Vec<Capability>) -> Result<Self, Fault> {
        LIVE.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (n < 8).then_some(n + 1))
            .map_err(|_| Fault::Unavailable)?;
        let slot = Slot;
        let (request, jobs) = bounded(1);
        let (results, response) = bounded(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        std::thread::Builder::new()
            .name("plugin-worker".into())
            .stack_size(8 << 20)
            .spawn(move || {
                let _slot = slot;
                let mut init = Some((package, grants));
                let mut engine = None;
                while let Ok((event, storage)) = jobs.recv() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        if let Some((package, grants)) = init.take() {
                            engine = Some(Engine::new(package, &grants)?);
                        }
                        engine.as_mut().ok_or(Fault::Unavailable)?.run(event, storage)
                    }))
                    .unwrap_or(Err(Fault::Script));
                    let failed = result.is_err();
                    if results.try_send(result).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|_| Fault::Unavailable)?;
        Ok(Self {
            request,
            response,
            cancelled,
        })
    }

    pub fn send(&mut self, event: Event, storage: Storage) -> Result<(), Fault> {
        self.request.try_send((event, storage)).map_err(|_| Fault::Unavailable)
    }

    pub fn poll(&mut self) -> Option<Result<Frame, Fault>> {
        match self.response.try_recv() {
            Ok(frame) => Some(frame),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Fault::Unavailable)),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Dropping the last sender wakes an idle worker. Never wait for a busy one.
        self.cancelled.store(true, Ordering::Release);
    }
}
