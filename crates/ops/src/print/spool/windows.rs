//! Windows spooling: capabilities from the driver, a patched `DEVMODEW`, and the job drawn into
//! the printer's device context with GDI.
//!
//! Shared by the CLI and the desktop app: the desktop's classic dialog can call
//! [`spool_document_to_dc`] and [`paper_from_dc`] with its own DC.

use crate::edit::EditDoc;
use crate::print::spool::devmode::{self, DevModePatch};
use crate::print::spool::devmode::plan_devmode;
use crate::print::spool::{
    ColorMode, PaperInfo, PrinterInfo, PrinterTarget, SpoolError, SpoolOptions, SpoolReceipt, TrayInfo, from_reader_error, paper_label,
    resolve_paper, resolve_tray,
};
use crate::print::{LOW_QUALITY_DPI, PrintOptions, PrintPermission, PrintReport, Sheet};
use reader_core::{CancelToken, Document, PixelRect, RenderRequest};
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PRINTER_NAME, GetLastError, POINT, SetLastError};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDCW, DIB_RGB_COLORS, DM_COLOR, DM_COPIES, DM_DEFAULTSOURCE, DM_DUPLEX, DM_IN_BUFFER, DM_ORIENTATION, DM_OUT_BUFFER,
    DM_PAPERLENGTH, DM_PAPERSIZE, DM_PAPERWIDTH, DMPAPER_USER, DMCOLOR_COLOR, DMCOLOR_MONOCHROME, DMDUP_HORIZONTAL, DMDUP_SIMPLEX, DMDUP_VERTICAL, DMORIENT_LANDSCAPE,
    DMORIENT_PORTRAIT, DEVMODEW, DeleteDC, GDI_ERROR, GetDeviceCaps, HALFTONE, HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY,
    PHYSICALWIDTH, RGBQUAD, SRCCOPY, SetBrushOrgEx, SetStretchBltMode, StretchDIBits, VERTRES,
};
use windows_sys::Win32::Graphics::Printing::{
    ClosePrinter, DocumentPropertiesW, EnumPrintersW, GetDefaultPrinterW, GetPrinterW, OpenPrinterW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_HANDLE,
    PRINTER_INFO_5W,
};
use windows_sys::Win32::Storage::Xps::{
    AbortDoc, DC_BINNAMES, DC_BINS, DC_COLORDEVICE, DC_COPIES, DC_DUPLEX, DC_PAPERNAMES, DC_PAPERS, DC_PAPERSIZE, DOCINFOW, DeviceCapabilitiesW, EndDoc, EndPage, StartDocW,
    StartPage,
};

/// The most the printer gets: past it a bitmap only grows the spool (A4 at 600 dpi is 35 Mpx).
pub const MAX_DPI: f32 = 600.0;
/// Pixels rendered and sent at once.
const BAND_BYTES: usize = 16 << 20;
const MAX_CAP_COUNT: i32 = 4096;
const MAX_NAME_UNITS: usize = 32768;
const IDOK: i32 = 1;

const _: () = assert!(core::mem::align_of::<DEVMODEW>() <= 8);
const _: () = assert!(core::mem::align_of::<PRINTER_INFO_5W>() <= 8);
const _: () = assert!(core::mem::align_of::<POINT>() <= 8);

// The pure plan's constants must match the Win32 headers, or a Windows compile stops here.
const _: () = assert!(devmode::DM_ORIENTATION == DM_ORIENTATION);
const _: () = assert!(devmode::DM_PAPERSIZE == DM_PAPERSIZE);
const _: () = assert!(devmode::DM_PAPERLENGTH == DM_PAPERLENGTH);
const _: () = assert!(devmode::DM_PAPERWIDTH == DM_PAPERWIDTH);
const _: () = assert!(devmode::DM_COPIES == DM_COPIES);
const _: () = assert!(devmode::DM_DEFAULTSOURCE == DM_DEFAULTSOURCE);
const _: () = assert!(devmode::DM_COLOR == DM_COLOR);
const _: () = assert!(devmode::DM_DUPLEX == DM_DUPLEX);
const _: () = assert!(devmode::DMPAPER_USER == DMPAPER_USER);
const _: () = assert!(devmode::DMORIENT_PORTRAIT == DMORIENT_PORTRAIT);
const _: () = assert!(devmode::DMORIENT_LANDSCAPE == DMORIENT_LANDSCAPE);
const _: () = assert!(devmode::DMCOLOR_MONOCHROME == DMCOLOR_MONOCHROME);
const _: () = assert!(devmode::DMCOLOR_COLOR == DMCOLOR_COLOR);
const _: () = assert!(devmode::DMDUP_SIMPLEX == DMDUP_SIMPLEX);
const _: () = assert!(devmode::DMDUP_VERTICAL == DMDUP_VERTICAL);
const _: () = assert!(devmode::DMDUP_HORIZONTAL == DMDUP_HORIZONTAL);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn from_wide_bounded(ptr: *const u16, max: usize) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the caller's buffer holds at most `max` UTF-16 units; we stop at the first NUL.
    #[allow(unsafe_code)]
    unsafe {
        while len < max && *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn decode_units(units: &[u16]) -> String {
    let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..len])
}

