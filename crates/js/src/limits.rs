//! The budgets a document's scripts run under.
//!
//! Generous on purpose: a real form's calculate/format chain must never be cut short. The engine
//! confines scripts structurally (no JIT, no file system, no network, no ambient authority), so
//! these are guards against runaway work, not a substitute for the sandbox. Every value here is
//! explicit: a limit is never left to the engine's own defaults, which are tuned for a
//! general-purpose embedder.
//!
//! The engine takes one set of limits per runtime (Psychoscript 0.4's `Runtime::limits`), not one
//! per entry, so opening a document and its interactive events share them: the opening budget is
//! the wider one (a real `/OpenAction` may do a good deal of setup, and the prelude is evaluated
//! under it), while the slice keeps any single stretch of an event's work short.
//!
//! A fatal limit (timeout, slice or memory) poisons the document's session; an ordinary JavaScript
//! exception does not, and is caught at the dispatch boundary.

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

/// One entry: a keystroke, a format, one calculation pass, or a document's opening scripts (every
/// `/Names/JavaScript` entry and the `/OpenAction`, which may do a good deal of setup).
pub const TIMEOUT_MS: u64 = 2_000;
/// The longest a script may compute without yielding to the host.
pub const SLICE_MS: u64 = 250;

/// A `/CO` cascade recomputes until it reaches a fixed point, at most this many passes. A form
/// whose calculations depend on each other in a cycle stops here with `converged: false` rather
/// than spinning.
pub const MAX_CALC_PASSES: usize = 16;

/// Document timers: at most this many at once, and never sooner than this.
pub const MAX_TIMERS: usize = 16;
pub const MIN_TIMER_MS: u64 = 50;

/// An action's `/Next` chain is followed at most this deep (ISO 32000-1 lets it be an array).
pub const MAX_CHAIN: usize = 16;

/// The runtime's limits: every entry a document runs under, opening and interactive alike.
pub fn runtime() -> Limits {
    Limits {
        timeout_ms: Some(TIMEOUT_MS),
        slice_ms: Some(SLICE_MS),
        max_heap_bytes: Some(MAX_HEAP_BYTES),
        max_source_bytes: Some(MAX_SOURCE_BYTES),
        max_output_bytes: Some(MAX_OUTPUT_BYTES),
        max_value_depth: Some(MAX_VALUE_DEPTH),
        // Wall time on every target, including `wasm32` where there is no thread CPU clock.
        clock: Clock::Wall,
    }
}
