//! CUPS: parsing `lpstat`/`lpoptions` output, building `lp` arguments safely, and (on Linux and
//! macOS) running the commands.

use crate::print::Scale;
use crate::print::spool::{
    ColorMode, Duplex, PaperInfo, ResolvedPaper, ResolvedTray, SpoolError, SpoolOptions, TrayInfo, paper_size_from_name, sanitize_title,
};
use std::ffi::OsString;
use std::path::Path;

/// What `lpoptions -l` says a printer offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CupsCaps {
    pub papers: Vec<PaperInfo>,
    pub trays: Vec<TrayInfo>,
    pub tray_key: Option<String>,
    pub duplex: Option<bool>,
    pub color: Option<bool>,
    pub color_model_mono: Option<String>,
    pub color_model_color: Option<String>,
    pub has_print_color_mode: bool,
}

/// The default destination from `lpstat -d`.
pub fn parse_lpstat_default(stdout: &str) -> Option<String> {
    const PREFIX: &str = "system default destination:";
    for raw in stdout.lines() {
        let line = raw.trim();
        let Some(head) = line.get(..PREFIX.len()) else { continue };
        if !head.eq_ignore_ascii_case(PREFIX) {
            continue;
        }
        let value = line[PREFIX.len()..].trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// The printers listed by `lpstat -p`, each with its status word when present.
pub fn parse_lpstat_printers(stdout: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("printer ") else { continue };
        let rest = rest.trim_start();
        let mut parts = rest.split_whitespace();
        let Some(name) = parts.next() else { continue };
        if name.is_empty() {
            continue;
        }
        let after = rest[name.len()..].trim_start();
        let status = status_word(after);
        out.push((name.to_string(), status));
    }
    out
}

fn status_word(after: &str) -> Option<String> {
    if after.is_empty() {
        return None;
    }
    let lower = after.to_ascii_lowercase();
    let word = if lower.starts_with("is ") {
        after.get(3..)?.split_whitespace().next().unwrap_or("")
    } else if lower.starts_with("now ") {
        after.get(4..)?.split_whitespace().next().unwrap_or("")
    } else {
        after.split_whitespace().next().unwrap_or("")
    };
    let word = word.trim_end_matches('.').to_ascii_lowercase();
    (!word.is_empty()).then_some(word)
}

/// Parse `lpoptions -p <name> -l` into the printer's papers, trays and capabilities.
pub fn parse_lpoptions(stdout: &str) -> CupsCaps {
    let mut caps = CupsCaps::default();
    let mut page_size_papers: Option<Vec<PaperInfo>> = None;
    let mut media_papers: Option<Vec<PaperInfo>> = None;
    let mut trays: Vec<(String, Vec<TrayInfo>)> = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key_part, values)) = line.split_once(':') else { continue };
        let key = key_part.split('/').next().unwrap_or("").trim().to_ascii_lowercase();
        let tokens: Vec<&str> = values.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        match key.as_str() {
            "pagesize" => {
                let papers = papers_from_tokens(&tokens);
                if !papers.is_empty() {
                    page_size_papers = Some(papers);
                }
            }
            "media" => {
                let papers = papers_from_tokens(&tokens);
                if !papers.is_empty() {
                    media_papers = Some(papers);
                }
            }
            "inputslot" => {
                let list = trays_from_tokens(&tokens);
                if !list.is_empty() {
                    trays.retain(|(k, _)| !k.eq_ignore_ascii_case("inputslot"));
                    trays.push(("InputSlot".to_string(), list));
                }
            }
            "media-source" => {
                let list = trays_from_tokens(&tokens);
                if !list.is_empty() {
                    trays.push(("media-source".to_string(), list));
                }
            }
            "mediasource" => {
                let list = trays_from_tokens(&tokens);
                if !list.is_empty() {
                    trays.push(("MediaSource".to_string(), list));
                }
            }
            "duplex" | "sides" => {
                let supports = tokens.iter().any(|t| {
                    let v = t.trim_start_matches('*').to_ascii_lowercase();
                    !matches!(v.as_str(), "none" | "one-sided" | "simplex")
                });
                caps.duplex = Some(supports);
            }
            "print-color-mode" => {
                caps.has_print_color_mode = true;
                let color = tokens.iter().any(|t| {
                    let v = t.trim_start_matches('*').to_ascii_lowercase();
                    v == "color" || v == "auto" || v.contains("color")
                });
                caps.color = Some(color);
            }
            "colormodel" => {
                let choices: Vec<String> = tokens.iter().map(|t| t.trim_start_matches('*').to_string()).filter(|s| !s.is_empty()).collect();
                let mono = best_choice(&choices, &["gray", "grayscale", "greyscale", "kgray", "black", "monochrome"])
                    .or_else(|| choices.iter().find(|c| {
                        let l = c.to_ascii_lowercase();
                        l.contains("gray") || l.contains("grey") || l.contains("black") || l.contains("mono")
                    }).cloned());
                let color = best_choice(&choices, &["rgb", "color", "cmyk", "devicergb"])
                    .or_else(|| choices.iter().find(|c| {
                        let l = c.to_ascii_lowercase();
                        mono.as_deref().is_none_or(|m| !c.eq_ignore_ascii_case(m))
                            && !(l.contains("gray") || l.contains("grey") || l.contains("black") || l.contains("mono"))
                    }).cloned());
                caps.color_model_mono = mono;
                caps.color_model_color = color;
                caps.color = Some(caps.color_model_color.is_some());
            }
            _ => {}
        }
    }
    caps.papers = match (page_size_papers, media_papers) {
        (Some(p), _) if !p.is_empty() => p,
        (_, Some(m)) if !m.is_empty() => m,
        _ => Vec::new(),
    };
    // Prefer InputSlot, then media-source, then MediaSource.
    let chosen = ["InputSlot", "media-source", "MediaSource"].iter().find_map(|key| {
        trays.iter().rev().find(|(k, _)| k == key).map(|(k, list)| (k.clone(), list.clone()))
    });
    if let Some((key, list)) = chosen {
        caps.tray_key = Some(key);
        caps.trays = list;
    }
    caps
}

