//! Thin, panic-contained Windows COM shim (`DllGetClassObject`, `DllCanUnloadNow`, `IClassFactory`,
//! bounded `IStream` draining, and `HBITMAP` DIB-section creation).
#![allow(unsafe_code)]

mod preview;
mod thumbnail;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use reader_core::CancelToken;
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_INVALIDARG, E_OUTOFMEMORY, E_POINTER, E_UNEXPECTED,
    S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, GdiFlush, HBITMAP,
};
use windows::Win32::System::Com::{
    CoTaskMemFree, IClassFactory, IClassFactory_Impl, IStream, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET,
};
use windows::core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, Ref, Result as WinResult, implement};

use crate::dib::BgraBitmap;
use crate::error::ShellError;
use crate::limits::{DEFAULT_STREAM_READ_TIMEOUT, configure_shell_budgets};
use crate::registry::{CLSID_PREVIEW_HANDLER_U128, CLSID_THUMBNAIL_PROVIDER_U128};
use crate::stream::read_bounded;

pub(crate) const CLSID_THUMBNAIL_GUID: GUID = GUID::from_u128(CLSID_THUMBNAIL_PROVIDER_U128);
pub(crate) const CLSID_PREVIEW_GUID: GUID = GUID::from_u128(CLSID_PREVIEW_HANDLER_U128);

static ACTIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);

/// RAII lifetime token held by every live COM object so `DllCanUnloadNow` stays `S_FALSE` until
/// the last reference is released.
pub(crate) struct ModuleLock;

impl ModuleLock {
    pub(crate) fn new() -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ModuleLock {
    fn drop(&mut self) {
        ACTIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Prevents any Rust panic from unwinding across a COM `extern "system"` vtable boundary.
pub(crate) fn guard<T>(f: impl FnOnce() -> WinResult<T>) -> WinResult<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => Err(Error::from_hresult(E_UNEXPECTED)),
    }
}

#[derive(Clone, Copy)]
enum ClassKind {
    Thumbnail,
    Preview,
}

// Agile = false: do not advertise IAgileObject / the free-threaded marshaler on the factory so
// COM respects each CLSID's registered ThreadingModel (in particular PreviewHandler's STA).
#[implement(IClassFactory, Agile = false)]
struct ClassFactory {
    kind: ClassKind,
    // Declared last so ACTIVE_OBJECTS stays non-zero until every other field has dropped.
    _lock: ModuleLock,
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(&self, punkouter: Ref<IUnknown>, riid: *const GUID, ppvobject: *mut *mut c_void) -> WinResult<()> {
        guard(|| {
            if ppvobject.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            // SAFETY: caller passed a non-null out-pointer; COM requires clearing it on every path.
            unsafe { *ppvobject = std::ptr::null_mut() };
            if riid.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            if punkouter.is_some() {
                return Err(Error::from_hresult(CLASS_E_NOAGGREGATION));
            }
            let obj: IUnknown = match self.kind {
                ClassKind::Thumbnail => thumbnail::ThumbnailProvider::new().into(),
                ClassKind::Preview => preview::PreviewHandler::new().into(),
            };
            // SAFETY: `riid` and `ppvobject` are checked non-null; `query` AddRefs on success.
            let hr = unsafe { obj.query(riid, ppvobject) };
            hr.ok()
        })
    }

    fn LockServer(&self, flock: BOOL) -> WinResult<()> {
        guard(|| {
            if flock.as_bool() {
                SERVER_LOCKS.fetch_add(1, Ordering::SeqCst);
            } else {
                // Saturate so an unbalanced LockServer(FALSE) cannot wrap to usize::MAX.
                let _ = SERVER_LOCKS.try_update(Ordering::SeqCst, Ordering::SeqCst, |v| Some(v.saturating_sub(1)));
            }
            Ok(())
        })
    }
}

/// COM entry point returning the `IClassFactory` for our thumbnail provider or preview handler.
///
/// # Safety
/// Called by the Windows COM runtime with valid `rclsid`, `riid`, and `ppv` pointers. Null
/// pointers are checked and rejected with `E_POINTER` / `E_INVALIDARG`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| {
        if ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: `ppv` is non-null; always zero before returning any failure.
        unsafe { *ppv = std::ptr::null_mut() };
        if rclsid.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `rclsid` is non-null and valid for the duration of the call.
        let clsid = unsafe { *rclsid };
        let kind = if clsid == CLSID_THUMBNAIL_GUID {
            ClassKind::Thumbnail
        } else if clsid == CLSID_PREVIEW_GUID {
            ClassKind::Preview
        } else {
            return CLASS_E_CLASSNOTAVAILABLE;
        };
        configure_shell_budgets();
        let factory: IClassFactory = ClassFactory { kind, _lock: ModuleLock::new() }.into();
        // SAFETY: `riid` and `ppv` are non-null.
        unsafe { factory.query(riid, ppv) }
    }));
    res.unwrap_or(E_UNEXPECTED)
}

