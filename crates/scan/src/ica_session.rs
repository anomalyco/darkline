//! Opening-session decisions for ImageCaptureCore, kept free of macOS calls so the retry rules
//! run as ordinary unit tests everywhere.
//!
//! On macOS, ICA can drop the XPC connection without a callback ("Invalidating Connection"), close
//! a session while it is still opening, or fail with -21345 while another process's session is
//! still being reaped. Each of those used to wait the full 30-second open budget or fail outright;
//! these decisions retry with a short cooldown under one total deadline.

use std::time::{Duration, Instant};

/// Total budget for opening a session.
pub(crate) const OPEN: Duration = Duration::from_secs(30);
/// Minimum pause between closing a session and reopening the same device UUID, so AirScanScanner
/// finishes exiting after "Servicing Zero Clients" and icdd reaps the dying PID before
/// requestOpenSession.
pub(crate) const CLOSE_COOLDOWN: Duration = Duration::from_millis(500);
/// Slice timeout while awaiting didOpenSessionWithError: so a silent XPC "Invalidating
/// Connection" drop retries cleanly instead of hanging for the whole 30-second budget.
pub(crate) const OPEN_SILENT_RETRY: Duration = Duration::from_secs(6);
/// Pause before retrying -21345.
pub(crate) const OPEN_RETRY_WAIT: Duration = Duration::from_secs(1);
pub(crate) const OPEN_RETRIES: u32 = 5;

/// How many recent close timestamps to keep at most; pruning normally keeps this far lower.
const MAX_CLOSED: usize = 64;

/// When each device's session last closed, keyed by lowercase UUID.
pub(crate) struct CloseTracker {
    closed: Vec<(String, Instant)>,
}

impl CloseTracker {
    pub(crate) const fn new() -> Self {
        Self { closed: Vec::new() }
    }

    /// Record that `uuid` closed at `at`, pruning entries old enough that their cooldown is over.
    pub(crate) fn record_close(&mut self, uuid: &str, at: Instant) {
        let u = uuid.to_ascii_lowercase();
        let keep = CLOSE_COOLDOWN * 4;
        if let Some((_, t)) = self.closed.iter_mut().find(|(id, _)| *id == u) {
            *t = at;
        } else {
            self.closed.push((u, at));
        }
        self.closed.retain(|(_, t)| at.saturating_duration_since(*t) < keep);
        if self.closed.len() > MAX_CLOSED {
            self.closed.sort_by_key(|(_, t)| *t);
            let excess = self.closed.len() - MAX_CLOSED;
            self.closed.drain(..excess).for_each(drop);
        }
    }

    /// Time left before `uuid` may be reopened after its last close.
    pub(crate) fn cooldown_remaining(&self, uuid: &str, now: Instant, cooldown: Duration) -> Duration {
        let u = uuid.to_ascii_lowercase();
        match self.closed.iter().find(|(id, _)| *id == u) {
            Some((_, last)) => cooldown.saturating_sub(now.saturating_duration_since(*last)),
            None => Duration::ZERO,
        }
    }
}

/// What waiting for a session to open saw.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OpenWait {
    Ready,
    OpenError(isize, String),
    ClosedDuringOpen(Option<(isize, String)>),
    Removed,
    TimedOut { opened_ack: bool, has_open_session: bool },
}

/// What to do next while opening a session.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum OpenAction {
    Connected,
    Retry { delay: Duration, reopen: bool },
    Fail(isize, String),
    Timeout { opened_ack: bool },
}

/// How long to wait before checking the open state again. Once didOpenSessionWithError succeeded,
/// the wait is for deviceDidBecomeReady: and can use the whole remaining budget; before that, a
/// silent XPC drop is only noticed by waking up periodically.
pub(crate) fn next_wait_slice(opened_ack: bool, remaining: Duration) -> Duration {
    if opened_ack {
        remaining
    } else {
        remaining.min(OPEN_SILENT_RETRY)
    }
}