fn papers_from_tokens(tokens: &[&str]) -> Vec<PaperInfo> {
    let mut out = Vec::new();
    for token in tokens {
        let is_default = token.starts_with('*');
        let name = token.trim_start_matches('*');
        if name.is_empty() {
            continue;
        }
        if name.to_ascii_lowercase().contains("widthxheight") {
            continue;
        }
        if out.iter().any(|p: &PaperInfo| p.name == name) {
            continue;
        }
        let size = paper_size_from_name(name);
        out.push(PaperInfo {
            name: name.to_string(),
            id: None,
            width_pt: size.map(|s| s.0),
            height_pt: size.map(|s| s.1),
            is_default,
        });
    }
    out
}

fn trays_from_tokens(tokens: &[&str]) -> Vec<TrayInfo> {
    let mut out = Vec::new();
    for token in tokens {
        let is_default = token.starts_with('*');
        let name = token.trim_start_matches('*');
        if name.is_empty() {
            continue;
        }
        if out.iter().any(|t: &TrayInfo| t.name == name) {
            continue;
        }
        out.push(TrayInfo { name: name.to_string(), id: None, is_default });
    }
    out
}

fn best_choice(choices: &[String], preferred: &[&str]) -> Option<String> {
    for want in preferred {
        if let Some(c) = choices.iter().find(|c| c.eq_ignore_ascii_case(want)) {
            return Some(c.clone());
        }
    }
    None
}

/// The job id `lp` reports on success: `request id is <id> (1 file(s))`.
pub fn parse_lp_job_id(stdout: &str) -> Option<String> {
    const PREFIX: &str = "request id is ";
    for raw in stdout.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix(PREFIX) else { continue };
        let id = rest.split(" (").next().unwrap_or("").trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    None
}

/// Check a CUPS option value against the safe PPD/IPP token alphabet: letters, digits and
/// `._-+`, never empty and never starting with `-` (so no value can become an option).
pub fn validate_cups_option_value(label: &str, value: &str) -> std::result::Result<(), SpoolError> {
    if value.is_empty() {
        return Err(SpoolError::invalid(format!("the {label} value must not be empty")));
    }
    if value.starts_with('-') {
        return Err(SpoolError::invalid(format!("the {label} value must not start with '-'")));
    }
    if !value.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+')) {
        return Err(SpoolError::invalid(format!("the {label} value `{value}` has characters the print system doesn't accept")));
    }
    Ok(())
}

