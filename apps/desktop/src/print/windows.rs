//! Windows: the system's print dialog, and the job drawn into the printer by our renderer.
//!
//! Windows gives an app no way to hand a PDF to its spooler: a job is GDI or XPS drawing. So the
//! print-ready PDF (`reader_ops::print`, the dialog's pages laid out on its paper by core's
//! `place`) is rendered by our renderer a band at a time at the printer's resolution (at most
//! 600 dpi, 150 for a document that allows only low quality; in grey when the printer is set to
//! black and white). Each band goes into the job as a PNG on an XPS page (`modern.rs`), or with
//! the classic dialog to the printer's device context with StretchDIBits, as Chrome's and
//! SumatraPDF's classic paths do. Every driver prints bitmaps the same way, so the page looks as
//! it does on screen.
//!
//! The dialog is Windows 11's (`modern.rs`), which previews our pages and takes them as XPS. Where
//! it can't show, it's the classic `PrintDlgEx` and GDI. Both run on a thread of their own,
//! parented to the window, so the window keeps drawing. With the classic one the driver applies
//! copies and collation (`PD_USEDEVMODECOPIESANDCOLLATE`), two-sided, the tray and colour from the
//! dialog's DEVMODE; we apply the pages and the layout.

mod modern;

use super::{Event, Events, Failure, Job, PrintPath};
use reader_core::{CancelToken, Document};
use reader_i18n::t;
use reader_ops::print::spool::SpoolErrorKind;
use reader_ops::print::spool::windows::{MAX_DPI, paper_from_dc, spool_document_to_dc};
use reader_ops::print::{LOW_QUALITY_DPI, PrintOptions, PrintPermission};
use rune::raw_window_handle::RawWindowHandle;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{HGLOBAL, HWND};
use windows_sys::Win32::Graphics::Gdi::{DM_COLOR, DM_ORIENTATION, DMCOLOR_MONOCHROME, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DEVMODEW, DeleteDC, HDC};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::Controls::Dialogs::{
    PD_CURRENTPAGE, PD_NOSELECTION, PD_PAGENUMS, PD_RESULT_PRINT, PD_RETURNDC, PD_SELECTION, PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGEXW, PRINTPAGERANGE,
    PD_RETURNDEFAULT, PRINTDLGW, PrintDlgW, PrintDlgExW, START_PAGE_GENERAL,
};

/// The dialog's last printer and its settings (DEVMODE, DEVNAMES), offered again next time.
static LAST: Mutex<(usize, usize)> = Mutex::new((0, 0));

pub struct Dialog;

/// Ensures the app's busy flag is always released even if the print thread unwinds.
struct DoneGuard {
    events: Option<Events>,
}

impl DoneGuard {
    fn finish(mut self, event: Event) {
        if let Some(events) = self.events.take() {
            events.send(event);
        }
    }
}

impl Drop for DoneGuard {
    fn drop(&mut self) {
        if let Some(events) = self.events.take() {
            events.send(Event::Done);
        }
    }
}

impl PrintPath for Dialog {
    fn print(&self, job: Job, window: Option<&rune::WindowHandle>, events: Events) {
        let owner = window.and_then(|w| w.with_raw_handle(|h| match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        }).ok().flatten()).unwrap_or(0);
        let path = job.path.clone();
        let err_path = path.clone();
        let ev_err = events.clone();
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    // SAFETY: pairs with a successful `CoInitializeEx` on this thread after all
                    // COM objects created in `run` have been dropped.
                    #[allow(unsafe_code)]
                    unsafe {
                        CoUninitialize();
                    }
                }
            }
        }
        let spawn = std::thread::Builder::new().name("print-dialog".into()).spawn(move || {
            let guard = DoneGuard { events: Some(events) };
            // The dialog and the drivers' own pages want a single-threaded apartment.
            // SAFETY: initialises COM for this thread only, which ends with the job.
            #[allow(unsafe_code)]
            let com_hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            let _com = ComGuard(com_hr >= 0);
            let e = match run(job, owner) {
                Ok(()) => Event::Done,
                Err(e) => Event::Failed(Failure::new(t::print_failed(), e, &path)),
            };
            guard.finish(e);
        });
        if let Err(e) = spawn {
            ev_err.send(Event::Failed(Failure::new(t::print_failed(), e.to_string(), &err_path)));
        }
    }
}

