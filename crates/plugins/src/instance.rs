#[cfg(not(target_arch = "wasm32"))]
use crate::native::Worker;
#[cfg(target_arch = "wasm32")]
use crate::web::Worker;
use crate::{Capability, Event, Fault, Frame, Manifest, Package, Storage, authorize, protocol};
use web_time::{Duration, Instant};

/// The transport itself is the generation token: reload and document changes drop both endpoints.
/// There can only be one outstanding request and one replacement. Events are full snapshots; a
/// pointer flood replaces a pending snapshot instead of creating work proportional to the flood.
pub struct Instance {
    manifest: Manifest,
    worker: Option<Worker>,
    started: Option<Instant>,
    pending: Option<Event>,
    storage: Storage,
    fault: Option<Fault>,
}

impl Instance {
    pub fn start(package: Package, grants: &[Capability]) -> Result<Self, Fault> {
        authorize(&package, grants)?;
        Ok(Self {
            manifest: package.manifest.clone(),
            worker: Some(Worker::new(package, grants.to_vec())?),
            started: None,
            pending: None,
            storage: Storage::new(),
            fault: None,
        })
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Only restore this package's data, before its first event.
    pub fn restore(&mut self, storage: Storage) -> Result<(), Fault> {
        if self.busy() || !self.manifest.has(Capability::StorageLocal) {
            return Err(Fault::Denied);
        }
        protocol::validate_storage(&storage)?;
        self.storage = storage;
        Ok(())
    }

    pub fn busy(&self) -> bool {
        self.started.is_some()
    }

    fn stop(&mut self, fault: Fault) -> Fault {
        self.started = None;
        self.worker = None;
        self.pending = None;
        self.fault = Some(fault);
        fault
    }

    pub fn submit(&mut self, mut event: Event) -> Result<(), Fault> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }
        if !self.manifest.has(Capability::DocumentRead) {
            event.document = None;
        }
        protocol::validate_event(&event, &self.storage)?;
        if self.busy() {
            self.pending = Some(event);
            return Ok(());
        }
        self.dispatch(event)
    }

    fn dispatch(&mut self, event: Event) -> Result<(), Fault> {
        let worker = self.worker.as_mut().ok_or(Fault::Unavailable)?;
        if let Err(fault) = worker.send(event, self.storage.clone()) {
            return Err(self.stop(fault));
        }
        self.started = Some(Instant::now());
        Ok(())
    }

    /// At most one completion per call. Check the watchdog even if the worker crashed before
    /// posting a reply. This is a transport deadline, separate from the VM's much tighter fuel.
    pub fn poll(&mut self) -> Option<Result<Frame, Fault>> {
        let started = self.started?;
        let result = self.worker.as_mut()?.poll();
        #[cfg(target_arch = "wasm32")]
        let deadline = Duration::from_secs(10); // Cold worker module download; web.rs limits execution separately.
        #[cfg(not(target_arch = "wasm32"))]
        let deadline = Duration::from_millis(250);
        match result {
            None if started.elapsed() < deadline => None,
            None => Some(Err(self.stop(Fault::Limit))),
            Some(Err(e)) => Some(Err(self.stop(e))),
            Some(Ok(frame)) => {
                self.started = None;
                if let Err(fault) = protocol::validate_frame(&self.manifest, &frame) {
                    return Some(Err(self.stop(fault)));
                }
                if let Some(storage) = &frame.storage {
                    self.storage.clone_from(storage);
                }
                if let Some(next) = self.pending.take()
                    && let Err(fault) = self.dispatch(next)
                {
                    return Some(Err(fault));
                }
                Some(Ok(frame))
            }
        }
    }
}