/// A zeroed byte buffer aligned to 8 bytes, for Win32 structures and their trailing data.
struct AlignedBuf(Vec<u64>);

impl AlignedBuf {
    fn new(bytes: usize) -> Self {
        AlignedBuf(vec![0u64; bytes.div_ceil(8)])
    }
    fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr().cast()
    }
    fn as_mut_ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn byte_len(&self) -> usize {
        self.0.len().saturating_mul(8)
    }
}

struct PrinterGuard(PRINTER_HANDLE);

impl Drop for PrinterGuard {
    fn drop(&mut self) {
        if !self.0.Value.is_null() {
            // SAFETY: a handle returned by a successful OpenPrinterW, closed once.
            #[allow(unsafe_code)]
            unsafe {
                ClosePrinter(self.0);
            }
        }
    }
}

struct DcGuard(HDC);

impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a device context created by CreateDCW, deleted once.
            #[allow(unsafe_code)]
            unsafe {
                DeleteDC(self.0);
            }
        }
    }
}

struct DocGuard {
    dc: HDC,
    active: bool,
}

impl DocGuard {
    fn end(mut self) -> std::result::Result<(), SpoolError> {
        self.active = false;
        // SAFETY: StartDocW began this document and it hasn't been ended.
        #[allow(unsafe_code)]
        let (ok, err) = unsafe {
            SetLastError(0);
            let r = EndDoc(self.dc);
            (r, GetLastError())
        };
        if ok > 0 {
            Ok(())
        } else if err == 0 {
            Err(SpoolError::failed("the printer couldn't finish the job"))
        } else {
            Err(SpoolError::failed(format!("the printer couldn't finish the job ({err})")))
        }
    }
}

impl Drop for DocGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: StartDocW began this document and it wasn't ended.
            #[allow(unsafe_code)]
            unsafe {
                AbortDoc(self.dc);
            }
        }
    }
}

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn open_printer(name: &str) -> std::result::Result<PrinterGuard, SpoolError> {
    let name_w = wide(name);
    let mut handle = PRINTER_HANDLE::default();
    // SAFETY: `name_w` is NUL-terminated and outlives the call; `handle` is written on success.
    #[allow(unsafe_code)]
    let (ok, err) = unsafe {
        SetLastError(0);
        let ok = OpenPrinterW(name_w.as_ptr(), &mut handle, std::ptr::null());
        (ok, GetLastError())
    };
    if ok == 0 || handle.Value.is_null() {
        return Err(if err == ERROR_INVALID_PRINTER_NAME || err == ERROR_FILE_NOT_FOUND {
            SpoolError::not_found(format!("printer `{name}` was not found"))
        } else {
            SpoolError::failed(format!("could not open printer `{name}` ({err})"))
        });
    }
    Ok(PrinterGuard(handle))
}

fn get_printer_port(handle: &PrinterGuard, name: &str) -> std::result::Result<String, SpoolError> {
    let mut needed = 0u32;
    // SAFETY: queries the required buffer size for level 5 of an opened printer.
    #[allow(unsafe_code)]
    let (ok, err) = unsafe {
        SetLastError(0);
        let ok = GetPrinterW(handle.0, 5, std::ptr::null_mut(), 0, &mut needed);
        (ok, GetLastError())
    };
    if ok == 0 && err != ERROR_INSUFFICIENT_BUFFER {
        return Err(SpoolError::failed(format!("could not read printer `{name}` ({err})")));
    }
    if needed == 0 {
        return Ok(String::new());
    }
    for _ in 0..2 {
        let mut buf = AlignedBuf::new(needed as usize);
        let mut got = 0u32;
        // SAFETY: `buf` holds `needed` bytes; the printer writes a PRINTER_INFO_5W and strings.
        #[allow(unsafe_code)]
        let (ok2, err2) = unsafe {
            SetLastError(0);
            let ok2 = GetPrinterW(handle.0, 5, buf.as_mut_ptr(), needed, &mut got);
            (ok2, GetLastError())
        };
        if ok2 == 0 {
            if err2 == ERROR_INSUFFICIENT_BUFFER && got > needed {
                needed = got;
                continue;
            }
            if err2 == ERROR_INSUFFICIENT_BUFFER {
                needed = got.max(needed.saturating_add(4096));
                continue;
            }
            return Err(SpoolError::failed(format!("could not read printer `{name}` ({err2})")));
        }
        if buf.byte_len() < core::mem::size_of::<PRINTER_INFO_5W>() {
            return Err(SpoolError::failed(format!("printer `{name}` returned a short info buffer")));
        }
        // SAFETY: `buf` is 8-byte aligned (PRINTER_INFO_5W needs at most 8) and big enough; the
        // port string points inside `buf`, which outlives this read.
        #[allow(unsafe_code)]
        let port = unsafe {
            let info = buf.as_ptr().cast::<PRINTER_INFO_5W>();
            let ptr = (*info).pPortName;
            from_wide_bounded(ptr, MAX_NAME_UNITS)
        };
        return Ok(port);
    }
    Err(SpoolError::failed(format!("could not read printer `{name}`")))
}

