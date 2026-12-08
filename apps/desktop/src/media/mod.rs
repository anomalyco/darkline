//! Media playback: the document's videos and sounds, behind one small interface.
//!
//! The decision of what plays where is `reader_core::media::machine` (pure, `tear`-tested);
//! [`host::MediaHost`] is its executor for a window, and each platform gets one player:
//!
//! | Module | Targets | What it plays |
//! |---|---|---|
//! | [`audio_clip`] | native (macOS, Windows, Linux) | audio decoded in memory (`AudioClipPlayer`) |
//! | [`gst`] | Linux | video and long audio (GStreamer, `dlopen`ed, `appsrc`) |
//! | [`rune_player`] | macOS, Windows | video and long audio (Rune's `Player`) |
//! | [`web_source`] | the browser | video and audio (a Blob in the page's media element) |
//!
//! [`backend`] is the common shape all four answer to. Nothing here draws: the window turns a
//! clip's `surface` into an element and the rest into chrome.
//!
//! The window does not use this yet (the view work follows in its own change), so nothing here
//! has a caller in the binary; the allow keeps that from being a warning in the meantime.
#![allow(dead_code)]

pub mod backend;
pub mod host;

#[cfg(not(target_arch = "wasm32"))]
pub mod audio_clip;
#[cfg(target_os = "linux")]
pub mod gst;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod rune_player;
#[cfg(target_arch = "wasm32")]
pub mod web_source;