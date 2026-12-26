//! `IInitializeWithStream` + `IPreviewHandler` + `IPreviewHandlerVisuals` + `IOleWindow` +
//! `IObjectWithSite` COM implementation (`ThreadingModel = Apartment`, hosted in `prevhost.exe`).
//!
//! Locking invariant: `inner: Arc<Mutex<PreviewInner>>` is NEVER held across any Win32 window or
//! COM callback (`CreateWindowExW`, `DestroyWindow`, `SetParent`, `SetWindowPos`, `SetFocus`,
//! `InvalidateRect`, `BeginPaint`, `EndPaint`, or `IPreviewHandlerFrame::TranslateAccelerator`)
//! because those can synchronously re-enter `wnd_proc` on the same STA thread.

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use reader_core::CancelToken;
use windows::Win32::Foundation::{
    COLORREF, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, E_UNEXPECTED, ERROR_CLASS_ALREADY_EXISTS,
    ERROR_CLASS_DOES_NOT_EXIST, GetLastError, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT,
    RECT, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_GUI_FONT, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER, DT_END_ELLIPSIS, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FW_NORMAL, FillRect,
    FrameRect, GetStockObject, HBRUSH, HDC, HFONT, HGDIOBJ, IntersectClipRect, InvalidateRect, LOGFONTW,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, RestoreDC, SRCCOPY, SaveDC, SelectObject, SetBkMode, SetTextColor,
    StretchDIBits, TRANSPARENT,
};
use windows::Win32::System::Com::IStream;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl, IOleWindow, IOleWindow_Impl};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_0, VK_ADD, VK_CONTROL, VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT,
    VK_NUMPAD0, VK_OEM_MINUS, VK_OEM_PLUS, VK_PRIOR, VK_RIGHT, VK_SUBTRACT, VK_UP,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{
    IPreviewHandler, IPreviewHandler_Impl, IPreviewHandlerFrame, IPreviewHandlerVisuals, IPreviewHandlerVisuals_Impl,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DLGC_WANTARROWS, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IsWindow, LoadCursorW, MSG, RegisterClassExW,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SetParent, SetWindowLongPtrW, SetWindowPos, ShowWindow, UnregisterClassW,
    WINDOW_EX_STYLE, WM_DPICHANGED_AFTERPARENT, WM_ERASEBKGND, WM_GETDLGCODE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SIZE, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN, WS_TABSTOP,
    WS_VISIBLE,
};
use windows::core::{BOOL, Error, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, Result as WinResult, implement, w};

use super::{ModuleLock, bitmap_info, guard, read_istream};
use crate::dib::BgraBitmap;
use crate::error::ShellError;
use crate::limits::{DEFAULT_DPI, MAX_PREVIEW_STREAM_BYTES};
use crate::preview::{PreviewAction, PreviewLayout, PreviewOptions, PreviewSession, ToolbarButton, ToolbarRect};

const WINDOW_CLASS: PCWSTR = w!("ReaderPdfPreviewPane");
static CLASS_REGISTERED: Mutex<bool> = Mutex::new(false);

fn current_module() -> WinResult<HINSTANCE> {
    let mut hmod = HMODULE::default();
    let addr = wnd_proc as *const () as *const u16;
    // SAFETY: `FROM_ADDRESS | UNCHANGED_REFCOUNT` resolves the module containing `wnd_proc`
    // without incrementing its loader refcount (avoids needing `DllMain`).
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(addr),
            &mut hmod,
        )?;
    }
    Ok(HINSTANCE(hmod.0))
}

fn ensure_window_class() -> WinResult<HINSTANCE> {
    let hinst = current_module()?;
    let mut reg = CLASS_REGISTERED.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
    if *reg {
        return Ok(hinst);
    }
    // SAFETY: `IDC_ARROW` is a shared system cursor (must not be destroyed).
    let cursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst,
        hCursor: cursor,
        lpszClassName: WINDOW_CLASS,
        ..Default::default()
    };
    // SAFETY: `wc` is completely initialized and `WINDOW_CLASS` is a static NUL-terminated string.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(Error::from_hresult(HRESULT::from_win32(err.0)));
        }
    }
    *reg = true;
    Ok(hinst)
}

