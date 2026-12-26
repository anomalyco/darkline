//! Planning a Windows `DEVMODEW` patch: pure math so every target can verify it.
//!
//! The Windows spooler applies this patch to the driver's own `DEVMODEW` with
//! `DocumentPropertiesW`, so the driver keeps its private tail and every field we don't set.

use crate::print::spool::{ColorMode, Duplex, ResolvedPaper, ResolvedTray, SpoolError, SpoolOptions};

/// Win32 `DM_ORIENTATION`.
pub const DM_ORIENTATION: u32 = 1;
/// Win32 `DM_PAPERSIZE`.
pub const DM_PAPERSIZE: u32 = 2;
/// Win32 `DM_PAPERLENGTH`.
pub const DM_PAPERLENGTH: u32 = 4;
/// Win32 `DM_PAPERWIDTH`.
pub const DM_PAPERWIDTH: u32 = 8;
/// Win32 `DM_COPIES`.
pub const DM_COPIES: u32 = 256;
/// Win32 `DM_DEFAULTSOURCE`.
pub const DM_DEFAULTSOURCE: u32 = 512;
/// Win32 `DM_COLOR`.
pub const DM_COLOR: u32 = 2048;
/// Win32 `DM_DUPLEX`.
pub const DM_DUPLEX: u32 = 4096;
/// Win32 `DMPAPER_USER`.
pub const DMPAPER_USER: u32 = 256;
/// Win32 `DMORIENT_PORTRAIT`.
pub const DMORIENT_PORTRAIT: u32 = 1;
/// Win32 `DMORIENT_LANDSCAPE`.
pub const DMORIENT_LANDSCAPE: u32 = 2;
/// Win32 `DMCOLOR_MONOCHROME`.
pub const DMCOLOR_MONOCHROME: i16 = 1;
/// Win32 `DMCOLOR_COLOR`.
pub const DMCOLOR_COLOR: i16 = 2;
/// Win32 `DMDUP_SIMPLEX`.
pub const DMDUP_SIMPLEX: i16 = 1;
/// Win32 `DMDUP_VERTICAL`.
pub const DMDUP_VERTICAL: i16 = 2;
/// Win32 `DMDUP_HORIZONTAL`.
pub const DMDUP_HORIZONTAL: i16 = 3;

/// The `DEVMODEW` fields to change. Each set field gets its value; each cleared field is dropped
/// from `dmFields` so the driver falls back to its default for it (a standard paper id replaces
/// a previous custom width and length).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DevModePatch {
    pub set_fields: u32,
    pub clear_fields: u32,
    /// 1 = portrait, 2 = landscape.
    pub orientation: Option<i16>,
    pub paper_size: Option<i16>,
    pub paper_width_tenths_mm: Option<i16>,
    pub paper_length_tenths_mm: Option<i16>,
    pub copies: i16,
    pub default_source: Option<i16>,
    /// 1 = monochrome, 2 = color.
    pub color: Option<i16>,
    /// 1 = simplex, 2 = vertical (long edge), 3 = horizontal (short edge).
    pub duplex: Option<i16>,
}

/// Points to tenths of a millimetre, the unit `DEVMODEW` uses for custom paper.
pub fn pt_to_tenths_mm(pt: f64) -> std::result::Result<i16, SpoolError> {
    if !pt.is_finite() || pt <= 0.0 {
        return Err(SpoolError::invalid("the paper size must be a positive number of points"));
    }
    let v = (pt * 254.0 / 72.0).round();
    if !v.is_finite() || v < 1.0 || v > i16::MAX as f64 {
        return Err(SpoolError::invalid(format!("the paper size of {pt} points doesn't fit the printer's DEVMODE")));
    }
    Ok(v as i16)
}