/// Where the job goes: the printer's device context, its pages, and whether it prints in grey.
struct Target {
    dc: HDC,
    can_choose: bool,
    pages: Vec<usize>,
    grey: bool,
}

fn run(mut job: Job, owner: isize) -> Result<(), String> {
    match modern::show(job, owner) {
        modern::Shown::Done(r) => return r,
        modern::Shown::Unavailable(j, why) => {
            tracing::warn!("printing: modern Windows print dialog unavailable ({why}); falling back to classic dialog");
            super::trace(&format!("print: no Windows 11 dialog ({why}), the classic one"));
            job = *j;
        }
    }
    let Some(target) = dialog(&job, owner)? else {
        super::trace("print dialog cancelled");
        return Ok(());
    };
    let r = draw(&job, &target);
    // SAFETY: the device context the dialog made, not used after this.
    #[allow(unsafe_code)]
    unsafe {
        DeleteDC(target.dc)
    };
    r
}

/// The print dialog over the window: `None` when it's cancelled.
#[allow(unsafe_code)]
fn dialog(job: &Job, owner: isize) -> Result<Option<Target>, String> {
    let n = job.doc.page_count().max(1);
    let mut ranges = [PRINTPAGERANGE { nFromPage: 0, nToPage: 0 }; 32];
    let (mut mode, mut names) = *LAST.lock().unwrap();
    if mode == 0 && names == 0 {
        // Ask for the driver's own DEVMODE (including its private tail) without
        // showing a dialog. Never change printer defaults or reset the returned DC.
        let mut defaults = PRINTDLGW { lStructSize: size_of::<PRINTDLGW>() as u32, Flags: PD_RETURNDEFAULT, ..Default::default() };
        // SAFETY: empty input handles; on success the caller owns both returned handles.
        if unsafe { PrintDlgW(&mut defaults) } != 0 {
            mode = defaults.hDevMode as usize;
            names = defaults.hDevNames as usize;
            *LAST.lock().unwrap() = (mode, names);
        }
    }
    driver_settings(mode as HGLOBAL, Some(job.layout.landscape));
    // SAFETY: an all-zero PRINTDLGEXW is its documented empty state; the fields set below.
    let mut pd: PRINTDLGEXW = unsafe { std::mem::zeroed() };
    pd.lStructSize = size_of::<PRINTDLGEXW>() as u32;
    pd.hwndOwner = owner as HWND;
    pd.hDevMode = mode as HGLOBAL;
    pd.hDevNames = names as HGLOBAL;
    // Two pages selected or more (`print::source`): the dialog offers Selection and starts on it.
    pd.Flags = PD_RETURNDC | PD_USEDEVMODECOPIESANDCOLLATE | if job.selected.is_empty() { PD_NOSELECTION } else { PD_SELECTION };
    pd.nMaxPageRanges = ranges.len() as u32;
    pd.lpPageRanges = ranges.as_mut_ptr();
    pd.nMinPage = 1;
    pd.nMaxPage = n as u32;
    pd.nCopies = 1;
    pd.nStartPage = START_PAGE_GENERAL;
    // SAFETY: `pd` and `ranges` outlive the call; the dialog is modal to `owner`.
    let hr = unsafe { PrintDlgExW(&mut pd) };
    if hr < 0 {
        // A failed dialog sets no result: the pair offered next time is left as it was, never
        // overwritten with handles the dialog didn't return.
        return Err(format!("the print dialog failed (0x{:08x})", hr as u32));
    }
    // The dialog may have replaced them: what it hands back is what's offered next time.
    *LAST.lock().unwrap() = (pd.hDevMode as usize, pd.hDevNames as usize);
    if pd.dwResultAction != PD_RESULT_PRINT {
        if !pd.hDC.is_null() {
            // SAFETY: the dialog's device context, unused.
            unsafe { DeleteDC(pd.hDC) };
        }
        return Ok(None);
    }
    let pages = if pd.Flags & PD_PAGENUMS != 0 {
        ranges[..pd.nPageRanges as usize].iter().flat_map(|r| (r.nFromPage.max(1) as usize - 1)..(r.nToPage as usize).min(n)).collect()
    } else if pd.Flags & PD_CURRENTPAGE != 0 {
        vec![job.current.min(n - 1)]
    } else if pd.Flags & PD_SELECTION != 0 {
        job.selected.clone()
    } else {
        (0..n).collect()
    };
    // The person can switch printers in the dialog. Only the returned
    // DEVMODE says whether the final printer offered an orientation choice.
    let (can_choose, grey) = driver_settings(pd.hDevMode, None);
    Ok(Some(Target { dc: pd.hDC, can_choose, pages, grey }))
}