/// Unregisters the preview window class before the DLL unloads so a subsequent reload in the same
/// process never sees a stale `lpfnWndProc`. Returns `false` if a window of this class still exists.
pub(crate) fn unregister_window_class() -> bool {
    let Ok(mut reg) = CLASS_REGISTERED.lock() else { return false };
    if !*reg {
        return true;
    }
    let Ok(hinst) = current_module() else { return false };
    // SAFETY: unregisters our own window class only when `ACTIVE_OBJECTS == 0`.
    match unsafe { UnregisterClassW(WINDOW_CLASS, Some(hinst)) } {
        Ok(()) => {
            *reg = false;
            true
        }
        Err(e) => {
            let code = e.code();
            if code == HRESULT::from_win32(ERROR_CLASS_DOES_NOT_EXIST.0) {
                *reg = false;
                true
            } else {
                // Any other failure (including ERROR_CLASS_HAS_WINDOWS) leaves the class
                // registered, so refuse DLL unload to avoid a dangling lpfnWndProc.
                false
            }
        }
    }
}

/// Window handle stored as an integer so `PreviewInner` is `Send` without `unsafe impl Send`.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct RawHwnd(isize);

impl RawHwnd {
    fn from_hwnd(h: HWND) -> Self {
        Self(h.0 as isize)
    }
    fn to_hwnd(self) -> HWND {
        HWND(self.0 as *mut c_void)
    }
    fn is_invalid(self) -> bool {
        self.to_hwnd().is_invalid()
    }
}

struct PreviewInner {
    initialized: bool,
    pending_bytes: Option<Vec<u8>>,
    session: PreviewSession,
    parent: RawHwnd,
    hwnd: RawHwnd,
    rect: RECT,
    cancel: CancelToken,
}

impl PreviewInner {
    fn new() -> Self {
        Self {
            initialized: false,
            pending_bytes: None,
            session: PreviewSession::new(PreviewOptions::default()),
            parent: RawHwnd::default(),
            hwnd: RawHwnd::default(),
            rect: RECT::default(),
            cancel: CancelToken::new(),
        }
    }
}

/// STA-only COM site references; never accessed from `wnd_proc`.
#[derive(Default)]
struct SiteState {
    site: Option<IUnknown>,
    frame: Option<IPreviewHandlerFrame>,
}

// Agile = false: windows-implement defaults to agile = true (IAgileObject + free-threaded
// marshaler), which would bypass ThreadingModel = Apartment and expose our STA-only RefCell and
// thread-affine HWND to cross-thread calls.
#[implement(IInitializeWithStream, IPreviewHandler, IPreviewHandlerVisuals, IOleWindow, IObjectWithSite, Agile = false)]
pub(crate) struct PreviewHandler {
    inner: Arc<Mutex<PreviewInner>>,
    site: RefCell<SiteState>,
    // Declared last so ACTIVE_OBJECTS stays non-zero until `inner` and `site` finish dropping.
    _lock: ModuleLock,
}

impl PreviewHandler {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(PreviewInner::new())),
            site: RefCell::new(SiteState::default()),
            _lock: ModuleLock::new(),
        }
    }
}

impl Drop for PreviewHandler {
    fn drop(&mut self) {
        // Drop runs inside extern "system" IUnknown::Release; never unwind across FFI.
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let hwnd = {
                let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                st.cancel.cancel();
                st.pending_bytes = None;
                st.session.unload();
                std::mem::take(&mut st.hwnd).to_hwnd()
            };
            if let Ok(mut s) = self.site.try_borrow_mut() {
                let old = std::mem::take(&mut *s);
                drop(s);
                drop(old);
            }
            destroy_if_live(hwnd);
        }));
    }
}

fn destroy_if_live(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: `IsWindow` guards against a parent that already destroyed the child;
        // `DestroyWindow` runs with no mutex held and `WM_NCDESTROY` reclaims the `Weak`.
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn rect_size(r: RECT) -> (i32, i32) {
    ((r.right.saturating_sub(r.left)).max(0), (r.bottom.saturating_sub(r.top)).max(0))
}

fn colorref_to_rgb(c: COLORREF) -> [u8; 3] {
    [(c.0 & 0xFF) as u8, ((c.0 >> 8) & 0xFF) as u8, ((c.0 >> 16) & 0xFF) as u8]
}

fn rgb_to_colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF(u32::from(rgb[0]) | (u32::from(rgb[1]) << 8) | (u32::from(rgb[2]) << 16))
}