fn enum_printers() -> std::result::Result<Vec<(String, String)>, SpoolError> {
    let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
    let mut needed = 0u32;
    let mut returned = 0u32;
    // SAFETY: sizing call with a null buffer and valid out pointers.
    #[allow(unsafe_code)]
    let (ok, err) = unsafe {
        SetLastError(0);
        let ok = EnumPrintersW(flags, std::ptr::null(), 5, std::ptr::null_mut(), 0, &mut needed, &mut returned);
        (ok, GetLastError())
    };
    if ok == 0 && err != ERROR_INSUFFICIENT_BUFFER {
        return Err(SpoolError::failed(format!("could not list printers ({err})")));
    }
    if needed == 0 {
        return Ok(Vec::new());
    }
    let mut size = needed;
    for _ in 0..3 {
        let mut buf = AlignedBuf::new(size as usize);
        let mut got = 0u32;
        let mut need_more = 0u32;
        // SAFETY: `buf` holds `size` bytes for EnumPrintersW to fill.
        #[allow(unsafe_code)]
        let (ok2, err2) = unsafe {
            SetLastError(0);
            let ok2 = EnumPrintersW(flags, std::ptr::null(), 5, buf.as_mut_ptr(), size, &mut need_more, &mut got);
            (ok2, GetLastError())
        };
        if ok2 == 0 {
            if err2 == ERROR_INSUFFICIENT_BUFFER && need_more > size {
                size = need_more;
                continue;
            }
            return Err(SpoolError::failed(format!("could not list printers ({err2})")));
        }
        let bytes = (got as usize)
            .checked_mul(core::mem::size_of::<PRINTER_INFO_5W>())
            .ok_or_else(|| SpoolError::failed("the printer list is too large"))?;
        if bytes > buf.byte_len() {
            return Err(SpoolError::failed("the printer list didn't fit its buffer"));
        }
        // SAFETY: `buf` is 8-byte aligned and holds `got` PRINTER_INFO_5W entries; each name and
        // port points inside `buf`, which outlives the reads.
        #[allow(unsafe_code)]
        let entries: Vec<(String, String)> = unsafe {
            let infos = std::slice::from_raw_parts(buf.as_ptr().cast::<PRINTER_INFO_5W>(), got as usize);
            infos
                .iter()
                .filter_map(|info| {
                    let name = from_wide_bounded(info.pPrinterName, MAX_NAME_UNITS);
                    if name.is_empty() {
                        None
                    } else {
                        Some((name, from_wide_bounded(info.pPortName, MAX_NAME_UNITS)))
                    }
                })
                .collect()
        };
        return Ok(entries);
    }
    Err(SpoolError::failed("the printer list kept changing while it was read"))
}

fn default_printer_w() -> std::result::Result<Option<String>, SpoolError> {
    let mut len = 0u32;
    // SAFETY: sizing call for GetDefaultPrinterW.
    #[allow(unsafe_code)]
    let (ok, err) = unsafe {
        SetLastError(0);
        let ok = GetDefaultPrinterW(std::ptr::null_mut(), &mut len);
        (ok, GetLastError())
    };
    if ok == 0 {
        if err == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if err != ERROR_INSUFFICIENT_BUFFER {
            return Err(SpoolError::failed(format!("could not read the default printer ({err})")));
        }
    }
    if len == 0 {
        return Ok(None);
    }
    let mut size = len;
    for _ in 0..2 {
        let mut buf = vec![0u16; size as usize];
        let mut cap = size;
        // SAFETY: `buf` holds `size` UTF-16 units for GetDefaultPrinterW to fill.
        #[allow(unsafe_code)]
        let (ok2, err2) = unsafe {
            SetLastError(0);
            let ok2 = GetDefaultPrinterW(buf.as_mut_ptr(), &mut cap);
            (ok2, GetLastError())
        };
        if ok2 != 0 {
            let name = decode_units(&buf);
            return Ok((!name.is_empty()).then_some(name));
        }
        if err2 == ERROR_INSUFFICIENT_BUFFER && cap > size {
            size = cap;
            continue;
        }
        if err2 == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        return Err(SpoolError::failed(format!("could not read the default printer ({err2})")));
    }
    Err(SpoolError::failed("could not read the default printer"))
}

#[derive(Default)]
struct Caps {
    papers: Vec<PaperInfo>,
    trays: Vec<TrayInfo>,
    duplex: Option<bool>,
    color: Option<bool>,
    max_copies: i32,
}

fn cap_count(name_w: &[u16], port_w: &[u16], cap: u16) -> Option<usize> {
    // SAFETY: both strings are NUL-terminated; a null output asks for the count.
    #[allow(unsafe_code)]
    let n = unsafe { DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), cap, std::ptr::null_mut(), std::ptr::null()) };
    if n <= 0 || n > MAX_CAP_COUNT {
        None
    } else {
        Some(n as usize)
    }
}