/// Decide whether an open attempt succeeded, should retry, or failed.
pub(crate) fn decide_open(outcome: OpenWait, tries: u32, remaining: Duration) -> OpenAction {
    match outcome {
        OpenWait::Ready => OpenAction::Connected,
        OpenWait::Removed => OpenAction::Fail(0, "it went away".into()),
        OpenWait::OpenError(-21345, text) => {
            if tries < OPEN_RETRIES && remaining > OPEN_RETRY_WAIT {
                OpenAction::Retry { delay: OPEN_RETRY_WAIT, reopen: true }
            } else {
                OpenAction::Fail(-21345, text)
            }
        }
        OpenWait::OpenError(code, text) => OpenAction::Fail(code, text),
        OpenWait::ClosedDuringOpen(err) => {
            if tries < OPEN_RETRIES && remaining > CLOSE_COOLDOWN {
                OpenAction::Retry { delay: CLOSE_COOLDOWN, reopen: true }
            } else if let Some((code, text)) = err {
                OpenAction::Fail(code, text)
            } else {
                OpenAction::Fail(-21344, "the session closed while opening".into())
            }
        }
        OpenWait::TimedOut { opened_ack: false, has_open_session: false } => {
            if !remaining.is_zero() && tries < OPEN_RETRIES && remaining > CLOSE_COOLDOWN {
                OpenAction::Retry { delay: CLOSE_COOLDOWN, reopen: true }
            } else {
                OpenAction::Timeout { opened_ack: false }
            }
        }
        OpenWait::TimedOut { opened_ack, .. } => {
            if remaining.is_zero() {
                OpenAction::Timeout { opened_ack }
            } else {
                OpenAction::Retry { delay: Duration::ZERO, reopen: false }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_tracker_enforces_per_device_cooldown() {
        let base = Instant::now();
        let mut tracker = CloseTracker::new();
        tracker.record_close("ABCD-1234", base);
        let after_1ms = base + Duration::from_millis(1);
        assert_eq!(tracker.cooldown_remaining("abcd-1234", after_1ms, CLOSE_COOLDOWN), Duration::from_millis(499));
        assert_eq!(tracker.cooldown_remaining("ABCD-1234", after_1ms, CLOSE_COOLDOWN), Duration::from_millis(499));
        assert_eq!(tracker.cooldown_remaining("other-device", after_1ms, CLOSE_COOLDOWN), Duration::ZERO);
        assert_eq!(tracker.cooldown_remaining("abcd-1234", base + CLOSE_COOLDOWN, CLOSE_COOLDOWN), Duration::ZERO);
    }

    #[test]
    fn close_tracker_prunes_and_caps_entries() {
        let base = Instant::now();
        let mut tracker = CloseTracker::new();
        tracker.record_close("old-device", base);
        tracker.record_close("new-device", base + CLOSE_COOLDOWN * 4);
        assert_eq!(tracker.closed.len(), 1);
        assert_eq!(tracker.closed[0].0, "new-device");

        for i in 0..(MAX_CLOSED + 10) {
            tracker.record_close(&format!("device-{i}"), base + CLOSE_COOLDOWN * 10 + Duration::from_millis(i as u64));
        }
        assert_eq!(tracker.closed.len(), MAX_CLOSED);
    }

    #[test]
    fn closed_during_open_retries_with_cooldown() {
        assert_eq!(decide_open(OpenWait::ClosedDuringOpen(None), 0, OPEN), OpenAction::Retry { delay: CLOSE_COOLDOWN, reopen: true });
        assert_eq!(decide_open(OpenWait::ClosedDuringOpen(Some((-9924, "closed".into()))), OPEN_RETRIES, OPEN), OpenAction::Fail(-9924, "closed".into()));
        assert_eq!(
            decide_open(OpenWait::ClosedDuringOpen(None), OPEN_RETRIES, OPEN),
            OpenAction::Fail(-21344, "the session closed while opening".into())
        );
        assert_eq!(
            decide_open(OpenWait::ClosedDuringOpen(None), 0, CLOSE_COOLDOWN),
            OpenAction::Fail(-21344, "the session closed while opening".into())
        );
    }

    #[test]
    fn silent_invalidation_caps_wait_and_retries_with_cooldown() {
        assert_eq!(next_wait_slice(false, OPEN), OPEN_SILENT_RETRY);
        assert!(OPEN_SILENT_RETRY < OPEN);
        assert_eq!(next_wait_slice(false, Duration::from_secs(2)), Duration::from_secs(2));
        assert_eq!(
            decide_open(OpenWait::TimedOut { opened_ack: false, has_open_session: false }, 0, OPEN),
            OpenAction::Retry { delay: CLOSE_COOLDOWN, reopen: true }
        );
        assert_eq!(
            decide_open(OpenWait::TimedOut { opened_ack: false, has_open_session: false }, OPEN_RETRIES, OPEN),
            OpenAction::Timeout { opened_ack: false }
        );
        for left in [Duration::ZERO, CLOSE_COOLDOWN] {
            assert_eq!(
                decide_open(OpenWait::TimedOut { opened_ack: false, has_open_session: false }, 0, left),
                OpenAction::Timeout { opened_ack: false }
            );
        }
    }

    #[test]
    fn acknowledged_or_open_session_never_reopens() {
        assert_eq!(next_wait_slice(true, OPEN), OPEN);
        assert_eq!(next_wait_slice(true, Duration::from_secs(3)), Duration::from_secs(3));
        for outcome in [
            OpenWait::TimedOut { opened_ack: true, has_open_session: false },
            OpenWait::TimedOut { opened_ack: true, has_open_session: true },
            OpenWait::TimedOut { opened_ack: false, has_open_session: true },
        ] {
            assert_eq!(decide_open(outcome, 0, OPEN), OpenAction::Retry { delay: Duration::ZERO, reopen: false });
        }
        assert_eq!(
            decide_open(OpenWait::TimedOut { opened_ack: true, has_open_session: false }, 0, Duration::ZERO),
            OpenAction::Timeout { opened_ack: true }
        );
        assert_eq!(
            decide_open(OpenWait::TimedOut { opened_ack: false, has_open_session: true }, 0, Duration::ZERO),
            OpenAction::Timeout { opened_ack: false }
        );
    }

    #[test]
    fn busy_open_retries_with_bounded_budget() {
        let busy = || OpenWait::OpenError(-21345, "busy".into());
        assert_eq!(decide_open(busy(), 0, OPEN), OpenAction::Retry { delay: OPEN_RETRY_WAIT, reopen: true });
        assert_eq!(decide_open(busy(), OPEN_RETRIES - 1, OPEN), OpenAction::Retry { delay: OPEN_RETRY_WAIT, reopen: true });
        assert_eq!(decide_open(busy(), OPEN_RETRIES, OPEN), OpenAction::Fail(-21345, "busy".into()));
        assert_eq!(decide_open(busy(), 0, OPEN_RETRY_WAIT), OpenAction::Fail(-21345, "busy".into()));
    }

    #[test]
    fn ready_removed_and_other_errors() {
        assert_eq!(decide_open(OpenWait::Ready, 0, OPEN), OpenAction::Connected);
        assert_eq!(decide_open(OpenWait::Removed, 0, OPEN), OpenAction::Fail(0, "it went away".into()));
        assert_eq!(decide_open(OpenWait::OpenError(-9924, "cancelled".into()), 0, OPEN), OpenAction::Fail(-9924, "cancelled".into()));
    }
}