fn key_to_action(vk: u16, ctrl: bool) -> Option<PreviewAction> {
    if ctrl {
        return match vk {
            x if x == VK_OEM_PLUS.0 || x == VK_ADD.0 => Some(PreviewAction::ZoomIn),
            x if x == VK_OEM_MINUS.0 || x == VK_SUBTRACT.0 => Some(PreviewAction::ZoomOut),
            x if x == VK_0.0 || x == VK_NUMPAD0.0 => Some(PreviewAction::FitPage),
            _ => None,
        };
    }
    match vk {
        x if x == VK_PRIOR.0 => Some(PreviewAction::PrevPage),
        x if x == VK_NEXT.0 => Some(PreviewAction::NextPage),
        x if x == VK_HOME.0 => Some(PreviewAction::FirstPage),
        x if x == VK_END.0 => Some(PreviewAction::LastPage),
        x if x == VK_UP.0 => Some(PreviewAction::ScrollUp),
        x if x == VK_DOWN.0 => Some(PreviewAction::ScrollDown),
        x if x == VK_LEFT.0 => Some(PreviewAction::ScrollLeft),
        x if x == VK_RIGHT.0 => Some(PreviewAction::ScrollRight),
        _ => None,
    }
}

fn ctrl_down() -> bool {
    // SAFETY: `GetKeyState` has no preconditions.
    (unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } as u16 & 0x8000) != 0
}

fn query_dpi(hwnd: HWND) -> u32 {
    // SAFETY: `GetDpiForWindow` returns 0 for an invalid handle.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { DEFAULT_DPI } else { dpi }
}

fn invalidate(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: invalidates the whole client rect without erasing (WM_PAINT fills everything).
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

impl IInitializeWithStream_Impl for PreviewHandler_Impl {
    fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> WinResult<()> {
        guard(|| {
            let Some(stream) = pstream.as_ref() else {
                return Err(Error::from_hresult(E_INVALIDARG));
            };
            let cancel = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                if st.initialized {
                    return Err(ShellError::AlreadyInitialized.to_win_error());
                }
                st.initialized = true;
                st.cancel.clone()
            };
            // Drain into owned memory and drop `stream` immediately so the `.pdf` is never locked.
            let loaded = read_istream(stream, MAX_PREVIEW_STREAM_BYTES, &cancel);
            let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            match loaded {
                Ok(bytes) => {
                    st.pending_bytes = Some(bytes);
                    Ok(())
                }
                Err(e) => {
                    let win_err = e.to_win_error();
                    st.pending_bytes = None;
                    st.session.set_error(e);
                    Err(win_err)
                }
            }
        })
    }
}