fn cap_u16(name_w: &[u16], port_w: &[u16], cap: u16) -> Vec<u16> {
    let Some(count) = cap_count(name_w, port_w, cap) else { return Vec::new() };
    let mut buf = vec![0u16; count];
    // SAFETY: `buf` holds `count` u16 slots as DC_PAPERS/DC_BINS expect.
    #[allow(unsafe_code)]
    let got = unsafe { DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), cap, buf.as_mut_ptr(), std::ptr::null()) };
    if got < 0 {
        return Vec::new();
    }
    let n = (got as usize).min(count);
    buf.truncate(n);
    buf
}

fn cap_strings(name_w: &[u16], port_w: &[u16], cap: u16, width: usize) -> Vec<String> {
    let Some(count) = cap_count(name_w, port_w, cap) else { return Vec::new() };
    let Some(total) = count.checked_mul(width) else { return Vec::new() };
    if total > (MAX_CAP_COUNT as usize) * 64 {
        return Vec::new();
    }
    let mut buf = vec![0u16; total];
    // SAFETY: `buf` holds `count` fixed-width name entries.
    #[allow(unsafe_code)]
    let got = unsafe { DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), cap, buf.as_mut_ptr(), std::ptr::null()) };
    if got < 0 {
        return Vec::new();
    }
    let n = (got as usize).min(count);
    buf.chunks_exact(width).take(n).map(decode_units).collect()
}

fn cap_points(name_w: &[u16], port_w: &[u16]) -> Vec<(f64, f64)> {
    let Some(count) = cap_count(name_w, port_w, DC_PAPERSIZE) else { return Vec::new() };
    let mut buf = vec![POINT { x: 0, y: 0 }; count];
    // SAFETY: `buf` is a properly aligned array of POINT for DC_PAPERSIZE.
    #[allow(unsafe_code)]
    let got = unsafe { DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), DC_PAPERSIZE, buf.as_mut_ptr().cast::<u16>(), std::ptr::null()) };
    if got < 0 {
        return Vec::new();
    }
    let n = (got as usize).min(count);
    buf.truncate(n);
    buf.into_iter()
        .map(|p| (p.x as f64 * 72.0 / 254.0, p.y as f64 * 72.0 / 254.0))
        .collect()
}

fn query_capabilities(name_w: &[u16], port_w: &[u16]) -> Caps {
    let paper_ids = cap_u16(name_w, port_w, DC_PAPERS);
    let paper_names = cap_strings(name_w, port_w, DC_PAPERNAMES, 64);
    let paper_sizes = cap_points(name_w, port_w);
    let paper_count = paper_ids.len().max(paper_names.len()).max(paper_sizes.len());
    let mut papers = Vec::new();
    for i in 0..paper_count {
        let name = paper_names
            .get(i)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| paper_ids.get(i).map(|id| format!("Paper {id}")));
        let Some(name) = name else { continue };
        let id = paper_ids.get(i).map(|v| *v as u32);
        let (width_pt, height_pt) = match paper_sizes.get(i) {
            Some((w, h)) if *w > 0.0 && *h > 0.0 => (Some(*w), Some(*h)),
            _ => (None, None),
        };
        papers.push(PaperInfo { name, id, width_pt, height_pt, is_default: false });
    }

    let bin_ids = cap_u16(name_w, port_w, DC_BINS);
    let bin_names = cap_strings(name_w, port_w, DC_BINNAMES, 24);
    let bin_count = bin_ids.len().max(bin_names.len());
    let mut trays = Vec::new();
    for i in 0..bin_count {
        let name = bin_names
            .get(i)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| bin_ids.get(i).map(|id| format!("Slot {id}")));
        let Some(name) = name else { continue };
        let id = bin_ids.get(i).map(|v| *v as u32);
        trays.push(TrayInfo { name, id, is_default: false });
    }

    // SAFETY: both strings are NUL-terminated; DC_DUPLEX and DC_COLORDEVICE report 1 or 0.
    #[allow(unsafe_code)]
    let (duplex_n, color_n, copies_n) = unsafe {
        let duplex = DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), DC_DUPLEX, std::ptr::null_mut(), std::ptr::null());
        let color = DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), DC_COLORDEVICE, std::ptr::null_mut(), std::ptr::null());
        let copies = DeviceCapabilitiesW(name_w.as_ptr(), port_w.as_ptr(), DC_COPIES, std::ptr::null_mut(), std::ptr::null());
        (duplex, color, copies)
    };
    Caps {
        papers,
        trays,
        duplex: (duplex_n >= 0).then_some(duplex_n == 1),
        color: (color_n >= 0).then_some(color_n == 1),
        max_copies: copies_n.max(0),
    }
}

struct BuiltDevMode {
    dm: AlignedBuf,
    accepted_copies: i16,
    has_dm_copies: bool,
    is_grey: bool,
}

