//! Bounded stream reading and scoped render-deadline cancellation.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use reader_core::CancelToken;

use crate::error::ShellError;
use crate::limits::{MAX_INITIAL_RESERVE, STREAM_READ_CHUNK};

/// Drains `read_chunk` into a newly allocated `Vec<u8>`, enforcing `max_bytes` and checking
/// `cancel` before every read.
///
/// - `size_hint` is treated as untrusted: if it exceeds `max_bytes`, this fails immediately
///   without reading or allocating; otherwise initial capacity is capped at
///   [`MAX_INITIAL_RESERVE`] so a lying hint cannot spike memory.
/// - `read_chunk` returns `Ok(0)` at EOF. Any return value larger than the provided slice is
///   rejected as `ShellError::Io`.
/// - Reads at most `max_bytes + 1` bytes so a stream exceeding `max_bytes` by even one byte is
///   rejected with [`ShellError::TooLarge`].
pub fn read_bounded(
    mut read_chunk: impl FnMut(&mut [u8]) -> Result<usize, ShellError>,
    size_hint: Option<u64>,
    max_bytes: usize,
    cancel: &CancelToken,
) -> Result<Vec<u8>, ShellError> {
    if cancel.is_cancelled() {
        return Err(ShellError::Cancelled);
    }
    if max_bytes == 0 {
        return Err(ShellError::TooLarge { limit: 0 });
    }
    if let Some(hint) = size_hint
        && hint > max_bytes as u64
    {
        return Err(ShellError::TooLarge { limit: max_bytes });
    }

    let mut out = Vec::new();
    if let Some(hint) = size_hint {
        let initial = (hint as usize).min(max_bytes).min(MAX_INITIAL_RESERVE);
        if initial > 0 {
            out.try_reserve(initial).map_err(|_| ShellError::OutOfMemory)?;
        }
    }

    let mut chunk = vec![0u8; STREAM_READ_CHUNK.min(max_bytes.saturating_add(1)).max(1)];
    loop {
        if cancel.is_cancelled() {
            return Err(ShellError::Cancelled);
        }
        let remaining = max_bytes - out.len();
        // Ask for one byte past `remaining` to distinguish exact-fit EOF from overflow.
        let want = remaining.saturating_add(1).min(chunk.len());
        let n = read_chunk(&mut chunk[..want])?;
        if n == 0 {
            break;
        }
        if n > want {
            return Err(ShellError::Io("stream reported more bytes than requested".into()));
        }
        if n > remaining {
            return Err(ShellError::TooLarge { limit: max_bytes });
        }
        out.try_reserve(n).map_err(|_| ShellError::OutOfMemory)?;
        out.extend_from_slice(&chunk[..n]);
    }

    if out.is_empty() {
        return Err(ShellError::Empty);
    }
    Ok(out)
}

/// Convenience wrapper around [`read_bounded`] for any [`std::io::Read`].
pub fn read_bounded_io<R: Read>(
    reader: &mut R,
    size_hint: Option<u64>,
    max_bytes: usize,
    cancel: &CancelToken,
) -> Result<Vec<u8>, ShellError> {
    read_bounded(
        |buf| loop {
            match reader.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                    if cancel.is_cancelled() {
                        return Err(ShellError::Cancelled);
                    }
                }
                Err(e) => return Err(ShellError::Io(e.to_string())),
            }
        },
        size_hint,
        max_bytes,
        cancel,
    )
}

/// Cancels a [`CancelToken`] if not dropped before `timeout` elapses.
///
/// Dropping the guard immediately wakes and joins the watchdog thread, so no background thread
/// outlives a COM call or remains running when `DllCanUnloadNow` is queried.
pub struct DeadlineGuard {
    done: Arc<(Mutex<bool>, Condvar)>,
    timed_out: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DeadlineGuard {
    pub fn start(timeout: Duration, cancel: CancelToken) -> Self {
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let timed_out = Arc::new(AtomicBool::new(false));
        if timeout.is_zero() {
            timed_out.store(true, Ordering::Release);
            cancel.cancel();
            return Self { done, timed_out, handle: None };
        }
        let done_bg = Arc::clone(&done);
        let timed_out_bg = Arc::clone(&timed_out);
        // If thread creation fails in a heavily restricted sandbox, we still rely on
        // reader-core's internal DRAW_BUDGET / MAX_CALLS and the caller's CancelToken.
        let handle = std::thread::Builder::new()
            .name("reader-shell-deadline".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let (lock, cv) = &*done_bg;
                let Ok(mut finished) = lock.lock() else { return };
                let deadline = std::time::Instant::now().checked_add(timeout);
                while !*finished {
                    let Some(dl) = deadline else { return };
                    let now = std::time::Instant::now();
                    if now >= dl {
                        timed_out_bg.store(true, Ordering::Release);
                        cancel.cancel();
                        return;
                    }
                    let rem = dl - now;
                    match cv.wait_timeout(finished, rem) {
                        Ok((guard, res)) => {
                            finished = guard;
                            if !*finished && res.timed_out() && std::time::Instant::now() >= dl {
                                timed_out_bg.store(true, Ordering::Release);
                                cancel.cancel();
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                }
            })
            .ok();
        Self { done, timed_out, handle }
    }

    pub fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Acquire)
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        let (lock, cv) = &*self.done;
        if let Ok(mut finished) = lock.lock() {
            *finished = true;
            cv.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Runs `f` with a scoped child [`CancelToken`] cancelled either when `parent` is cancelled or
/// when `timeout` expires. A timeout cancels only the child token so a single slow page does not
/// permanently poison a `PreviewHandler`'s long-lived token.
pub fn run_with_deadline<T>(
    timeout: Duration,
    parent: &CancelToken,
    f: impl FnOnce(&CancelToken) -> Result<T, ShellError>,
) -> Result<T, ShellError> {
    if parent.is_cancelled() {
        return Err(ShellError::Cancelled);
    }
    if timeout.is_zero() {
        return Err(ShellError::TimedOut);
    }
    let child = CancelToken::new();
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let timed_out = Arc::new(AtomicBool::new(false));
    let done_bg = Arc::clone(&done);
    let timed_out_bg = Arc::clone(&timed_out);
    let child_bg = child.clone();
    let parent_bg = parent.clone();
    let handle = std::thread::Builder::new()
        .name("reader-shell-deadline".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let (lock, cv) = &*done_bg;
            let Ok(mut finished) = lock.lock() else { return };
            let deadline = std::time::Instant::now().checked_add(timeout);
            const POLL: Duration = Duration::from_millis(25);
            while !*finished {
                if parent_bg.is_cancelled() {
                    child_bg.cancel();
                    return;
                }
                let wait = match deadline {
                    Some(dl) => {
                        let now = std::time::Instant::now();
                        if now >= dl {
                            timed_out_bg.store(true, Ordering::Release);
                            child_bg.cancel();
                            return;
                        }
                        (dl - now).min(POLL)
                    }
                    None => POLL,
                };
                match cv.wait_timeout(finished, wait) {
                    Ok((guard, _)) => finished = guard,
                    Err(_) => return,
                }
            }
        })
        .ok();
    let guard = DeadlineGuard { done, timed_out, handle };
    let token = if guard.handle.is_some() { &child } else { parent };
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(token)))
        .unwrap_or(Err(ShellError::Panicked));
    let was_timeout = guard.timed_out();
    drop(guard);
    match res {
        Err(ShellError::Cancelled) if was_timeout && !parent.is_cancelled() => Err(ShellError::TimedOut),
        other => other,
    }
}