impl IPreviewHandler_Impl for PreviewHandler_Impl {
    fn SetWindow(&self, hwnd: HWND, prc: *const RECT) -> WinResult<()> {
        guard(|| {
            if hwnd.is_invalid() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: `prc` is checked for null before dereferencing.
            let new_rect = (!prc.is_null()).then(|| unsafe { *prc });
            let (child, rect) = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                st.parent = RawHwnd::from_hwnd(hwnd);
                if let Some(r) = new_rect {
                    st.rect = r;
                    let (w, h) = rect_size(r);
                    st.session.set_viewport(w as u32, h as u32);
                }
                (st.hwnd.to_hwnd(), st.rect)
            };
            if !child.is_invalid() {
                let (w, h) = rect_size(rect);
                // SAFETY: called outside `inner` lock; `child` and `hwnd` are window handles.
                unsafe {
                    let _ = SetParent(child, Some(hwnd));
                    let _ = SetWindowPos(child, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                invalidate(child);
            }
            Ok(())
        })
    }

    fn SetRect(&self, prc: *const RECT) -> WinResult<()> {
        guard(|| {
            if prc.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: `prc` is checked non-null.
            let rect = unsafe { *prc };
            let (w, h) = rect_size(rect);
            let child = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                st.rect = rect;
                st.session.set_viewport(w as u32, h as u32);
                st.hwnd.to_hwnd()
            };
            if !child.is_invalid() {
                // SAFETY: called outside `inner` lock.
                unsafe {
                    let _ = SetWindowPos(child, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                invalidate(child);
            }
            Ok(())
        })
    }

    fn DoPreview(&self) -> WinResult<()> {
        guard(|| {
            let (parent, rect, existing_hwnd) = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                if !st.initialized {
                    return Err(ShellError::NotInitialized.to_win_error());
                }
                if st.parent.is_invalid() {
                    return Err(Error::from_hresult(E_FAIL));
                }
                if let Some(bytes) = st.pending_bytes.take() {
                    let cancel = st.cancel.clone();
                    // Keep the error stored inside `session` so the pane renders a clear message
                    // (e.g. password-protected or corrupt PDF) instead of a blank/generic failure.
                    let _ = st.session.load_bytes(bytes, &cancel);
                }
                (st.parent.to_hwnd(), st.rect, st.hwnd.to_hwnd())
            };

            let hwnd = if !existing_hwnd.is_invalid() {
                existing_hwnd
            } else {
                let hinst = ensure_window_class()?;
                let (w, h) = rect_size(rect);
                let weak_ptr = Weak::into_raw(Arc::downgrade(&self.inner)) as *const c_void;
                // SAFETY: `weak_ptr` is transferred to `WM_NCCREATE`, which stores it in
                // `GWLP_USERDATA` and `WM_NCDESTROY` reclaims it. If `CreateWindowExW` fails
                // before `WM_NCCREATE` runs, we check `claimed` via `hwnd` below — specifically
                // `WM_NCCREATE` always pairs with `WM_NCDESTROY` when sent, so we pass a pointer
                // to a stack `Option<*const Mutex<PreviewInner>>` that `WM_NCCREATE` takes!
                let mut slot: Option<*const Mutex<PreviewInner>> = Some(weak_ptr.cast());
                let created = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        WINDOW_CLASS,
                        w!(""),
                        WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_TABSTOP,
                        rect.left,
                        rect.top,
                        w,
                        h,
                        Some(parent),
                        None,
                        Some(hinst),
                        Some((&mut slot as *mut Option<*const Mutex<PreviewInner>>).cast()),
                    )
                };
                if let Some(unclaimed) = slot.take() {
                    // SAFETY: `WM_NCCREATE` never ran to claim `unclaimed`; reclaim it here so the
                    // weak count never leaks.
                    unsafe { drop(Weak::from_raw(unclaimed)) };
                }
                let created = created?;
                let dpi = query_dpi(created);
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                st.hwnd = RawHwnd::from_hwnd(created);
                st.session.set_dpi(dpi);
                st.session.set_viewport(w as u32, h as u32);
                created
            };

            // SAFETY: called outside `inner` lock.
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            invalidate(hwnd);
            Ok(())
        })
    }

    fn Unload(&self) -> WinResult<()> {
        guard(|| {
            let hwnd = {
                let mut st = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                st.cancel.cancel();
                st.cancel = CancelToken::new();
                st.initialized = false;
                st.pending_bytes = None;
                st.session.unload();
                std::mem::take(&mut st.hwnd).to_hwnd()
            };
            destroy_if_live(hwnd);
            reader_core::trim_thread_caches();
            reader_core::trim_caches(false);
            Ok(())
        })
    }

    fn SetFocus(&self) -> WinResult<()> {
        guard(|| {
            let hwnd = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?.hwnd.to_hwnd();
            if !hwnd.is_invalid() {
                // SAFETY: called outside `inner` lock.
                let _ = unsafe { SetFocus(Some(hwnd)) };
            }
            Ok(())
        })
    }

    fn QueryFocus(&self) -> WinResult<HWND> {
        guard(|| {
            // SAFETY: `GetFocus` has no preconditions.
            let focused = unsafe { GetFocus() };
            if focused.is_invalid() {
                let err = unsafe { GetLastError() };
                if err.0 != 0 {
                    return Err(Error::from_hresult(HRESULT::from_win32(err.0)));
                }
                return Err(Error::from_hresult(E_FAIL));
            }
            Ok(focused)
        })
    }

    fn TranslateAccelerator(&self, pmsg: *const MSG) -> WinResult<()> {
        guard(|| {
            if pmsg.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            // SAFETY: `pmsg` is checked non-null.
            let msg = unsafe { *pmsg };
            if msg.message == WM_KEYDOWN
                && let Some(action) = key_to_action(msg.wParam.0 as u16, ctrl_down())
            {
                let (handled, hwnd) = {
                    let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                    let has_doc = st.session.page_count() > 0;
                    let changed = has_doc && st.session.apply(action);
                    (has_doc && (changed || matches!(action, PreviewAction::PrevPage | PreviewAction::NextPage | PreviewAction::FirstPage | PreviewAction::LastPage)), st.hwnd.to_hwnd())
                };
                if handled {
                    invalidate(hwnd);
                    return Ok(());
                }
            }
            let frame = self.site.try_borrow().map_err(|_| Error::from_hresult(E_UNEXPECTED))?.frame.clone();
            if let Some(frame) = frame {
                // Call the vtable directly: the generated wrapper calls HRESULT::ok(), which turns
                // S_FALSE (key not handled) into Ok(()) -> S_OK and swallows unhandled keys.
                // SAFETY: called outside `inner` lock and `site` borrow; `pmsg` is non-null.
                let hr = unsafe { (Interface::vtable(&frame).TranslateAccelerator)(frame.as_raw(), pmsg) };
                return if hr == S_OK { Ok(()) } else { Err(Error::from_hresult(hr)) };
            }
            Err(Error::from_hresult(S_FALSE))
        })
    }
}