fn build_devmode(handle: &PrinterGuard, name_w: &[u16], patch: &DevModePatch) -> std::result::Result<BuiltDevMode, SpoolError> {
    // SAFETY: a null output asks DocumentPropertiesW for the DEVMODE size; the handle is open.
    #[allow(unsafe_code)]
    let needed = unsafe { DocumentPropertiesW(std::ptr::null_mut(), handle.0, name_w.as_ptr(), std::ptr::null_mut(), std::ptr::null(), 0) };
    if needed < core::mem::size_of::<DEVMODEW>() as i32 || needed > (1 << 20) {
        return Err(SpoolError::failed(format!("the printer returned an invalid DEVMODE size ({needed})")));
    }
    let mut dm_in = AlignedBuf::new(needed as usize);
    let mut dm_out = AlignedBuf::new(needed as usize);
    // SAFETY: both buffers hold `needed` bytes and are 8-byte aligned (DEVMODEW needs <= 8).
    #[allow(unsafe_code)]
    let ok = unsafe {
        DocumentPropertiesW(
            std::ptr::null_mut(),
            handle.0,
            name_w.as_ptr(),
            dm_in.as_mut_ptr().cast::<DEVMODEW>(),
            std::ptr::null(),
            DM_OUT_BUFFER,
        )
    };
    if ok != IDOK {
        return Err(SpoolError::failed(format!("the printer couldn't read its settings ({ok})")));
    }
    let required = core::mem::offset_of!(DEVMODEW, dmDuplex) + core::mem::size_of::<i16>();
    // SAFETY: `dm_in` holds a DEVMODEW the driver just filled; reading its sizes and fields.
    #[allow(unsafe_code)]
    unsafe {
        let dm = dm_in.as_ptr().cast::<DEVMODEW>();
        let dm_size = (*dm).dmSize as usize;
        let extra = (*dm).dmDriverExtra as usize;
        if dm_size < required || dm_size.saturating_add(extra) > dm_in.byte_len() {
            return Err(SpoolError::failed("the printer returned a truncated DEVMODE"));
        }
    }
    // SAFETY: the DEVMODE size check above covers every field written here (all precede dmDuplex).
    #[allow(unsafe_code)]
    unsafe {
        let dm = dm_in.as_mut_ptr().cast::<DEVMODEW>();
        (*dm).dmFields = ((*dm).dmFields & !patch.clear_fields) | patch.set_fields;
        if let Some(v) = patch.orientation {
            (*dm).Anonymous1.Anonymous1.dmOrientation = v;
        }
        if let Some(v) = patch.paper_size {
            (*dm).Anonymous1.Anonymous1.dmPaperSize = v;
        }
        if let Some(v) = patch.paper_width_tenths_mm {
            (*dm).Anonymous1.Anonymous1.dmPaperWidth = v;
        }
        if let Some(v) = patch.paper_length_tenths_mm {
            (*dm).Anonymous1.Anonymous1.dmPaperLength = v;
        }
        (*dm).Anonymous1.Anonymous1.dmCopies = patch.copies;
        if let Some(v) = patch.default_source {
            (*dm).Anonymous1.Anonymous1.dmDefaultSource = v;
        }
        if let Some(v) = patch.color {
            (*dm).dmColor = v;
        }
        if let Some(v) = patch.duplex {
            (*dm).dmDuplex = v;
        }
    }
    // SAFETY: merges the patch over the driver's settings into `dm_out`.
    #[allow(unsafe_code)]
    let ok2 = unsafe {
        DocumentPropertiesW(
            std::ptr::null_mut(),
            handle.0,
            name_w.as_ptr(),
            dm_out.as_mut_ptr().cast::<DEVMODEW>(),
            dm_in.as_ptr().cast::<DEVMODEW>(),
            DM_IN_BUFFER | DM_OUT_BUFFER,
        )
    };
    if ok2 != IDOK {
        return Err(SpoolError::failed(format!("the printer rejected its settings ({ok2})")));
    }
    // SAFETY: `dm_out` holds the merged DEVMODE; the size checks match the input's.
    #[allow(unsafe_code)]
    let (accepted_copies, has_dm_copies, is_grey) = unsafe {
        let dm = dm_out.as_ptr().cast::<DEVMODEW>();
        let dm_size = (*dm).dmSize as usize;
        let extra = (*dm).dmDriverExtra as usize;
        if dm_size < required || dm_size.saturating_add(extra) > dm_out.byte_len() {
            return Err(SpoolError::failed("the printer returned a truncated DEVMODE"));
        }
        let copies = (*dm).Anonymous1.Anonymous1.dmCopies;
        let has_copies = (*dm).dmFields & devmode::DM_COPIES != 0;
        let grey = (*dm).dmFields & devmode::DM_COLOR != 0 && (*dm).dmColor == devmode::DMCOLOR_MONOCHROME;
        (copies, has_copies, grey)
    };
    Ok(BuiltDevMode { dm: dm_out, accepted_copies, has_dm_copies, is_grey })
}

