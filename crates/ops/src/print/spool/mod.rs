//! Sending a print-ready PDF to a printer: the options every front end shares, what the OS
//! reports about printers, and the small device-specific pieces (the Windows `DEVMODEW` plan,
//! the CUPS option parser and argument builder).

pub mod cups;
pub mod devmode;
#[cfg(windows)]
pub mod windows;

use crate::edit::EditDoc;
use crate::print::{PrintOptions, PrintReport, Scale, Sheet};
use serde::{Deserialize, Serialize};
use std::fmt;

/// The most copies one job can ask for.
pub const MAX_COPIES: u16 = 9999;

fn is_false(v: &bool) -> bool {
    !*v
}

/// Two-sided printing mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Duplex {
    Simplex,
    Long,
    Short,
}

impl fmt::Display for Duplex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Duplex::Simplex => "simplex",
            Duplex::Long => "long",
            Duplex::Short => "short",
        })
    }
}

/// Color or black and white.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    Color,
    Monochrome,
}

impl fmt::Display for ColorMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ColorMode::Color => "color",
            ColorMode::Monochrome => "monochrome",
        })
    }
}

/// A paper size the printer offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PaperInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_pt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height_pt: Option<f64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_default: bool,
}

/// A paper tray (input slot) the printer offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TrayInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_default: bool,
}

/// A printer the system knows about, and what it reported it can do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PrinterInfo {
    pub name: String,
    pub is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplex: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<bool>,
    pub papers: Vec<PaperInfo>,
    pub trays: Vec<TrayInfo>,
}

/// Which printer to use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrinterTarget {
    Default,
    Named(String),
}

/// Everything a front end can ask of a print job beyond the pages and their layout.
#[derive(Clone, Debug, PartialEq)]
pub struct SpoolOptions {
    pub printer: PrinterTarget,
    pub title: String,
    pub copies: u16,
    pub duplex: Option<Duplex>,
    pub tray: Option<String>,
    pub color: Option<ColorMode>,
    pub paper: Option<String>,
    pub landscape: bool,
    pub scale: Scale,
    pub auto_rotate: bool,
    pub margins: Option<[f64; 4]>,
}

impl Default for SpoolOptions {
    fn default() -> Self {
        SpoolOptions {
            printer: PrinterTarget::Default,
            title: String::new(),
            copies: 1,
            duplex: None,
            tray: None,
            color: None,
            paper: None,
            landscape: false,
            scale: Scale::Shrink,
            auto_rotate: true,
            margins: None,
        }
    }
}

impl SpoolOptions {
    /// Check the options that can be checked without a printer.
    pub fn validate(&self) -> std::result::Result<(), SpoolError> {
        if self.copies < 1 || self.copies > MAX_COPIES {
            return Err(SpoolError::invalid(format!("copies must be between 1 and {MAX_COPIES}")));
        }
        if let PrinterTarget::Named(name) = &self.printer
            && (name.trim().is_empty() || name.chars().any(char::is_control) || name.trim_start().starts_with('-'))
        {
            return Err(SpoolError::invalid(format!("printer name `{name}` is not valid")));
        }
        if let Some(tray) = &self.tray
            && (tray.trim().is_empty() || tray.chars().any(char::is_control))
        {
            return Err(SpoolError::invalid("the tray must be a non-empty name without control characters"));
        }
        if let Some(paper) = &self.paper
            && (paper.trim().is_empty() || paper.chars().any(char::is_control))
        {
            return Err(SpoolError::invalid("the paper must be a non-empty name without control characters"));
        }
        if let Some(m) = &self.margins
            && m.iter().any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err(SpoolError::invalid("margins must be finite, non-negative numbers of points"));
        }
        if let Scale::Percent(p) = self.scale
            && (!p.is_finite() || p <= 0.0)
        {
            return Err(SpoolError::invalid("the scale percentage must be a positive finite number"));
        }
        Ok(())
    }
}

/// What was sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SpoolReceipt {
    pub job_id: String,
    pub printer: String,
    pub pages: usize,
    pub copies: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplex: Option<Duplex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tray: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper: Option<String>,
}

/// Why a spool attempt failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpoolErrorKind {
    NotFound,
    NoDefaultPrinter,
    InvalidOption,
    Unavailable,
    Cancelled,
    Failed,
    Unsupported,
    IncompleteRender,
}

