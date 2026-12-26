//! Hard memory, dimension, and time limits for `dllhost.exe` and `prevhost.exe`.

use std::sync::Once;
use std::time::Duration;

/// Maximum PDF bytes read from `IStream` for a thumbnail (64 MiB).
pub const MAX_THUMBNAIL_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Maximum PDF bytes read from `IStream` for the preview pane (128 MiB).
pub const MAX_PREVIEW_STREAM_BYTES: usize = 128 * 1024 * 1024;
/// Chunk size used when draining an `IStream` (64 KiB).
pub const STREAM_READ_CHUNK: usize = 64 * 1024;
/// Upper bound on eager pre-allocation from an untrusted `STATSTG.cbSize` hint (4 MiB).
pub const MAX_INITIAL_RESERVE: usize = 4 * 1024 * 1024;

/// Largest thumbnail side in pixels (Explorer typically asks for 16..=1024).
pub const MAX_THUMBNAIL_SIDE: u32 = 2048;
/// Largest thumbnail pixel count (4 MP = 16 MiB BGRA32).
pub const MAX_THUMBNAIL_PIXELS: u64 = 2048 * 2048;

/// Largest rendered preview page side in pixels.
pub const MAX_PREVIEW_SIDE: u32 = 4096;
/// Largest rendered preview page pixel count (8 MP = 32 MiB BGRA32).
pub const MAX_PREVIEW_PIXELS: u64 = 4096 * 2048;

/// Preview zoom bounds and step multiplier.
pub const MIN_ZOOM: f64 = 0.25;
pub const MAX_ZOOM: f64 = 4.0;
pub const ZOOM_STEP: f64 = 1.25;

/// Supported window DPI clamp range.
pub const MIN_DPI: u32 = 48;
pub const MAX_DPI: u32 = 480;
pub const DEFAULT_DPI: u32 = 96;

/// Default wall-clock budget for rendering one thumbnail before cancelling.
pub const DEFAULT_THUMBNAIL_TIMEOUT: Duration = Duration::from_secs(5);
/// Default wall-clock budget for rendering one preview page before cancelling.
pub const DEFAULT_PREVIEW_TIMEOUT: Duration = Duration::from_secs(8);
/// Default wall-clock budget for draining an `IStream` (guards against trickle streams).
pub const DEFAULT_STREAM_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Tighter global `reader-core` cache budgets for shell surrogate processes (default is 320 MiB).
pub const SHELL_DISPLAY_LIST_BUDGET: usize = 32 * 1024 * 1024;
pub const SHELL_GLYPH_BUDGET: usize = 16 * 1024 * 1024;

/// Applies tight `reader-core` cache budgets once inside the COM surrogate process.
/// Not called automatically by the pure-Rust helpers so callers sharing a process (such as `tear`)
/// keep their own budgets.
pub fn configure_shell_budgets() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        reader_core::set_display_list_budget(SHELL_DISPLAY_LIST_BUDGET);
        reader_core::set_glyph_budget(SHELL_GLYPH_BUDGET);
    });
}