fn validate_printer(printer: &str) -> std::result::Result<(), SpoolError> {
    if printer.trim().is_empty() || printer.chars().any(char::is_control) || printer.trim_start().starts_with('-') {
        return Err(SpoolError::invalid(format!("printer name `{printer}` is not valid")));
    }
    Ok(())
}

fn number_for_custom(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Build the argument vector for `lp`: every value validated, `--` before the file path, never
/// a shell string.
pub fn build_lp_args(
    printer: &str,
    pdf_path: &Path,
    opts: &SpoolOptions,
    paper: Option<&ResolvedPaper>,
    tray: Option<&ResolvedTray>,
    caps: &CupsCaps,
    prelaid_out: bool,
) -> std::result::Result<Vec<OsString>, SpoolError> {
    opts.validate()?;
    validate_printer(printer)?;
    let printer = printer.trim();
    fn opt(args: &mut Vec<OsString>, value: &str) {
        args.push(OsString::from("-o"));
        args.push(OsString::from(value));
    }
    let mut args: Vec<OsString> = vec![
        OsString::from("-d"),
        OsString::from(printer),
        OsString::from("-n"),
        OsString::from(opts.copies.to_string()),
        OsString::from("-t"),
        OsString::from(sanitize_title(&opts.title)),
    ];

    if let Some(duplex) = opts.duplex {
        opt(&mut args, match duplex {
            Duplex::Simplex => "sides=one-sided",
            Duplex::Long => "sides=two-sided-long-edge",
            Duplex::Short => "sides=two-sided-short-edge",
        });
    }

    if let Some(color) = opts.color {
        match color {
            ColorMode::Monochrome => {
                opt(&mut args, "print-color-mode=monochrome");
                if !caps.has_print_color_mode
                    && let Some(cm) = &caps.color_model_mono
                {
                    validate_cups_option_value("ColorModel", cm)?;
                    opt(&mut args, &format!("ColorModel={cm}"));
                }
            }
            ColorMode::Color => {
                opt(&mut args, "print-color-mode=color");
                if !caps.has_print_color_mode
                    && let Some(cm) = &caps.color_model_color
                {
                    validate_cups_option_value("ColorModel", cm)?;
                    opt(&mut args, &format!("ColorModel={cm}"));
                }
            }
        }
    }

    if let Some(paper) = paper {
        match paper {
            ResolvedPaper::Named { name, .. } => {
                validate_cups_option_value("paper", name)?;
                opt(&mut args, &format!("media={name}"));
            }
            ResolvedPaper::Custom { width_pt, height_pt } => {
                if !width_pt.is_finite() || !height_pt.is_finite() || *width_pt <= 0.0 || *height_pt <= 0.0 {
                    return Err(SpoolError::invalid("the custom paper size must be positive"));
                }
                let size = format!("Custom.{}x{}pt", number_for_custom(*width_pt), number_for_custom(*height_pt));
                validate_cups_option_value("paper", &size)?;
                opt(&mut args, &format!("media={size}"));
            }
        }
    }

    if let Some(tray) = tray {
        validate_cups_option_value("tray", &tray.name)?;
        let key = caps.tray_key.as_deref().unwrap_or("InputSlot");
        if !matches!(key, "InputSlot" | "media-source" | "MediaSource") {
            return Err(SpoolError::invalid(format!("the printer's tray option `{key}` is not one this app sets")));
        }
        opt(&mut args, &format!("{key}={}", tray.name));
    }

    if !prelaid_out {
        if opts.landscape {
            opt(&mut args, "orientation-requested=4");
        }
        match opts.scale {
            Scale::Fit => opt(&mut args, "fit-to-page"),
            Scale::Actual => opt(&mut args, "print-scaling=none"),
            Scale::Percent(p) => {
                opt(&mut args, &format!("scaling={}", p.round().clamp(1.0, 1000.0) as u32));
            }
            Scale::Shrink | Scale::Printable => {}
        }
    } else {
        opt(&mut args, "print-scaling=none");
    }

    args.push(OsString::from("--"));
    args.push(pdf_path.as_os_str().to_os_string());
    Ok(args)
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
mod exec {
    use super::*;
    use crate::edit::EditDoc;
    use crate::print::spool::{PrinterInfo, PrinterTarget, SpoolReceipt, from_reader_error, paper_label, resolve_paper, resolve_tray};
    use crate::print::{PrintOptions, PrintReport, Sheet, print_document};
    use std::path::PathBuf;
    use std::process::{Command, Output, Stdio};

    /// The CUPS command paths.
    #[derive(Clone, Debug)]
    pub struct CupsBins {
        pub lp: PathBuf,
        pub lpstat: PathBuf,
        pub lpoptions: PathBuf,
    }

    impl CupsBins {
        pub fn system() -> Self {
            CupsBins { lp: PathBuf::from("lp"), lpstat: PathBuf::from("lpstat"), lpoptions: PathBuf::from("lpoptions") }
        }
    }

    fn command(bin: &Path) -> Command {
        let mut c = Command::new(bin);
        c.env("LC_ALL", "C").env("LANG", "C").stdin(Stdio::null());
        c
    }

    fn run(bin: &Path, args: &[&str]) -> std::result::Result<Output, SpoolError> {
        command(bin).args(args).output().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SpoolError::unavailable(format!("the print system is not available: {} was not found", bin.display()))
            } else {
                SpoolError::failed(format!("could not run {}: {e}", bin.display()))
            }
        })
    }

    fn output_text(o: &Output) -> String {
        let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
        let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
        match (err.is_empty(), out.is_empty()) {
            (true, true) => String::new(),
            (false, true) => err,
            (true, false) => out,
            (false, false) => format!("{err}: {out}"),
        }
    }

    fn is_unavailable_text(lower: &str) -> bool {
        lower.contains("scheduler is not running") || lower.contains("bad file descriptor") || lower.contains("connection refused")
    }

    fn failed_or_unavailable(text: &str) -> SpoolError {
        let lower = text.to_ascii_lowercase();
        if is_unavailable_text(&lower) {
            SpoolError::unavailable(if text.is_empty() { "the print system is not available".into() } else { text.to_string() })
        } else {
            SpoolError::failed(if text.is_empty() { "the print system command failed".into() } else { text.to_string() })
        }
    }

    /// Ask the scheduler for its printer list: CUPS reports "scheduler is not running" (or a
    /// refused connection) there when no destination can be queried.
    fn scheduler_error(bins: &CupsBins) -> Option<SpoolError> {
        let out = run(&bins.lpstat, &["-p"]).ok()?;
        let text = output_text(&out);
        let lower = text.to_ascii_lowercase();
        is_unavailable_text(&lower).then(|| {
            SpoolError::unavailable(if text.is_empty() { "the print system is not available".into() } else { text })
        })
    }

    fn caps_for(bins: &CupsBins, name: &str) -> CupsCaps {
        match command(&bins.lpoptions).arg("-p").arg(name).arg("-l").output() {
            Ok(o) if o.status.success() => parse_lpoptions(&String::from_utf8_lossy(&o.stdout)),
            _ => CupsCaps::default(),
        }
    }

    pub fn list_printers_with(bins: &CupsBins) -> std::result::Result<Vec<PrinterInfo>, SpoolError> {
        let def_out = run(&bins.lpstat, &["-d"])?;
        let default_name = if def_out.status.success() {
            parse_lpstat_default(&String::from_utf8_lossy(&def_out.stdout))
        } else {
            None
        };
        let listed = run(&bins.lpstat, &["-p"])?;
        if !listed.status.success() {
            let text = output_text(&listed);
            if text.to_ascii_lowercase().contains("no destinations added") {
                return Ok(Vec::new());
            }
            return Err(failed_or_unavailable(&text));
        }
        let mut out = Vec::new();
        for (name, status) in parse_lpstat_printers(&String::from_utf8_lossy(&listed.stdout)) {
            let caps = caps_for(bins, &name);
            out.push(PrinterInfo {
                is_default: default_name.as_deref() == Some(name.as_str()),
                name,
                status,
                duplex: caps.duplex,
                color: caps.color,
                papers: caps.papers,
                trays: caps.trays,
            });
        }
        Ok(out)
    }

    pub fn default_printer_with(bins: &CupsBins) -> std::result::Result<Option<String>, SpoolError> {
        let out = run(&bins.lpstat, &["-d"])?;
        if out.status.success() {
            if let Some(name) = parse_lpstat_default(&String::from_utf8_lossy(&out.stdout)).filter(|s| !s.is_empty()) {
                return Ok(Some(name));
            }
            // Real CUPS exits 0 with "no system default destination" even when the scheduler is down.
            if let Some(e) = scheduler_error(bins) {
                return Err(e);
            }
            return Ok(None);
        }
        let text = output_text(&out);
        let lower = text.to_ascii_lowercase();
        if lower.contains("no destinations added") || lower.contains("no system default") || lower.contains("no default destination") {
            if let Some(e) = scheduler_error(bins) {
                return Err(e);
            }
            return Ok(None);
        }
        Err(failed_or_unavailable(&text))
    }

    fn verify_printer_exists(bins: &CupsBins, name: &str) -> std::result::Result<(), SpoolError> {
        let out = run(&bins.lpstat, &["-p", name])?;
        if out.status.success() {
            return Ok(());
        }
        let text = output_text(&out);
        let lower = text.to_ascii_lowercase();
        // Real CUPS 2.4 says "Invalid destination name in list" both for an unknown printer and
        // when the scheduler is down, so tell those apart with a bare list.
        if lower.contains("invalid destination name") {
            if let Some(e) = scheduler_error(bins) {
                return Err(e);
            }
            return Err(SpoolError::not_found(format!("printer `{name}` was not found")));
        }
        if lower.contains("unknown destination") || lower.contains("does not exist") || lower.contains("not exist") {
            return Err(SpoolError::not_found(format!("printer `{name}` was not found")));
        }
        Err(failed_or_unavailable(&text))
    }

    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    pub fn submit_document_with(
        bins: &CupsBins,
        doc: &EditDoc,
        print_opts: &PrintOptions,
        spool_opts: &SpoolOptions,
    ) -> std::result::Result<(SpoolReceipt, PrintReport), SpoolError> {
        spool_opts.validate()?;
        let name = match &spool_opts.printer {
            PrinterTarget::Default => default_printer_with(bins)?.ok_or_else(|| SpoolError::no_default_printer("no default printer is set"))?,
            PrinterTarget::Named(n) => {
                let n = n.trim().to_string();
                verify_printer_exists(bins, &n)?;
                n
            }
        };
        let caps = caps_for(bins, &name);
        let resolved_paper = match &spool_opts.paper {
            Some(p) => Some(resolve_paper(p, &caps.papers)?),
            None => None,
        };
        let resolved_tray = match &spool_opts.tray {
            Some(t) => Some(resolve_tray(t, &caps.trays)?),
            None => None,
        };
        let (sheet, prelaid_out) = if let Some(s) = &print_opts.sheet {
            (Some(*s), true)
        } else {
            let size = match resolved_paper.as_ref() {
                Some(ResolvedPaper::Named { size_pt: Some((w, h)), .. }) => Some((*w, *h)),
                Some(ResolvedPaper::Custom { width_pt, height_pt }) => Some((*width_pt, *height_pt)),
                _ => None,
            };
            match size {
                Some((w, h)) => {
                    let (w, h) = if spool_opts.landscape { (w.max(h), w.min(h)) } else { (w, h) };
                    let mut sheet = Sheet::new(w, h);
                    sheet.scale = spool_opts.scale;
                    sheet.auto_rotate = spool_opts.auto_rotate;
                    if let Some(m) = spool_opts.margins {
                        sheet.margins = m;
                    }
                    (Some(sheet), true)
                }
                None if spool_opts.margins.is_some() || !spool_opts.auto_rotate => {
                    // Margins and orientation control need a sheet to lay the pages out on; fall
                    // back to the printer's default paper when it reports a usable size.
                    let default_size = caps.papers.iter().find(|p| p.is_default).and_then(|p| {
                        let (w, h) = (p.width_pt?, p.height_pt?);
                        (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
                    });
                    let Some((w, h)) = default_size else {
                        return Err(SpoolError::invalid("--margins and --no-auto-rotate require --paper with a known size for this printer"));
                    };
                    let (w, h) = if spool_opts.landscape { (w.max(h), w.min(h)) } else { (w, h) };
                    let mut sheet = Sheet::new(w, h);
                    sheet.scale = spool_opts.scale;
                    sheet.auto_rotate = spool_opts.auto_rotate;
                    if let Some(m) = spool_opts.margins {
                        sheet.margins = m;
                    }
                    (Some(sheet), true)
                }
                None => (None, false),
            }
        };
        let options = PrintOptions { sheet, drawn_by_us: false, ..print_opts.clone() };
        let (tmp_path, tmp_file) = reader_core::private::create_in(&std::env::temp_dir(), "reader-spool-", ".pdf")
            .map_err(|e| SpoolError::failed(format!("could not create a temporary file: {e}")))?;
        drop(tmp_file);
        let _temp = TempFile(tmp_path.clone());
        let report = print_document(doc, &options, &tmp_path).map_err(from_reader_error)?;
        let args = build_lp_args(&name, &tmp_path, spool_opts, resolved_paper.as_ref(), resolved_tray.as_ref(), &caps, prelaid_out)?;
        let out = command(&bins.lp).args(&args).output().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                SpoolError::unavailable(format!("the print system is not available: {} was not found", bins.lp.display()))
            } else {
                SpoolError::failed(format!("could not run {}: {e}", bins.lp.display()))
            }
        })?;
        if !out.status.success() {
            let text = output_text(&out);
            let lower = text.to_ascii_lowercase();
            if lower.contains("invalid destination name")
                || lower.contains("not exist")
                || lower.contains("unknown destination")
                || lower.contains("unknown printer")
            {
                return Err(SpoolError::not_found(format!("printer `{name}` was not found")));
            }
            return Err(SpoolError::failed(if text.is_empty() { format!("lp failed ({})", out.status) } else { text }));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let job_id = parse_lp_job_id(&stdout).ok_or_else(|| SpoolError::failed("lp succeeded without returning a job id"))?;
        let receipt = SpoolReceipt {
            job_id,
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
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
pub use exec::{CupsBins, default_printer_with, list_printers_with, submit_document_with};

/// Mac App Store sandbox build: the CUPS API stays in the public surface so parser tests and
/// callers compile, but no `lp`/`lpstat`/`lpoptions` subprocess is ever compiled or run.
#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "mas"))]
mod sandboxed {
    use crate::edit::EditDoc;
    use crate::print::spool::{PrinterInfo, SpoolError, SpoolOptions, SpoolReceipt};
    use crate::print::{PrintOptions, PrintReport};
    use std::path::PathBuf;

    /// The CUPS command paths (never executed in sandboxed builds).
    #[derive(Clone, Debug)]
    pub struct CupsBins {
        pub lp: PathBuf,
        pub lpstat: PathBuf,
        pub lpoptions: PathBuf,
    }

    impl CupsBins {
        pub fn system() -> Self {
            CupsBins { lp: PathBuf::from("lp"), lpstat: PathBuf::from("lpstat"), lpoptions: PathBuf::from("lpoptions") }
        }
    }

    fn unsupported<T>() -> std::result::Result<T, SpoolError> {
        Err(SpoolError::unsupported("printing to a printer is not supported in this sandboxed build"))
    }

    pub fn list_printers_with(_: &CupsBins) -> std::result::Result<Vec<PrinterInfo>, SpoolError> {
        unsupported()
    }

    pub fn default_printer_with(_: &CupsBins) -> std::result::Result<Option<String>, SpoolError> {
        unsupported()
    }

    pub fn submit_document_with(
        _: &CupsBins,
        _: &EditDoc,
        _: &PrintOptions,
        _: &SpoolOptions,
    ) -> std::result::Result<(SpoolReceipt, PrintReport), SpoolError> {
        unsupported()
    }
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), feature = "mas"))]
pub use sandboxed::{CupsBins, default_printer_with, list_printers_with, submit_document_with};
