//! The budgets a document's scripts run under.
//!
//! Generous on purpose: a real form's calculate/format chain must never be cut short. The engine
//! confines scripts structurally (no JIT, no file system, no network, no ambient authority), so
//! these are guards against runaway work, not a substitute for the sandbox. Every value here is
//! explicit: a limit is never left to the engine's own defaults, which are tuned for a
//! general-purpose embedder.
//!
//! Every call passes an explicit per-entry budget via `LiveSession::enter_with`: interactive
//! events get a tight wall-clock and step cap, while opening a document (`/Names/JavaScript`,
//! `/OpenAction`, prelude evaluation) gets a wider setup budget.
//!
//! A fatal limit (timeout, slice, step or memory) poisons the document's session; an ordinary
//! JavaScript exception does not, and is caught at the dispatch boundary.

use psychoscript::{Clock, Limits};

/// One heap holds the whole VM: the prelude, the document's bundle and every string a script
/// makes. 32 MiB is far past any legitimate form and still bounded.
pub const MAX_HEAP_BYTES: u64 = 32 * 1024 * 1024;

/// The most source one script may have. The reader's own stream bound is 1 MiB per `/JS` string
/// and 8 MiB per document; this is the engine's backstop for a single compiled module.
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;

/// The most a host log or a returned value may hold before the engine truncates it.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// The deepest a value may nest where it crosses the host boundary.
pub const MAX_VALUE_DEPTH: usize = 64;

/// A UI event: a keystroke, a format, one calculation pass.
pub const EVENT_TIMEOUT_MS: u64 = 500;
/// The longest a script may compute without yielding to the host.
pub const EVENT_SLICE_MS: u64 = 250;
/// The work an interactive event may do, counted in loop back-edges, calls and jobs.
pub const EVENT_STEPS: u64 = 5_000_000;

/// Opening a document runs every `/Names/JavaScript` entry and the `/OpenAction`: a real document
/// may do a good deal of setup, and this is still bounded.
pub const OPEN_TIMEOUT_MS: u64 = 2_000;
pub const OPEN_STEPS: u64 = 20_000_000;

/// A `/CO` cascade recomputes until it reaches a fixed point, at most this many passes. A form
/// whose calculations depend on each other in a cycle stops here with `converged: false` rather
/// than spinning.
pub const MAX_CALC_PASSES: usize = 16;

/// Document timers: at most this many at once, and never sooner than this.
pub const MAX_TIMERS: usize = 16;
pub const MIN_TIMER_MS: u64 = 50;

/// An action's `/Next` chain is followed at most this deep (ISO 32000-1 lets it be an array).
pub const MAX_CHAIN: usize = 16;

/// The limits of an interactive event (a keystroke, a validate, a focus, a click).
pub fn event() -> Limits {
    Limits {
        timeout_ms: Some(EVENT_TIMEOUT_MS),
        slice_ms: Some(EVENT_SLICE_MS),
        max_heap_bytes: Some(MAX_HEAP_BYTES),
        max_source_bytes: Some(MAX_SOURCE_BYTES),
        max_output_bytes: Some(MAX_OUTPUT_BYTES),
        max_value_depth: Some(MAX_VALUE_DEPTH),
        max_steps: Some(EVENT_STEPS),
        // Wall time on every target, including `wasm32` where there is no thread CPU clock.
        clock: Clock::Wall,
    }
}

/// The limits of opening a document.
pub fn open() -> Limits {
    Limits {
        timeout_ms: Some(OPEN_TIMEOUT_MS),
        max_steps: Some(OPEN_STEPS),
        ..event()
    }
}

/// The runtime's baseline limits (used when compiling the prelude and creating a live session).
pub fn runtime() -> Limits {
    open()
}