impl SpoolErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            SpoolErrorKind::NotFound => "not_found",
            SpoolErrorKind::NoDefaultPrinter => "no_default_printer",
            SpoolErrorKind::InvalidOption => "invalid_option",
            SpoolErrorKind::Unavailable => "unavailable",
            SpoolErrorKind::Cancelled => "cancelled",
            SpoolErrorKind::Failed => "failed",
            SpoolErrorKind::Unsupported => "unsupported",
            SpoolErrorKind::IncompleteRender => "render_failed",
        }
    }
}

/// A spooling failure, with a machine-readable kind and a message for people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpoolError {
    pub kind: SpoolErrorKind,
    pub message: String,
}

impl SpoolError {
    pub fn new(kind: SpoolErrorKind, message: impl Into<String>) -> Self {
        SpoolError { kind, message: message.into() }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::NotFound, message)
    }
    pub fn no_default_printer(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::NoDefaultPrinter, message)
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::InvalidOption, message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::Unavailable, message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::Cancelled, message)
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::Failed, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(SpoolErrorKind::Unsupported, message)
    }
}

impl fmt::Display for SpoolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SpoolError {}

impl From<SpoolError> for reader_core::Error {
    fn from(e: SpoolError) -> Self {
        use reader_core::ErrorKind;
        let kind = match e.kind {
            SpoolErrorKind::NotFound | SpoolErrorKind::NoDefaultPrinter | SpoolErrorKind::InvalidOption => ErrorKind::InvalidArgument,
            SpoolErrorKind::Unavailable | SpoolErrorKind::Unsupported => ErrorKind::Unsupported,
            SpoolErrorKind::Cancelled => ErrorKind::Cancelled,
            SpoolErrorKind::Failed => ErrorKind::Io,
            SpoolErrorKind::IncompleteRender => ErrorKind::IncompleteRender,
        };
        reader_core::Error::new(kind, e.message)
    }
}

/// Map an error from building or rendering the print-ready PDF into a spool error, keeping the
/// kinds a front end needs to tell apart (a cancelled job, an incomplete page, a denied print).
#[cfg_attr(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))), allow(dead_code))]
pub(crate) fn from_reader_error(e: reader_core::Error) -> SpoolError {
    use reader_core::ErrorKind;
    let kind = match e.kind {
        ErrorKind::IncompleteRender => SpoolErrorKind::IncompleteRender,
        ErrorKind::Cancelled => SpoolErrorKind::Cancelled,
        ErrorKind::Unsupported => SpoolErrorKind::Unsupported,
        ErrorKind::InvalidArgument => SpoolErrorKind::InvalidOption,
        _ => SpoolErrorKind::Failed,
    };
    SpoolError::new(kind, e.message)
}

/// A job title safe to hand the spooler: control characters become spaces, outer whitespace is
/// dropped, and an empty title becomes `Document`.
pub fn sanitize_title(title: &str) -> String {
    let cleaned: String = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "Document".to_string() } else { trimmed.to_string() }
}

/// A paper name or `WxH` in points, as a positive width and height.
pub fn parse_paper_points(spec: &str) -> Option<(f64, f64)> {
    let spec = spec.trim();
    if let Some(size) = Sheet::paper(spec) {
        return Some(size);
    }
    let (w, h) = spec.split_once(['x', 'X'])?;
    let w: f64 = w.trim().parse().ok()?;
    let h: f64 = h.trim().parse().ok()?;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 || w > 14400.0 || h > 14400.0 {
        return None;
    }
    Some((w, h))
}

/// A tray request that resolved to a name the printer knows and, when it has one, a numeric
/// slot id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedTray {
    pub name: String,
    pub id: Option<u32>,
}

fn available(names: &[String]) -> String {
    const MAX_LISTED: usize = 12;
    let mut out = names.iter().take(MAX_LISTED).cloned().collect::<Vec<_>>().join(", ");
    if names.len() > MAX_LISTED {
        out.push_str(", ...");
    }
    out
}

fn list_error(what: &str, requested: &str, names: &[String]) -> SpoolError {
    SpoolError::invalid(format!("unknown {what} `{requested}`; available {what}s: {}", available(names)))
}