impl IPreviewHandlerVisuals_Impl for PreviewHandler_Impl {
    fn SetBackgroundColor(&self, color: COLORREF) -> WinResult<()> {
        guard(|| {
            let hwnd = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                st.session.set_colors(Some(colorref_to_rgb(color)), None);
                st.hwnd.to_hwnd()
            };
            invalidate(hwnd);
            Ok(())
        })
    }

    fn SetFont(&self, _plf: *const LOGFONTW) -> WinResult<()> {
        Ok(())
    }

    fn SetTextColor(&self, color: COLORREF) -> WinResult<()> {
        guard(|| {
            let hwnd = {
                let mut st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                st.session.set_colors(None, Some(colorref_to_rgb(color)));
                st.hwnd.to_hwnd()
            };
            invalidate(hwnd);
            Ok(())
        })
    }
}

impl IOleWindow_Impl for PreviewHandler_Impl {
    fn GetWindow(&self) -> WinResult<HWND> {
        guard(|| {
            let st = self.inner.lock().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            if !st.hwnd.is_invalid() {
                Ok(st.hwnd.to_hwnd())
            } else if !st.parent.is_invalid() {
                Ok(st.parent.to_hwnd())
            } else {
                Err(Error::from_hresult(E_FAIL))
            }
        })
    }

    fn ContextSensitiveHelp(&self, _fentermode: BOOL) -> WinResult<()> {
        Err(Error::from_hresult(E_NOTIMPL))
    }
}

impl IObjectWithSite_Impl for PreviewHandler_Impl {
    fn SetSite(&self, punksite: Ref<IUnknown>) -> WinResult<()> {
        guard(|| {
            let site = punksite.cloned();
            let frame = site.as_ref().and_then(|s| s.cast::<IPreviewHandlerFrame>().ok());
            // Drop old COM pointers outside the borrow in case Release re-enters.
            let _old = {
                let mut st = self.site.try_borrow_mut().map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
                std::mem::replace(&mut *st, SiteState { site, frame })
            };
            Ok(())
        })
    }

    fn GetSite(&self, riid: *const GUID, ppvsite: *mut *mut c_void) -> WinResult<()> {
        guard(|| {
            if ppvsite.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            // SAFETY: checked non-null.
            unsafe { *ppvsite = std::ptr::null_mut() };
            if riid.is_null() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            let site = self.site.try_borrow().map_err(|_| Error::from_hresult(E_UNEXPECTED))?.site.clone();
            let Some(site) = site else {
                return Err(Error::from_hresult(E_FAIL));
            };
            // SAFETY: called outside lock; `riid` and `ppvsite` are non-null.
            unsafe { site.query(riid, ppvsite) }.ok()
        })
    }
}

struct PaintGuard {
    hwnd: HWND,
    ps: PAINTSTRUCT,
    hdc: HDC,
}