/// What GDI spooling a job did.
pub struct GdiSpoolResult {
    pub job_id: i32,
    pub pages: usize,
    pub spent_ms: [f64; 3],
}

/// The paper and resolution of a printer's device context: its sheet with the printable area's
/// margins, and its maximum logical resolution in dpi.
///
/// # Safety
///
/// `dc` must be a valid printer device context for the duration of the call.
#[allow(unsafe_code)]
pub unsafe fn paper_from_dc(dc: HDC) -> (Sheet, f32) {
    // SAFETY: the caller guarantees a valid printer DC.
    let cap = |i: u32| unsafe { GetDeviceCaps(dc, i as i32) };
    let (dpi_x, dpi_y) = (cap(LOGPIXELSX).max(1), cap(LOGPIXELSY).max(1));
    let (phys_w, phys_h) = (cap(PHYSICALWIDTH), cap(PHYSICALHEIGHT));
    let (off_x, off_y, res_w, res_h) = (cap(PHYSICALOFFSETX), cap(PHYSICALOFFSETY), cap(HORZRES), cap(VERTRES));
    let pt = |px: i32, dpi: i32| px as f64 * 72.0 / dpi as f64;
    let mut sheet = Sheet::new(pt(phys_w, dpi_x), pt(phys_h, dpi_y));
    sheet.margins = [pt(off_x, dpi_x), pt(off_y, dpi_y), pt(phys_w - off_x - res_w, dpi_x), pt(phys_h - off_y - res_h, dpi_y)];
    (sheet, dpi_x.max(dpi_y) as f32)
}

struct Device {
    dc: HDC,
    dpi: f32,
    paper: (i32, i32),
    offset: (i32, i32),
    grey: bool,
}

/// RGBA pixels as a top-down DIB: 32-bit BGRX, or 8-bit grey with a grey palette.
fn dib(rgba: &[u8], w: u32, h: u32, grey: bool) -> (Vec<u8>, BitmapInfoBuf) {
    let header = BITMAPINFOHEADER {
        biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32),
        biPlanes: 1,
        biBitCount: if grey { 8 } else { 32 },
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: if grey { 256 } else { 0 },
        biClrImportant: 0,
    };
    let mut colors = [RGBQUAD::default(); 256];
    if grey {
        for (i, c) in colors.iter_mut().enumerate() {
            let v = i as u8;
            *c = RGBQUAD { rgbBlue: v, rgbGreen: v, rgbRed: v, rgbReserved: 0 };
        }
    }
    let (px, _) = rgba.as_chunks::<4>();
    let bits = if grey {
        let stride = (w as usize).div_ceil(4) * 4;
        let mut out = vec![255u8; stride * h as usize];
        for (y, row) in px.chunks_exact(w as usize).enumerate() {
            for (x, p) in row.iter().enumerate() {
                // Rec. 709 luma, as the grey CPU render does.
                out[y * stride + x] = ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8) as u8;
            }
        }
        out
    } else {
        px.iter().flat_map(|p| [p[2], p[1], p[0], 0]).collect()
    };
    (bits, BitmapInfoBuf { header, colors })
}

#[repr(C)]
struct BitmapInfoBuf {
    header: BITMAPINFOHEADER,
    colors: [RGBQUAD; 256],
}

/// Rasteriser threads for a band: one render at a time, so all but one core (the window's).
fn threads() -> u16 {
    std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1)) as u16
}

fn sheet_page(sheets: &Document, i: usize, device: &Device, cancel: &CancelToken, spent: &mut [f64; 3]) -> std::result::Result<(), SpoolError> {
    let Device { dc, dpi, paper: phys, offset: off, grey } = *device;
    let scale = dpi / 72.0;
    let size = sheets.page_size(i).map_err(from_reader_error)?;
    let (w, h) = ((size.w * scale).round().max(1.0) as u32, (size.h * scale).round().max(1.0) as u32);
    let row_bytes = (w as usize).saturating_mul(4).max(1);
    let rows = ((BAND_BYTES / row_bytes).max(1) as u32).min(h);
    // SAFETY: a printer DC between StartDocW and EndDoc.
    #[allow(unsafe_code)]
    let started = unsafe { StartPage(dc) };
    if started <= 0 {
        return Err(SpoolError::failed("the printer refused a page"));
    }
    // SAFETY: a printer DC with a page open.
    #[allow(unsafe_code)]
    unsafe {
        SetStretchBltMode(dc, HALFTONE);
        SetBrushOrgEx(dc, 0, 0, std::ptr::null_mut());
    }
    let mut y = 0u32;
    while y < h {
        if cancel.is_cancelled() {
            return Err(SpoolError::cancelled("the print job was cancelled"));
        }
        let bh = rows.min(h - y);
        let t = std::time::Instant::now();
        let mut req = RenderRequest::page(i, scale).region(PixelRect::new(0, y, w, bh));
        req.threads = threads();
        let bmp = sheets.render_complete(&req, cancel).map_err(from_reader_error)?;
        let (bits, info) = dib(&bmp.data, bmp.width, bmp.height, grey);
        spent[0] += t.elapsed().as_secs_f64() * 1000.0;
        let t = std::time::Instant::now();
        let dy0 = (y as i64 * phys.1 as i64 / h as i64) as i32;
        let dy1 = ((y + bh) as i64 * phys.1 as i64 / h as i64) as i32;
        let info_ptr = std::ptr::addr_of!(info).cast::<BITMAPINFO>();
        // SAFETY: `bits` holds `bmp.height` rows as `info` describes; the page is open.
        #[allow(unsafe_code)]
        let n = unsafe {
            StretchDIBits(
                dc,
                -off.0,
                dy0 - off.1,
                phys.0,
                dy1 - dy0,
                0,
                0,
                bmp.width as i32,
                bmp.height as i32,
                bits.as_ptr().cast(),
                info_ptr,
                DIB_RGB_COLORS,
                SRCCOPY,
            )
        };
        if n == 0 || n == GDI_ERROR {
            return Err(SpoolError::failed("the printer took no pixels"));
        }
        spent[1] += t.elapsed().as_secs_f64() * 1000.0;
        y += bh;
    }
    let t = std::time::Instant::now();
    // SAFETY: the page StartPage began.
    #[allow(unsafe_code)]
    let ended = unsafe { EndPage(dc) };
    spent[2] += t.elapsed().as_secs_f64() * 1000.0;
    if ended <= 0 {
        return Err(SpoolError::failed("the printer refused a page"));
    }
    Ok(())
}