/// Resolve a tray name or numeric slot id against the printer's trays.
pub fn resolve_tray(requested: &str, trays: &[TrayInfo]) -> std::result::Result<ResolvedTray, SpoolError> {
    let req = requested.trim();
    if req.is_empty() || requested.chars().any(char::is_control) {
        return Err(SpoolError::invalid("the tray must be a non-empty name without control characters"));
    }
    if let Some(t) = trays.iter().find(|t| t.name == req) {
        return Ok(ResolvedTray { name: t.name.clone(), id: t.id });
    }
    if let Some(t) = trays.iter().find(|t| t.name.eq_ignore_ascii_case(req)) {
        return Ok(ResolvedTray { name: t.name.clone(), id: t.id });
    }
    if let Ok(n) = req.parse::<u32>() {
        if let Some(t) = trays.iter().find(|t| t.id == Some(n)) {
            return Ok(ResolvedTray { name: t.name.clone(), id: t.id });
        }
        if trays.is_empty() && (1..=i16::MAX as u32).contains(&n) {
            return Ok(ResolvedTray { name: req.to_string(), id: Some(n) });
        }
    }
    if trays.is_empty() {
        return Ok(ResolvedTray { name: req.to_string(), id: None });
    }
    let names: Vec<String> = trays.iter().map(|t| t.name.clone()).collect();
    Err(list_error("tray", req, &names))
}

/// A paper request that resolved to the printer's own name/id or to a custom size in points.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedPaper {
    Named { name: String, id: Option<u32>, size_pt: Option<(f64, f64)> },
    Custom { width_pt: f64, height_pt: f64 },
}

#[derive(Clone, Copy)]
struct StandardPaper {
    canonical: &'static str,
    id: Option<u32>,
    size: (f64, f64),
    aliases: &'static [&'static str],
}

/// ISO B5, 176 x 250 mm (the size `Sheet::paper("b5")` lays pages out on).
const ISO_B5_SIZE: (f64, f64) = (176.0 * 72.0 / 25.4, 250.0 * 72.0 / 25.4);
/// JIS B5, 182 x 257 mm (CUPS's `B5`, Win32 `DMPAPER_B5`).
const JIS_B5_SIZE: (f64, f64) = (182.0 * 72.0 / 25.4, 257.0 * 72.0 / 25.4);

const A3_ALIASES: &[&str] = &["a3", "iso_a3", "iso_a3_297x420mm", "a3_297x420mm"];
const A4_ALIASES: &[&str] = &["a4", "iso_a4", "iso_a4_210x297mm", "a4_210x297mm"];
const A5_ALIASES: &[&str] = &["a5", "iso_a5", "iso_a5_148x210mm", "a5_148x210mm"];
const ISO_B5_ALIASES: &[&str] = &["isob5", "iso-b5", "iso_b5", "iso_b5_176x250mm", "b5 (iso)"];
const JIS_B5_ALIASES: &[&str] = &["jisb5", "jis-b5", "jis_b5", "jis_b5_182x257mm", "b5 (jis)"];
const LETTER_ALIASES: &[&str] = &["letter", "na_letter", "na_letter_8.5x11in", "letter_8.5x11in", "8.5x11"];
const LEGAL_ALIASES: &[&str] = &["legal", "na_legal", "na_legal_8.5x14in", "legal_8.5x14in", "8.5x14"];
const TABLOID_ALIASES: &[&str] = &["tabloid", "na_tabloid", "na_tabloid_11x17in", "na_ledger_11x17in", "tabloid_11x17in", "11x17"];
const LEDGER_ALIASES: &[&str] = &["ledger", "na_ledger", "na_ledger_11x17in", "na_tabloid_11x17in", "ledger_11x17in", "11x17"];

fn standard_name_size(name: &str) -> (f64, f64) {
    Sheet::paper(name).unwrap_or((612.0, 792.0))
}

fn standard_papers() -> [StandardPaper; 9] {
    [
        StandardPaper { canonical: "A3", id: Some(8), size: standard_name_size("a3"), aliases: A3_ALIASES },
        StandardPaper { canonical: "A4", id: Some(9), size: standard_name_size("a4"), aliases: A4_ALIASES },
        StandardPaper { canonical: "A5", id: Some(11), size: standard_name_size("a5"), aliases: A5_ALIASES },
        StandardPaper { canonical: "ISOB5", id: None, size: ISO_B5_SIZE, aliases: ISO_B5_ALIASES },
        StandardPaper { canonical: "B5", id: Some(13), size: JIS_B5_SIZE, aliases: JIS_B5_ALIASES },
        StandardPaper { canonical: "Letter", id: Some(1), size: standard_name_size("letter"), aliases: LETTER_ALIASES },
        StandardPaper { canonical: "Legal", id: Some(5), size: standard_name_size("legal"), aliases: LEGAL_ALIASES },
        StandardPaper { canonical: "Tabloid", id: Some(3), size: standard_name_size("tabloid"), aliases: TABLOID_ALIASES },
        StandardPaper { canonical: "Ledger", id: Some(4), size: standard_name_size("ledger"), aliases: LEDGER_ALIASES },
    ]
}