impl PaintGuard {
    fn begin(hwnd: HWND) -> Option<Self> {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired with `EndPaint` in `Drop`.
        let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
        (!hdc.is_invalid()).then_some(Self { hwnd, ps, hdc })
    }
}

impl Drop for PaintGuard {
    fn drop(&mut self) {
        // SAFETY: balances `BeginPaint`.
        let _ = unsafe { EndPaint(self.hwnd, &self.ps) };
    }
}

struct OwnedBrush(HBRUSH);

impl OwnedBrush {
    fn solid(rgb: [u8; 3]) -> Self {
        // SAFETY: `CreateSolidBrush` returns a brush freed in `Drop`.
        Self(unsafe { CreateSolidBrush(rgb_to_colorref(rgb)) })
    }
}

impl Drop for OwnedBrush {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `OwnedBrush` is never left selected into an HDC.
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

struct SavedDc {
    hdc: HDC,
    state: i32,
}

impl SavedDc {
    fn save(hdc: HDC) -> Self {
        // SAFETY: paired with `RestoreDC` in `Drop`.
        Self { hdc, state: unsafe { SaveDC(hdc) } }
    }
}

impl Drop for SavedDc {
    fn drop(&mut self) {
        if self.state != 0 {
            // SAFETY: restores the saved DC state including clip region and selected objects.
            let _ = unsafe { RestoreDC(self.hdc, self.state) };
        }
    }
}

fn to_rect(r: ToolbarRect) -> RECT {
    RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn draw_text(hdc: HDC, text: &str, mut rect: RECT, flags: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return;
    }
    // SAFETY: `wide` is a mutable UTF-16 slice (required by `DrawTextW` when ellipsis flags are
    // set) and `rect` is a valid rectangle.
    unsafe {
        let _ = DrawTextW(hdc, &mut wide, &mut rect, flags | DT_NOPREFIX);
    }
}

struct OwnedFont(HFONT);

impl OwnedFont {
    fn ui(dpi: u32) -> Self {
        let height = -(((12 * dpi) / DEFAULT_DPI).max(9) as i32);
        // SAFETY: static face name; returned handle (if valid) is freed in Drop after RestoreDC.
        let hfont = unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
                w!("Segoe UI"),
            )
        };
        Self(hfont)
    }
}

impl Drop for OwnedFont {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: caller declares OwnedFont BEFORE SavedDc so RestoreDC deselects it first.
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0.0)) };
        }
    }
}

fn shift_tone(rgb: [u8; 3], delta: i16) -> [u8; 3] {
    // u32 avoids overflow (255 * 1000 = 255_000 > u16::MAX).
    let luma = (u32::from(rgb[0]) * 299 + u32::from(rgb[1]) * 587 + u32::from(rgb[2]) * 114) / 1000;
    let d = if luma < 128 { delta.abs() } else { -delta.abs() };
    rgb.map(|c| (i16::from(c) + d).clamp(0, 255) as u8)
}

struct PaintSnapshot {
    bg: [u8; 3],
    fg: [u8; 3],
    dpi: u32,
    toolbar_h: i32,
    buttons: Vec<(ToolbarButton, ToolbarRect)>,
    label_rect: Option<ToolbarRect>,
    label: String,
    content: Result<(PreviewLayout, Arc<BgraBitmap>), &'static str>,
}