/// Draw a print-ready document's sheets into a printer's device context. `repeat_copies` draws
/// the sheets that many times (1 when the driver applies copies from its DEVMODE).
///
/// # Safety
///
/// `dc` must be a valid printer device context for the duration of the call.
#[allow(unsafe_code)]
pub unsafe fn spool_document_to_dc(
    dc: HDC,
    sheets: &Document,
    title: &str,
    dpi: f32,
    grey: bool,
    repeat_copies: u16,
    cancel: &CancelToken,
) -> std::result::Result<GdiSpoolResult, SpoolError> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(SpoolError::failed("the printer reported an invalid resolution"));
    }
    // SAFETY: the caller guarantees a valid printer DC.
    let cap = |i: u32| unsafe { GetDeviceCaps(dc, i as i32) };
    let phys_w = cap(PHYSICALWIDTH);
    let phys_h = cap(PHYSICALHEIGHT);
    let off_x = cap(PHYSICALOFFSETX);
    let off_y = cap(PHYSICALOFFSETY);
    if phys_w <= 0 || phys_h <= 0 {
        return Err(SpoolError::failed("the printer reported an invalid page size"));
    }
    let title = crate::print::spool::sanitize_title(title);
    let title_w = wide(&title);
    let doc_info = DOCINFOW {
        cbSize: core::mem::size_of::<DOCINFOW>() as i32,
        lpszDocName: title_w.as_ptr(),
        lpszOutput: std::ptr::null(),
        lpszDatatype: std::ptr::null(),
        fwType: 0,
    };
    // SAFETY: `doc_info` and its title outlive the call; the DC is valid.
    #[allow(unsafe_code)]
    let (job_id, err) = unsafe {
        SetLastError(0);
        let job = StartDocW(dc, &doc_info);
        (job, GetLastError())
    };
    if job_id <= 0 {
        return Err(if err == ERROR_CANCELLED {
            SpoolError::cancelled("the print job was cancelled")
        } else {
            SpoolError::failed(format!("the printer refused the job ({err})"))
        });
    }
    let guard = DocGuard { dc, active: true };
    let mut spent = [0.0f64; 3];
    let device = Device { dc, dpi, paper: (phys_w, phys_h), offset: (off_x, off_y), grey };
    let copies = repeat_copies.max(1);
    let count = sheets.page_count();
    for _ in 0..copies {
        for i in 0..count {
            if cancel.is_cancelled() {
                return Err(SpoolError::cancelled("the print job was cancelled"));
            }
            sheet_page(sheets, i, &device, cancel, &mut spent)?;
        }
    }
    guard.end()?;
    Ok(GdiSpoolResult { job_id, pages: count.saturating_mul(copies as usize), spent_ms: spent })
}

/// The printers Windows knows about (local and connected).
pub fn list_printers() -> std::result::Result<Vec<PrinterInfo>, SpoolError> {
    let default = default_printer_w()?;
    let mut out = Vec::new();
    for (name, port) in enum_printers()? {
        let name_w = wide(&name);
        let port_w = wide(&port);
        let caps = query_capabilities(&name_w, &port_w);
        out.push(PrinterInfo {
            is_default: default.as_deref() == Some(name.as_str()),
            name,
            status: None,
            duplex: caps.duplex,
            color: caps.color,
            papers: caps.papers,
            trays: caps.trays,
        });
    }
    Ok(out)
}

/// The default printer's name, if one is set.
pub fn default_printer() -> std::result::Result<Option<String>, SpoolError> {
    default_printer_w()
}