fn standard_paper(name: &str) -> Option<StandardPaper> {
    let n = name.trim().to_ascii_lowercase();
    match n.as_str() {
        "a3" => Some(StandardPaper { canonical: "A3", id: Some(8), size: standard_name_size("a3"), aliases: A3_ALIASES }),
        "a4" => Some(StandardPaper { canonical: "A4", id: Some(9), size: standard_name_size("a4"), aliases: A4_ALIASES }),
        "a5" => Some(StandardPaper { canonical: "A5", id: Some(11), size: standard_name_size("a5"), aliases: A5_ALIASES }),
        // A bare `b5` resolves to ISO B5 here (the layout's b5); JIS B5 keeps its own names and
        // CUPS's `B5` name.
        "b5" => Some(StandardPaper { canonical: "ISOB5", id: None, size: ISO_B5_SIZE, aliases: ISO_B5_ALIASES }),
        "letter" => Some(StandardPaper { canonical: "Letter", id: Some(1), size: standard_name_size("letter"), aliases: LETTER_ALIASES }),
        "legal" => Some(StandardPaper { canonical: "Legal", id: Some(5), size: standard_name_size("legal"), aliases: LEGAL_ALIASES }),
        "tabloid" => Some(StandardPaper { canonical: "Tabloid", id: Some(3), size: standard_name_size("tabloid"), aliases: TABLOID_ALIASES }),
        "ledger" => Some(StandardPaper { canonical: "Ledger", id: Some(4), size: standard_name_size("ledger"), aliases: LEDGER_ALIASES }),
        _ => {
            for p in standard_papers() {
                if p.aliases.iter().any(|a| *a == n) {
                    return Some(p);
                }
            }
            None
        }
    }
}

/// The Win32 `DMPAPER_*` id for a standard paper name (or a common alias).
pub fn standard_paper_id(name: &str) -> Option<u32> {
    standard_paper(name).and_then(|p| p.id)
}

/// The size in points of a CUPS/IPP paper name such as `iso_a4_210x297mm` or
/// `na_letter_8.5x11in`, falling back to the standard paper names.
pub(crate) fn paper_size_from_name(name: &str) -> Option<(f64, f64)> {
    let lower = name.trim().to_ascii_lowercase();
    if let Some((w, h)) = parse_ipp_dimensions(&lower) {
        return Some((w, h));
    }
    // CUPS's media.defs: `B5` is JIS B5 (182 x 257 mm); ISO B5 is `ISOB5`.
    if lower == "b5" {
        return Some(JIS_B5_SIZE);
    }
    if let Some(p) = standard_paper(&lower) {
        return Some(p.size);
    }
    None
}

fn parse_ipp_dimensions(lower: &str) -> Option<(f64, f64)> {
    let (dim, unit) = if let Some(rest) = lower.strip_suffix("mm") {
        (rest, "mm")
    } else if let Some(rest) = lower.strip_suffix("in") {
        (rest, "in")
    } else {
        (lower.strip_suffix("pt")?, "pt")
    };
    let token = dim.rsplit('_').next()?.trim();
    let (w, h) = token.split_once('x')?;
    let w: f64 = w.trim().parse().ok()?;
    let h: f64 = h.trim().parse().ok()?;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let factor = match unit {
        "mm" => 72.0 / 25.4,
        "in" => 72.0,
        _ => 1.0,
    };
    Some((w * factor, h * factor))
}

