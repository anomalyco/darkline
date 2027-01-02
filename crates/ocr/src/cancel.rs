use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

type Hook = Box<dyn FnOnce() + Send>;

/// Cooperative cancellation. Clone it, hand one copy to the OCR call and call
/// [`CancelToken::cancel`] on another (e.g. when the page scrolls away).
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

/// Unregisters a hook added with [`CancelToken::on_cancel_scoped`] when dropped.
#[cfg(feature = "paddle")]
pub(crate) struct CancelGuard(Option<(Arc<Inner>, usize)>);

#[cfg(feature = "paddle")]
impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some((inner, slot)) = self.0.take()
            && !inner.cancelled.load(Ordering::Acquire)
        {
            let mut hooks = inner.hooks.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = hooks.get_mut(slot) {
                *entry = None;
            }
            while hooks.last().is_some_and(Option::is_none) {
                hooks.pop();
            }
        }
    }
}

#[derive(Default)]
struct Inner {
    cancelled: AtomicBool,
    hooks: Mutex<Vec<Option<Hook>>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            let hooks = std::mem::take(&mut *self.inner.hooks.lock().unwrap_or_else(|e| e.into_inner()));
            let mut panic = None;
            for h in hooks.into_iter().flatten() {
                if let Err(e) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(h))
                    && panic.is_none()
                {
                    panic = Some(e);
                }
            }
            if let Some(e) = panic {
                std::panic::resume_unwind(e);
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Run `f` when the token is cancelled (immediately if it already is).
    /// Engines use this to abort native work.
    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) {
        let mut hooks = self.inner.hooks.lock().unwrap_or_else(|e| e.into_inner());
        if self.inner.cancelled.load(Ordering::SeqCst) {
            drop(hooks);
            f();
        } else {
            hooks.push(Some(Box::new(f)));
        }
    }

    /// Run `f` when the token is cancelled (immediately if it already is), unregistering it when
    /// the returned guard drops so a shared uncancelled token never retains stale closures.
    #[cfg(feature = "paddle")]
    pub(crate) fn on_cancel_scoped(&self, f: impl FnOnce() + Send + 'static) -> CancelGuard {
        if !self.is_cancelled() {
            let mut hooks = self.inner.hooks.lock().unwrap_or_else(|e| e.into_inner());
            if !self.inner.cancelled.load(Ordering::SeqCst) {
                let slot = hooks.iter().position(Option::is_none).unwrap_or(hooks.len());
                if slot == hooks.len() {
                    hooks.push(Some(Box::new(f)));
                } else {
                    hooks[slot] = Some(Box::new(f));
                }
                return CancelGuard(Some((Arc::clone(&self.inner), slot)));
            }
        }
        f();
        CancelGuard(None)
    }

    pub(crate) fn check(&self) -> Result<(), crate::OcrError> {
        if self.is_cancelled() { Err(crate::OcrError::Cancelled) } else { Ok(()) }
    }
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken").field("cancelled", &self.is_cancelled()).finish()
    }
}