/// Plan the `DEVMODEW` changes for `opts`, resolving paper and tray against the printer's
/// capabilities where they need the driver's numeric ids.
pub fn plan_devmode(opts: &SpoolOptions, paper: Option<&ResolvedPaper>, tray: Option<&ResolvedTray>) -> std::result::Result<DevModePatch, SpoolError> {
    opts.validate()?;
    let mut patch = DevModePatch { copies: opts.copies as i16, ..Default::default() };
    patch.set_fields |= DM_COPIES;

    if opts.landscape {
        patch.set_fields |= DM_ORIENTATION;
        patch.orientation = Some(DMORIENT_LANDSCAPE as i16);
    } else if paper.is_some() {
        patch.set_fields |= DM_ORIENTATION;
        patch.orientation = Some(DMORIENT_PORTRAIT as i16);
    }

    if let Some(paper) = paper {
        match paper {
            ResolvedPaper::Named { id: Some(id), .. } => {
                if *id < 1 || *id > i16::MAX as u32 {
                    return Err(SpoolError::invalid(format!("the printer's paper size id {id} is out of range")));
                }
                patch.set_fields |= DM_PAPERSIZE;
                patch.clear_fields |= DM_PAPERWIDTH | DM_PAPERLENGTH;
                patch.paper_size = Some(*id as i16);
            }
            ResolvedPaper::Named { id: None, size_pt: Some((w, h)), .. } => {
                set_custom_paper(&mut patch, opts.landscape, *w, *h)?;
            }
            ResolvedPaper::Named { id: None, size_pt: None, name } => {
                return Err(SpoolError::invalid(format!("printer did not report a paper size id for `{name}`")));
            }
            ResolvedPaper::Custom { width_pt, height_pt } => {
                set_custom_paper(&mut patch, opts.landscape, *width_pt, *height_pt)?;
            }
        }
    }

    if let Some(tray) = tray {
        let Some(id) = tray.id else {
            return Err(SpoolError::invalid(format!("the printer did not report a slot id for tray `{}`", tray.name)));
        };
        if id < 1 || id > i16::MAX as u32 {
            return Err(SpoolError::invalid(format!("the printer's tray id {id} is out of range")));
        }
        patch.set_fields |= DM_DEFAULTSOURCE;
        patch.default_source = Some(id as i16);
    }

    if let Some(duplex) = opts.duplex {
        patch.set_fields |= DM_DUPLEX;
        patch.duplex = Some(match duplex {
            Duplex::Simplex => DMDUP_SIMPLEX,
            Duplex::Long => DMDUP_VERTICAL,
            Duplex::Short => DMDUP_HORIZONTAL,
        });
    }

    if let Some(color) = opts.color {
        patch.set_fields |= DM_COLOR;
        patch.color = Some(match color {
            ColorMode::Monochrome => DMCOLOR_MONOCHROME,
            ColorMode::Color => DMCOLOR_COLOR,
        });
    }

    Ok(patch)
}

/// A custom paper goes into `DEVMODEW` as portrait width and length (tenths of a millimetre),
/// with the orientation field carrying landscape when asked for or when the size itself is wider
/// than tall (as Windows drivers expect).
fn set_custom_paper(patch: &mut DevModePatch, landscape: bool, w: f64, h: f64) -> std::result::Result<(), SpoolError> {
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return Err(SpoolError::invalid("the paper size must be a positive width and height"));
    }
    let (short, long) = if w <= h { (w, h) } else { (h, w) };
    if landscape || w > h {
        patch.set_fields |= DM_ORIENTATION;
        patch.orientation = Some(DMORIENT_LANDSCAPE as i16);
    }
    let width = pt_to_tenths_mm(short)?;
    let length = pt_to_tenths_mm(long)?;
    patch.set_fields |= DM_PAPERSIZE | DM_PAPERWIDTH | DM_PAPERLENGTH;
    patch.clear_fields &= !(DM_PAPERWIDTH | DM_PAPERLENGTH);
    patch.paper_size = Some(DMPAPER_USER as i16);
    patch.paper_width_tenths_mm = Some(width);
    patch.paper_length_tenths_mm = Some(length);
    Ok(())
}