fn valid_size(w: Option<f64>, h: Option<f64>) -> Option<(f64, f64)> {
    match (w, h) {
        (Some(w), Some(h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => Some((w, h)),
        _ => None,
    }
}

fn size_matches(w: f64, h: f64, tw: f64, th: f64) -> bool {
    ((w - tw).abs() <= 2.0 && (h - th).abs() <= 2.0) || ((w - th).abs() <= 2.0 && (h - tw).abs() <= 2.0)
}

/// Resolve a paper name, alias, numeric id or `WxH` in points against the printer's papers.
pub fn resolve_paper(requested: &str, papers: &[PaperInfo]) -> std::result::Result<ResolvedPaper, SpoolError> {
    let req = requested.trim();
    if req.is_empty() || requested.chars().any(char::is_control) {
        return Err(SpoolError::invalid("the paper must be a non-empty name without control characters"));
    }
    if let Some(p) = papers.iter().find(|p| p.name == req) {
        return Ok(ResolvedPaper::Named { name: p.name.clone(), id: p.id, size_pt: valid_size(p.width_pt, p.height_pt).or_else(|| paper_size_from_name(&p.name)) });
    }
    if let Some(p) = papers.iter().find(|p| p.name.eq_ignore_ascii_case(req)) {
        return Ok(ResolvedPaper::Named { name: p.name.clone(), id: p.id, size_pt: valid_size(p.width_pt, p.height_pt).or_else(|| paper_size_from_name(&p.name)) });
    }
    if let Ok(n) = req.parse::<u32>()
        && let Some(p) = papers.iter().find(|p| p.id == Some(n))
    {
        return Ok(ResolvedPaper::Named { name: p.name.clone(), id: p.id, size_pt: valid_size(p.width_pt, p.height_pt).or_else(|| paper_size_from_name(&p.name)) });
    }
    if let Some(std) = standard_paper(req) {
        if papers.is_empty() {
            return Ok(ResolvedPaper::Named { name: std.canonical.to_string(), id: std.id, size_pt: Some(std.size) });
        }
        // Prefer the printer's own id/name for the same paper; fall back to its size.
        let matched = std.id.and_then(|id| papers.iter().find(|p| p.id == Some(id)))
            .or_else(|| papers.iter().find(|p| std.aliases.iter().any(|a| p.name.eq_ignore_ascii_case(a))))
            .or_else(|| {
                papers.iter().find(|p| {
                    valid_size(p.width_pt, p.height_pt).is_some_and(|(w, h)| size_matches(w, h, std.size.0, std.size.1))
                })
            });
        if let Some(p) = matched {
            return Ok(ResolvedPaper::Named {
                name: p.name.clone(),
                id: p.id,
                size_pt: valid_size(p.width_pt, p.height_pt).or_else(|| paper_size_from_name(&p.name)).or(Some(std.size)),
            });
        }
        let names: Vec<String> = papers.iter().map(|p| p.name.clone()).collect();
        return Err(list_error("paper", req, &names));
    }
    if let Some((w, h)) = parse_paper_points(req) {
        return Ok(ResolvedPaper::Custom { width_pt: w, height_pt: h });
    }
    if papers.is_empty() {
        return Ok(ResolvedPaper::Named { name: req.to_string(), id: None, size_pt: None });
    }
    let names: Vec<String> = papers.iter().map(|p| p.name.clone()).collect();
    Err(list_error("paper", req, &names))
}

/// The printer's name as a receipt shows it, if the job named paper.
#[cfg_attr(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))), allow(dead_code))]
pub(crate) fn paper_label(paper: Option<&ResolvedPaper>) -> Option<String> {
    match paper? {
        ResolvedPaper::Named { name, .. } => Some(name.clone()),
        ResolvedPaper::Custom { width_pt, height_pt } => Some(format!("{}x{}pt", trim_number(*width_pt), trim_number(*height_pt))),
    }
}

#[cfg_attr(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))), allow(dead_code))]
fn trim_number(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The printers the system knows about.
pub fn list_printers() -> std::result::Result<Vec<PrinterInfo>, SpoolError> {
    #[cfg(windows)]
    {
        windows::list_printers()
    }
    #[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
    {
        cups::list_printers_with(&cups::CupsBins::system())
    }
    #[cfg(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))))]
    {
        Err(SpoolError::unsupported("listing printers is not supported on this platform"))
    }
}

/// The default printer's name, if one is set.
pub fn default_printer() -> std::result::Result<Option<String>, SpoolError> {
    #[cfg(windows)]
    {
        windows::default_printer()
    }
    #[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
    {
        cups::default_printer_with(&cups::CupsBins::system())
    }
    #[cfg(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))))]
    {
        Err(SpoolError::unsupported("listing printers is not supported on this platform"))
    }
}

/// Build the print-ready PDF and send it to a printer.
pub fn submit_document(doc: &EditDoc, print_opts: &PrintOptions, spool_opts: &SpoolOptions) -> std::result::Result<(SpoolReceipt, PrintReport), SpoolError> {
    spool_opts.validate()?;
    #[cfg(windows)]
    {
        windows::submit_document(doc, print_opts, spool_opts)
    }
    #[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
    {
        cups::submit_document_with(&cups::CupsBins::system(), doc, print_opts, spool_opts)
    }
    #[cfg(not(any(windows, all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))))]
    {
        let _ = (doc, print_opts, spool_opts);
        Err(SpoolError::unsupported("printing to a printer is not supported on this platform"))
    }
}
