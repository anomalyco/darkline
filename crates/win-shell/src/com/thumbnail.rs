//! `IInitializeWithStream` + `IThumbnailProvider` COM implementation (`ThreadingModel = Both`).

use std::sync::{Arc, Mutex};

use reader_core::{CancelToken, Document};
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, E_UNEXPECTED};
use windows::Win32::Graphics::Gdi::HBITMAP;
use windows::Win32::System::Com::IStream;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTS_ALPHATYPE, WTSAT_ARGB, WTSAT_RGB, WTSAT_UNKNOWN};
use windows::core::{Error, Ref, Result as WinResult, implement};

use super::{ModuleLock, create_dib_hbitmap, guard, read_istream};
use crate::dib::AlphaKind;
use crate::error::ShellError;
use crate::limits::MAX_THUMBNAIL_STREAM_BYTES;
use crate::thumbnail::{ThumbnailOptions, render_thumbnail_from_doc};

enum ThumbState {
    Uninitialized,
    Initializing,
    Bytes(Vec<u8>),
    Parsed(Arc<Document>),
    Failed(ShellError),
}

#[implement(IInitializeWithStream, IThumbnailProvider)]
pub(crate) struct ThumbnailProvider {
    state: Mutex<ThumbState>,
    cancel: CancelToken,
    // Declared last so ACTIVE_OBJECTS stays non-zero until `state` (and any Document) drops.
    _lock: ModuleLock,
}

impl ThumbnailProvider {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(ThumbState::Uninitialized),
            cancel: CancelToken::new(),
            _lock: ModuleLock::new(),
        }
    }
}

impl Drop for ThumbnailProvider {
    fn drop(&mut self) {
        // Drop runs inside extern "system" IUnknown::Release; never unwind across FFI.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.cancel.cancel();
        }));
    }
}

impl IInitializeWithStream_Impl for ThumbnailProvider_Impl {
    fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> WinResult<()> {
        guard(|| {
            let Some(stream) = pstream.as_ref() else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            {
                let mut st = self.state.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                if !matches!(*st, ThumbState::Uninitialized) {
                    return Err(ShellError::AlreadyInitialized.to_win_error());
                }
                *st = ThumbState::Initializing;
            }
            // Drain into owned memory and drop `stream` immediately on return (no file lock).
            let loaded = read_istream(stream, MAX_THUMBNAIL_STREAM_BYTES, &self.cancel);
            let mut st = self.state.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            match loaded {
                Ok(bytes) => {
                    *st = ThumbState::Bytes(bytes);
                    Ok(())
                }
                Err(e) => {
                    let win_err = e.to_win_error();
                    *st = ThumbState::Failed(e);
                    Err(win_err)
                }
            }
        })
    }
}

impl IThumbnailProvider_Impl for ThumbnailProvider_Impl {
    fn GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> WinResult<()> {
        guard(|| {
            // Always clear caller out-pointers before any early return.
            if !phbmp.is_null() {
                // SAFETY: checked non-null.
                unsafe { *phbmp = HBITMAP::default() };
            }
            if !pdwalpha.is_null() {
                // SAFETY: checked non-null.
                unsafe { *pdwalpha = WTSAT_UNKNOWN };
            }
            if phbmp.is_null() || pdwalpha.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            if cx == 0 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }

            let doc = {
                let mut st = self.state.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                match std::mem::replace(&mut *st, ThumbState::Initializing) {
                    ThumbState::Uninitialized => {
                        *st = ThumbState::Uninitialized;
                        return Err(ShellError::NotInitialized.to_win_error());
                    }
                    ThumbState::Initializing => {
                        return Err(ShellError::NotInitialized.to_win_error());
                    }
                    ThumbState::Failed(e) => {
                        let win_err = e.to_win_error();
                        *st = ThumbState::Failed(e);
                        return Err(win_err);
                    }
                    ThumbState::Parsed(doc) => {
                        *st = ThumbState::Parsed(Arc::clone(&doc));
                        doc
                    }
                    ThumbState::Bytes(bytes) => {
                        // Document::from_bytes is lazy (header/xref only); render runs unlocked.
                        match Document::from_bytes(bytes, None) {
                            Ok(doc) => {
                                let arc = Arc::new(doc);
                                *st = ThumbState::Parsed(Arc::clone(&arc));
                                arc
                            }
                            Err(e) => {
                                let se = ShellError::from(e);
                                let win_err = se.to_win_error();
                                *st = ThumbState::Failed(se);
                                return Err(win_err);
                            }
                        }
                    }
                }
            };

            let dib = render_thumbnail_from_doc(&doc, cx, &ThumbnailOptions::default(), &self.cancel);
            reader_core::trim_thread_caches();
            let dib = dib.map_err(|e| e.to_win_error())?;
            let hbmp = create_dib_hbitmap(&dib)?;
            let alpha = match dib.alpha {
                AlphaKind::Opaque => WTSAT_RGB,
                AlphaKind::Premultiplied => WTSAT_ARGB,
            };
            // SAFETY: both pointers were verified non-null above; ownership of `hbmp` transfers to
            // the shell caller on `S_OK`.
            unsafe {
                *phbmp = hbmp;
                *pdwalpha = alpha;
            }
            Ok(())
        })
    }
}