fn paint_window(hwnd: HWND, inner: &Arc<Mutex<PreviewInner>>) {
    let Some(pg) = PaintGuard::begin(hwnd) else { return };
    let mut client = RECT::default();
    // SAFETY: `client` is a valid out-struct.
    if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
        return;
    }
    let (cw, ch) = rect_size(client);
    if cw <= 0 || ch <= 0 {
        return;
    }

    let snap = {
        let Ok(mut st) = inner.lock() else { return };
        st.session.set_viewport(cw as u32, ch as u32);
        let bg = st.session.background_rgb();
        let fg = st.session.text_rgb();
        let dpi = st.session.dpi();
        let toolbar_h = st.session.toolbar_height() as i32;
        let (buttons, label_rect) = st.session.toolbar_buttons();
        let label = st.session.page_label();
        let cancel = st.cancel.clone();
        let content = if let Some(msg) = st.session.error_message() {
            Err(msg)
        } else if let Some(layout) = st.session.layout() {
            match st.session.render_current_shared(&cancel) {
                Ok(bmp) => Ok((layout, bmp)),
                Err(e) => Err(e.user_message()),
            }
        } else {
            Err("")
        };
        PaintSnapshot { bg, fg, dpi, toolbar_h, buttons, label_rect, label, content }
    };

    let hdc = pg.hdc;
    // Declare `ui_font` BEFORE `_saved` so Rust drops `_saved` (RestoreDC) before deleting the
    // font (a GDI object must not be deleted while still selected into an HDC).
    let ui_font = OwnedFont::ui(snap.dpi);
    let _saved = SavedDc::save(hdc);
    let bg_brush = OwnedBrush::solid(snap.bg);
    // SAFETY: `hdc` is valid for the lifetime of `pg`; `bg_brush` and `ui_font` outlive `_saved`.
    unsafe {
        let _ = FillRect(hdc, &client, bg_brush.0);
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, rgb_to_colorref(snap.fg));
        let font = if !ui_font.0.is_invalid() { HGDIOBJ(ui_font.0.0) } else { GetStockObject(DEFAULT_GUI_FONT) };
        if !font.is_invalid() {
            let _ = SelectObject(hdc, font);
        }
    }

    let content_top = if snap.buttons.is_empty() { 0 } else { snap.toolbar_h };
    match snap.content {
        Ok((layout, bmp)) => {
            let _clip = SavedDc::save(hdc);
            let bmi = bitmap_info(&bmp);
            let border_brush = OwnedBrush::solid(shift_tone(snap.bg, 36));
            let page_border = RECT {
                left: layout.dest_x.saturating_sub(1),
                top: layout.dest_y.saturating_sub(1),
                right: layout.dest_x.saturating_add(bmp.width as i32).saturating_add(1),
                bottom: layout.dest_y.saturating_add(bmp.height as i32).saturating_add(1),
            };
            // SAFETY: clips strictly below the toolbar; `bmp.data` matches `bmi` (top-down 32-bpp).
            unsafe {
                let _ = IntersectClipRect(hdc, 0, content_top, cw, ch);
                let _ = FrameRect(hdc, &page_border, border_brush.0);
                let _ = StretchDIBits(
                    hdc,
                    layout.dest_x,
                    layout.dest_y,
                    bmp.width as i32,
                    bmp.height as i32,
                    0,
                    0,
                    bmp.width as i32,
                    bmp.height as i32,
                    Some(bmp.data.as_ptr().cast()),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
        }
        Err(msg) if !msg.is_empty() => {
            let pad = 16.min(cw / 4);
            let avail = RECT { left: pad, top: content_top + pad, right: cw - pad, bottom: ch - pad };
            if avail.right > avail.left && avail.bottom > avail.top {
                // DT_VCENTER is ignored with DT_WORDBREAK, so measure height first with DT_CALCRECT.
                let mut measure = avail;
                let mut wide: Vec<u16> = msg.encode_utf16().collect();
                let text_h = unsafe { DrawTextW(hdc, &mut wide, &mut measure, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT) };
                let avail_h = avail.bottom - avail.top;
                let top = if text_h > 0 && text_h < avail_h { avail.top + (avail_h - text_h) / 2 } else { avail.top };
                let msg_rect = RECT { left: avail.left, top, right: avail.right, bottom: avail.bottom };
                draw_text(hdc, msg, msg_rect, DT_CENTER | DT_WORDBREAK);
            }
        }
        Err(_) => {}
    }

    if !snap.buttons.is_empty() && snap.toolbar_h > 0 {
        let bar_rect = RECT { left: 0, top: 0, right: cw, bottom: snap.toolbar_h };
        let bar_brush = OwnedBrush::solid(shift_tone(snap.bg, 10));
        let btn_brush = OwnedBrush::solid(shift_tone(snap.bg, 22));
        let line_brush = OwnedBrush::solid(shift_tone(snap.bg, 44));
        let divider = RECT { left: 0, top: snap.toolbar_h - 1, right: cw, bottom: snap.toolbar_h };
        // SAFETY: all brushes are owned and live past each GDI call.
        unsafe {
            let _ = FillRect(hdc, &bar_rect, bar_brush.0);
            let _ = FillRect(hdc, &divider, line_brush.0);
        }
        for (btn, r) in snap.buttons {
            let rc = to_rect(r);
            let glyph = match btn {
                ToolbarButton::PrevPage => "<",
                ToolbarButton::NextPage => ">",
                ToolbarButton::ZoomOut => "-",
                ToolbarButton::ZoomIn => "+",
                ToolbarButton::FitPage => "Fit",
            };
            unsafe {
                let _ = FillRect(hdc, &rc, btn_brush.0);
                let _ = FrameRect(hdc, &rc, line_brush.0);
            }
            draw_text(hdc, glyph, rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        if let Some(lr) = snap.label_rect {
            draw_text(hdc, &snap.label, to_rect(lr), DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
    }
}

fn state_from_hwnd(hwnd: HWND) -> Option<Arc<Mutex<PreviewInner>>> {
    // SAFETY: `GWLP_USERDATA` holds either 0 or a `Weak::into_raw` stored in `WM_NCCREATE` and
    // cleared/reclaimed in `WM_NCDESTROY`. We borrow without consuming the stored weak count.
    let raw = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Mutex<PreviewInner>;
    if raw.is_null() {
        return None;
    }
    unsafe {
        let weak = Weak::from_raw(raw);
        let upgraded = weak.upgrade();
        let _ = Weak::into_raw(weak);
        upgraded
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let res = catch_unwind(AssertUnwindSafe(|| match msg {
        WM_NCCREATE => {
            // SAFETY: `lparam` points to `CREATESTRUCTW` whose `lpCreateParams` is our stack slot
            // from `DoPreview`.
            unsafe {
                let cs = lparam.0 as *const CREATESTRUCTW;
                if !cs.is_null() && !(*cs).lpCreateParams.is_null() {
                    let slot = &mut *((*cs).lpCreateParams as *mut Option<*const Mutex<PreviewInner>>);
                    if let Some(weak_ptr) = slot.take() {
                        SetWindowLongPtrW(hwnd, GWLP_USERDATA, weak_ptr as isize);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_NCDESTROY => {
            // SAFETY: reclaims the `Weak` stored in `WM_NCCREATE` exactly once.
            unsafe {
                let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const Mutex<PreviewInner>;
                if !raw.is_null() {
                    let weak = Weak::from_raw(raw);
                    if let Some(inner) = weak.upgrade()
                        && let Ok(mut st) = inner.lock()
                        && st.hwnd == RawHwnd::from_hwnd(hwnd)
                    {
                        st.hwnd = RawHwnd::default();
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_GETDLGCODE => LRESULT(DLGC_WANTARROWS as isize),
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if let Some(inner) = state_from_hwnd(hwnd) {
                let changed = inner.lock().is_ok_and(|mut st| st.session.set_viewport(w, h));
                if changed {
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED_AFTERPARENT => {
            let dpi = query_dpi(hwnd);
            if let Some(inner) = state_from_hwnd(hwnd) {
                let changed = inner.lock().is_ok_and(|mut st| st.session.set_dpi(dpi));
                if changed {
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            // SAFETY: no mutex is held.
            let _ = unsafe { SetFocus(Some(hwnd)) };
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            if let Some(inner) = state_from_hwnd(hwnd) {
                let changed = inner.lock().is_ok_and(|mut st| {
                    st.session.toolbar_hit_test(x, y).is_some_and(|b| st.session.apply_button(b))
                });
                if changed {
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let ctrl = (wparam.0 & 0x0008) != 0; // MK_CONTROL
            if let Some(inner) = state_from_hwnd(hwnd) {
                let changed = inner.lock().is_ok_and(|mut st| st.session.wheel_scroll(delta, ctrl));
                if changed {
                    invalidate(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if let Some(action) = key_to_action(wparam.0 as u16, ctrl_down())
                && let Some(inner) = state_from_hwnd(hwnd)
            {
                let changed = inner.lock().is_ok_and(|mut st| st.session.apply(action));
                if changed {
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            // SAFETY: default handling for unhandled keys.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT => {
            if let Some(inner) = state_from_hwnd(hwnd) {
                paint_window(hwnd, &inner);
            } else {
                let _ = PaintGuard::begin(hwnd);
            }
            LRESULT(0)
        }
        // SAFETY: forward all other messages to the default window procedure.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }));
    res.unwrap_or(LRESULT(0))
}
