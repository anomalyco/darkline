//! Media: what a document's screens, RichMedia, movies and sounds are, and their bytes.

use crate::Global;
use crate::input::{Common, Input};
use crate::out::{Fail, line, note, print_json, schema};
use clap::Args;
use reader_ops::inspect::MediaItem;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Args, Debug)]
pub struct MediaArgs {
    #[command(flatten)]
    pub common: Common,
    /// Extract every listed item, or only these (1-based, as listed); without a value, all.
    #[arg(long, value_name = "INDEX|all", num_args = 0..=1, default_missing_value = "all", requires = "output")]
    pub extract: Option<String>,
    /// Directory for --extract (created if missing).
    #[arg(short = 'o', long = "output", value_name = "DIR", requires = "extract")]
    pub output: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Extracted {
    index: usize,
    path: String,
    bytes: u64,
    mime: String,
}

/// `reader.media/1`
#[derive(Serialize, JsonSchema)]
pub struct MediaDoc {
    schema: String,
    file: String,
    /// Every media annotation in the document (not only those listed).
    count: usize,
    /// The listing stopped at 5000 items.
    truncated: bool,
    items: Vec<MediaItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    extracted: Vec<Extracted>,
}

/// The indexes `--extract` names: all listed, or the numbers given (commas and ranges).
fn wanted(spec: &str, count: usize, listed: usize) -> Result<Vec<usize>, Fail> {
    if spec.eq_ignore_ascii_case("all") {
        return Ok((1..=listed).collect());
    }
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = match part.split_once('-') {
            Some((a, b)) => (a.parse::<usize>(), b.parse::<usize>()),
            None => {
                let n = part.parse::<usize>().map_err(|_| Fail::usage(format!("--extract `{spec}` isn't an index or all")))?;
                (Ok(n), Ok(n))
            }
        };
        let (Ok(from), Ok(to)) = (from, to) else { return Err(Fail::usage(format!("--extract `{spec}` isn't an index or a range"))) };
        if from == 0 || to == 0 || from > to {
            return Err(Fail::usage(format!("--extract `{part}`: indexes start at 1")));
        }
        if to > count {
            return Err(Fail::usage(format!("media {to} doesn't exist (the document has {count})")));
        }
        for i in from..=to {
            if i > listed {
                return Err(Fail::unsupported(format!("media {i} is past the first {listed} listed; give --pages to narrow the listing")));
            }
            out.push(i);
        }
    }
    if out.is_empty() {
        return Err(Fail::usage("--extract needs an index, a range or all"));
    }
    out.dedup();
    Ok(out)
}

/// The file name an item is written as: the document's stem, its index, and the extension the
/// bytes' own heading asks for. Never active content's extension, whatever the document says.
fn file_name(input: &str, index: usize, extension: &str, mime: &str) -> Result<String, Fail> {
    let ext = extension.trim().trim_start_matches('.').to_ascii_lowercase();
    let ext = if !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()) { ext } else { "bin".into() };
    if matches!(ext.as_str(), "swf" | "html" | "htm" | "xhtml" | "svg" | "pdf" | "exe" | "com" | "bat" | "cmd" | "js" | "jar") {
        return Err(Fail::unsupported(format!("media {index} would be written as .{ext}: that isn't a media file")));
    }
    let base = input.rsplit(['/', '\\']).next().unwrap_or("media");
    let stem = super::inspect::safe_name(base, "media");
    let stem = stem.rsplit_once('.').map(|(s, _)| s.to_string()).unwrap_or(stem);
    // The same name the player would save it as: the document's stem, its index, and the
    // extension the clip's own format asks for (a legacy sound's WAV included).
    let raw = format!("{stem}-media{index}.{ext}");
    let format = reader_core::media::format_from_mime(mime);
    Ok(reader_core::media::safe_file_name(Some(&raw), format, &format!("media-{index}.{ext}")))
}

pub fn run(a: &MediaArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input: &Input| {
        let insp = input.inspector()?;
        let pages = a.common.pages(input)?;
        let report = insp.media(&pages)?;
        let mut extracted = Vec::new();
        if let Some(spec) = &a.extract {
            let dir = a.output.as_deref().ok_or_else(|| Fail::usage("--extract writes files: give -o DIR"))?;
            let picks = wanted(spec, report.count, report.items.len())?;
            crate::confine::write(dir)?;
            std::fs::create_dir_all(dir).map_err(|e| Fail::io(format!("{dir}: {e}")))?;
            let mut used = HashSet::new();
            for item in report.items.iter().filter(|x| picks.contains(&x.index)) {
                // Written to a temporary stream first: nothing lands in the directory when the
                // clip is refused (an SWF, a URL, a form).
                let mut bytes = Vec::new();
                let meta = insp.write_media(item.index, &mut bytes)?;
                let mut name = file_name(&input.name, item.index, &meta.extension, &meta.mime)?;
                if !used.insert(name.clone()) {
                    let (stem, ext) = name.rsplit_once('.').unwrap_or((name.as_str(), "bin"));
                    name = format!("{stem}-{}.{ext}", item.index);
                    used.insert(name.clone());
                }
                let path = Path::new(dir).join(&name).to_string_lossy().into_owned();
                crate::write::write_file(&path, &bytes)?;
                extracted.push(Extracted { index: item.index, path, bytes: bytes.len() as u64, mime: meta.mime });
            }
        }
        if g.json {
            return print_json(&MediaDoc { schema: schema("media"), file: input.name.clone(), count: report.count, truncated: report.truncated, items: report.items, extracted });
        }
        if report.count == 0 {
            note(format!("{}: no media", input.name));
        }
        for x in &report.items {
            let what = x.clip.as_ref().and_then(|c| c.file.clone().or_else(|| c.name.clone())).or_else(|| x.title.clone()).unwrap_or_default();
            let mime = x.clip.as_ref().and_then(|c| c.mime.clone()).unwrap_or_default();
            let size = x.clip.as_ref().and_then(|c| c.size).map(|n| format!("{n} bytes")).unwrap_or_default();
            let gap = if size.is_empty() { "" } else { "  " };
            line(format!("{:>4}  page {:<5} {:<9} {:<11} {}{}{}", x.index, x.page, x.kind, mime, what, gap, size))?;
        }
        if report.truncated {
            note(format!("{}: {} media; the first {} are listed", input.name, report.count, report.items.len()));
        }
        for e in &extracted {
            line(format!("extracted {} ({}, {} bytes)", e.path, e.mime, e.bytes))?;
        }
        Ok(())
    })
}