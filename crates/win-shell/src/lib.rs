//! Windows Explorer PDF thumbnail provider (`IThumbnailProvider`), preview handler
//! (`IPreviewHandler`), and per-user (`HKCU`) COM registration.
//!
//! All PDF reading, sizing, BGRA32 DIB packing, preview navigation/layout, and registry
//! install/uninstall logic are platform-independent so they are tested and fuzzed on every OS.
//! The `#[cfg(windows)]` `com` module is a thin, panic-contained FFI shim implementing
//! `IInitializeWithStream` only (copying bounded bytes and releasing the stream immediately so
//! `.pdf` files are never locked on disk).

pub mod registry;

#[cfg(feature = "engine")]
pub mod dib;
#[cfg(feature = "engine")]
pub mod error;
#[cfg(feature = "engine")]
pub mod limits;
#[cfg(feature = "engine")]
pub mod preview;
#[cfg(feature = "engine")]
pub mod stream;
#[cfg(feature = "engine")]
pub mod thumbnail;

#[cfg(all(windows, feature = "engine"))]
mod com;

#[cfg(all(windows, feature = "engine"))]
pub use com::{DllCanUnloadNow, DllGetClassObject};

#[cfg(feature = "engine")]
pub use dib::{AlphaKind, BgraBitmap, fit_within, rgba_to_bgra_premultiplied};
#[cfg(feature = "engine")]
pub use error::ShellError;
#[cfg(feature = "engine")]
pub use preview::{PreviewAction, PreviewLayout, PreviewOptions, PreviewSession, PreviewStatus, ToolbarButton, ToolbarRect, ZoomMode};
#[cfg(feature = "engine")]
pub use reader_core::CancelToken;
#[cfg(feature = "engine")]
pub use stream::{DeadlineGuard, read_bounded, read_bounded_io, run_with_deadline};
#[cfg(feature = "engine")]
pub use thumbnail::{ThumbnailOptions, render_thumbnail, render_thumbnail_from_doc};