/// Seed orientation only on input. Read orientation support and colour on output.
#[allow(unsafe_code)]
fn driver_settings(mode: HGLOBAL, seed: Option<bool>) -> (bool, bool) {
    if mode.is_null() {
        return (false, false);
    }
    // SAFETY: a printer DEVMODEW from the common dialog; access only while locked.
    unsafe {
        let dm = GlobalLock(mode).cast::<DEVMODEW>();
        if dm.is_null() {
            return (false, false);
        }
        let supported = (*dm).dmFields & DM_ORIENTATION != 0;
        if supported && let Some(landscape) = seed {
            (*dm).Anonymous1.Anonymous1.dmOrientation = if landscape { DMORIENT_LANDSCAPE } else { DMORIENT_PORTRAIT } as i16;
        }
        let grey = (*dm).dmFields & DM_COLOR != 0 && (*dm).dmColor == DMCOLOR_MONOCHROME;
        GlobalUnlock(mode);
        (supported, grey)
    }
}

/// Lay the pages out on the printer's paper, write the print-ready PDF and draw its sheets.
#[allow(unsafe_code)]
fn draw(job: &Job, target: &Target) -> Result<(), String> {
    let dc = target.dc;
    // SAFETY: a printer's device context.
    let (base_sheet, printer_dpi) = unsafe { paper_from_dc(dc) };
    let sheet = job.layout.sheet(base_sheet, target.can_choose);
    let options = PrintOptions { pages: target.pages.clone(), markups: true, sheet: Some(sheet), as_image: None, drawn_by_us: true };
    let low = job.permission == PrintPermission::LowQuality;
    let dpi = printer_dpi.min(if low { LOW_QUALITY_DPI } else { MAX_DPI });
    super::trace(&format!(
        "print job: {} pages on {:.0}x{:.0} pt at {dpi} dpi (printer {printer_dpi} dpi, margins {:?}){}",
        options.pages.len(),
        sheet.width,
        sheet.height,
        sheet.margins.map(|m| m.round()),
        if target.grey { ", grey" } else { "" }
    ));
    let handoff = super::prepare(&job.doc, &options)?;
    let r = Document::open(handoff.path()).map_err(|e| reader_log::chain(&e)).and_then(|sheets| {
        let t0 = rune::time::now();
        let cancel = CancelToken::new();
        // SAFETY: a printer's device context, inside StartDoc and EndDoc.
        let res = unsafe { spool_document_to_dc(dc, &sheets, &job.title, dpi, target.grey, 1, &cancel) };
        let pages = sheets.page_count();
        drop(sheets);
        match res {
            Ok(res) => {
                super::trace(&format!(
                    "print job spooled: {pages} sheets in {:.1} ms (rendering {:.0} ms, to the driver {:.0} ms, the driver's pages {:.0} ms)",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    res.spent_ms[0],
                    res.spent_ms[1],
                    res.spent_ms[2]
                ));
                Ok(())
            }
            // Microsoft Print to PDF's "Save as" cancelled is a cancelled job, not a failure.
            Err(e) if e.kind == SpoolErrorKind::Cancelled => Ok(()),
            Err(e) if e.kind == SpoolErrorKind::IncompleteRender => Err(t::page_incomplete().into()),
            Err(e) => Err(e.message),
        }
    });
    // The sheets' file is mapped while it's open: closed first, then removed.
    handoff.done();
    r
}