/// Build the print-ready PDF on the printer's paper and draw it through GDI.
pub fn submit_document(doc: &EditDoc, print_opts: &PrintOptions, spool_opts: &SpoolOptions) -> std::result::Result<(SpoolReceipt, PrintReport), SpoolError> {
    spool_opts.validate()?;
    let name = match &spool_opts.printer {
        PrinterTarget::Default => default_printer_w()?.ok_or_else(|| SpoolError::no_default_printer("no default printer is set"))?,
        PrinterTarget::Named(n) => n.trim().to_string(),
    };
    let name_w = wide(&name);
    let handle = open_printer(&name)?;
    let port = get_printer_port(&handle, &name)?;
    let port_w = wide(&port);
    let caps = query_capabilities(&name_w, &port_w);
    let resolved_paper = match &spool_opts.paper {
        Some(p) => Some(resolve_paper(p, &caps.papers)?),
        None => None,
    };
    let resolved_tray = match &spool_opts.tray {
        Some(t) => Some(resolve_tray(t, &caps.trays)?),
        None => None,
    };
    let patch = plan_devmode(spool_opts, resolved_paper.as_ref(), resolved_tray.as_ref())?;
    let mut built = build_devmode(&handle, &name_w, &patch)?;
    // Let the driver print the copies only when its merged DEVMODE kept exactly the requested
    // count and its capability list allows it. Otherwise force one copy in the DEVMODE and draw
    // the sheets repeatedly ourselves, so a driver that clamped or ignored dmCopies can never
    // over-print.
    let driver_copies = spool_opts.copies == 1
        || (built.has_dm_copies
            && built.accepted_copies == spool_opts.copies as i16
            && (caps.max_copies <= 0 || caps.max_copies >= spool_opts.copies as i32));
    let repeat_copies = if driver_copies {
        1
    } else {
        // SAFETY: `built.dm` holds a DEVMODE from build_devmode, large enough for dmCopies/dmFields.
        #[allow(unsafe_code)]
        unsafe {
            let dm = built.dm.as_mut_ptr().cast::<DEVMODEW>();
            (*dm).Anonymous1.Anonymous1.dmCopies = 1;
            (*dm).dmFields |= DM_COPIES;
        }
        spool_opts.copies
    };
    let driver = wide("WINSPOOL");
    // SAFETY: the strings and the built DEVMODE outlive the call; CreateDCW copies its settings.
    #[allow(unsafe_code)]
    let dc = unsafe {
        SetLastError(0);
        CreateDCW(driver.as_ptr(), name_w.as_ptr(), std::ptr::null(), built.dm.as_ptr().cast::<DEVMODEW>())
    };
    if dc.is_null() {
        // SAFETY: reading this call's last error.
        #[allow(unsafe_code)]
        let err = unsafe { GetLastError() };
        return Err(SpoolError::failed(format!("could not create a device context for printer `{name}` ({err})")));
    }
    let dc_guard = DcGuard(dc);
    let (mut sheet, printer_dpi) = unsafe { paper_from_dc(dc) };
    if !sheet.width.is_finite() || !sheet.height.is_finite() || sheet.width <= 0.0 || sheet.height <= 0.0 || !printer_dpi.is_finite() || printer_dpi <= 0.0 {
        return Err(SpoolError::failed("the printer reported an invalid page size"));
    }
    sheet.scale = spool_opts.scale;
    sheet.auto_rotate = spool_opts.auto_rotate;
    if let Some(m) = spool_opts.margins {
        sheet.margins = m;
    }
    let options = PrintOptions { sheet: Some(sheet), drawn_by_us: true, ..print_opts.clone() };
    let low = crate::print::permission(doc) == PrintPermission::LowQuality;
    let (tmp_path, tmp_file) = reader_core::private::create_in(&std::env::temp_dir(), "reader-spool-", ".pdf")
        .map_err(|e| SpoolError::failed(format!("could not create a temporary file: {e}")))?;
    drop(tmp_file);
    let temp = TempFile(tmp_path.clone());
    let report = crate::print::print_document(doc, &options, &tmp_path).map_err(from_reader_error)?;
    let dpi = printer_dpi.min(if low { LOW_QUALITY_DPI } else { MAX_DPI });
    let grey = built.is_grey || spool_opts.color == Some(ColorMode::Monochrome);
    let result = {
        let sheets = Document::open(&tmp_path).map_err(|e| SpoolError::failed(e.message))?;
        let cancel = CancelToken::new();
        let r = unsafe { spool_document_to_dc(dc, &sheets, &spool_opts.title, dpi, grey, repeat_copies, &cancel) };
        drop(sheets);
        r
    };
    drop(dc_guard);
    let res = result?;
    drop(temp);
    let receipt = SpoolReceipt {
        job_id: res.job_id.to_string(),
        printer: name,
        pages: report.pages,
        copies: spool_opts.copies,
        duplex: spool_opts.duplex,
        tray: resolved_tray.map(|t| t.name),
        color: spool_opts.color,
        paper: paper_label(resolved_paper.as_ref()),
    };
    Ok((receipt, report))
}