/// COM entry point reporting whether the DLL may be safely unloaded from the surrogate process.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    catch_unwind(|| {
        if ACTIVE_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0 {
            if preview::unregister_window_class() { S_OK } else { S_FALSE }
        } else {
            S_FALSE
        }
    })
    .unwrap_or(S_FALSE)
}

/// Drains a COM `IStream` into an owned `Vec<u8>` up to `max_bytes`.
///
/// The caller does not retain the `IStream`, so the shell can release the underlying file handle
/// immediately and users can rename, overwrite, or delete the PDF in Explorer.
pub(crate) fn read_istream(stream: &IStream, max_bytes: usize, cancel: &CancelToken) -> Result<Vec<u8>, ShellError> {
    let mut stat = STATSTG::default();
    // SAFETY: `stat` is a valid out-struct; `STATFLAG_NONAME` asks not to allocate `pwcsName`.
    let size_hint = if unsafe { stream.Stat(&mut stat, STATFLAG_NONAME) }.is_ok() {
        if !stat.pwcsName.is_null() {
            // SAFETY: defensive free if a non-conforming IStream ignored STATFLAG_NONAME.
            unsafe { CoTaskMemFree(Some(stat.pwcsName.0.cast())) };
        }
        Some(stat.cbSize)
    } else {
        None
    };

    // Best-effort rewind in case the caller handed us a stream positioned past offset 0.
    // Non-seekable streams ignore the error and are read from their current position.
    // SAFETY: `Seek` with `None` out-pointer has no extra preconditions.
    let _ = unsafe { stream.Seek(0, STREAM_SEEK_SET, None) };

    let started = std::time::Instant::now();
    let mut eof = false;
    read_bounded(
        |buf| {
            if eof {
                return Ok(0);
            }
            if started.elapsed() >= DEFAULT_STREAM_READ_TIMEOUT {
                return Err(ShellError::TimedOut);
            }
            let mut read = 0u32;
            let req = buf.len().min(u32::MAX as usize) as u32;
            // SAFETY: `buf` is valid for writes of `req` bytes and `read` is a valid out-pointer.
            let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), req, Some(&mut read)) };
            if hr.is_err() {
                return Err(ShellError::Io(format!("IStream::Read failed: {:#010x}", hr.0 as u32)));
            }
            if hr == S_FALSE {
                eof = true;
            }
            Ok(read as usize)
        },
        size_hint,
        max_bytes,
        cancel,
    )
}

/// Builds a top-down 32-bpp `BITMAPINFO` matching `bmp`.
pub(crate) fn bitmap_info(bmp: &BgraBitmap) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bmp.width as i32,
            biHeight: bmp.dib_bi_height(),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: bmp.data.len() as u32,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Allocates a standalone top-down 32-bpp GDI DIB section and copies `bmp` into it.
/// On success, ownership of the returned `HBITMAP` transfers to the caller.
pub(crate) fn create_dib_hbitmap(bmp: &BgraBitmap) -> WinResult<HBITMAP> {
    let expected = (bmp.width as usize)
        .checked_mul(bmp.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
    if bmp.width == 0
        || bmp.height == 0
        || bmp.width > i32::MAX as u32
        || bmp.height > i32::MAX as u32
        || bmp.data.len() != expected
        || expected > u32::MAX as usize
    {
        return Err(Error::from_hresult(E_INVALIDARG));
    }

    let bmi = bitmap_info(bmp);
    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `bmi` describes a valid 32-bpp top-down BI_RGB DIB; `CreateDIBSection` with `None`
    // HDC and `DIB_RGB_COLORS` allocates `expected` bytes and writes their pointer to `bits`.
    let hbmp = unsafe { CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }?;
    if hbmp.is_invalid() || bits.is_null() {
        if !hbmp.is_invalid() {
            // SAFETY: frees the partially-created bitmap so no GDI handle leaks.
            let _ = unsafe { DeleteObject(hbmp.into()) };
        }
        return Err(Error::from_hresult(E_OUTOFMEMORY));
    }
    // SAFETY: `bmp.data` and `bits` are non-overlapping and each holds at least `expected` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bmp.data.as_ptr(), bits.cast::<u8>(), expected);
        let _ = GdiFlush();
    }
    Ok(hbmp)
}
