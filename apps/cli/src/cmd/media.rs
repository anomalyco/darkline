//! Media: what a document's screens, RichMedia, movies and sounds are, and their bytes.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each_saved};
use crate::input::{Common, Input};
use crate::out::{Fail, line, note, print_json, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_ops::edit::media_author::{ScreenMediaSpec, SoundAnnotSpec};
use reader_ops::edit::{Op, OpResult, SaveOptions, layers, picture::ImageData};
use reader_ops::inspect::MediaItem;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

#[derive(Subcommand, Debug)]
pub enum MediaAction {
    /// Add a sound (a /Sound annotation) or a screen playing an audio file to a page.
    Add(MediaAddArgs),
}

/// What `media add` writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AddKind {
    /// A /Sound for a WAV file, a Screen for a compressed audio file.
    Auto,
    /// A /Sound annotation (a WAV file).
    Sound,
    /// A /Screen playing the file through a rendition.
    Screen,
}

#[derive(Args, Debug)]
pub struct MediaAddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The audio file: a WAV for --kind sound; MP3, M4A, OGG, WAV, FLAC, MP4 or WebM for a screen.
    #[arg(long, value_name = "PATH")]
    pub file: String,
    /// A /Sound for a WAV file, a Screen for a compressed audio file, or let the file decide.
    #[arg(long, value_enum, default_value = "auto")]
    pub kind: AddKind,
    /// Its area, page points from the displayed top-left: x,y,w,h (with --hidden, [2, 2, 1, 1]).
    #[arg(long = "box", value_name = "X,Y,W,H")]
    pub rect: Option<String>,
    /// Its title (/T).
    #[arg(long)]
    pub title: Option<String>,
    /// `/F` 2: present but never drawn or clicked (a target for a link).
    #[arg(long)]
    pub hidden: bool,
    /// A PNG or JPEG poster for `/AP /N`.
    #[arg(long, value_name = "PATH")]
    pub poster: Option<String>,
    /// Show player controls (a screen; default true).
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
    pub controls: Option<bool>,
    /// Play as soon as the page shows it (a screen).
    #[arg(long)]
    pub auto_play: bool,
    /// 0 (silent) to 1.
    #[arg(long)]
    pub volume: Option<f64>,
    /// Play it again and again.
    #[arg(long)]
    pub repeat: bool,
    /// The layer it belongs to (`/OC`), by id (`"12 0"`) or exact name.
    #[arg(long, value_name = "ID|NAME")]
    pub layer: Option<String>,
}

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct MediaArgs {
    #[command(subcommand)]
    pub action: Option<MediaAction>,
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

/// `x,y,w,h` as a page-space rectangle.
fn box_of(s: &str) -> Result<[f64; 4], Fail> {
    let v: Vec<f64> = s.split(',').map(|p| p.trim().parse::<f64>().map_err(|_| ())).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("--box `{s}` is not x,y,w,h")))?;
    match v[..] {
        [x, y, w, h] if w > 0.0 && h > 0.0 && v.iter().all(|n| n.is_finite()) => Ok([x, y, x + w, y + h]),
        _ => Err(Fail::usage(format!("--box `{s}` needs x,y,w,h with a positive size"))),
    }
}

fn read_image(path: &str) -> Result<ImageData, Fail> {
    crate::confine::read(path)?;
    let bytes = std::fs::read(path).map_err(|e| Fail::usage(format!("couldn't read {path}: {e}")))?;
    if bytes.is_empty() {
        return Err(Fail::usage(format!("{path} is empty")));
    }
    let name = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "poster.png".into());
    Ok(ImageData { name, bytes: Arc::new(bytes) })
}

fn media_add(a: &MediaAddArgs, g: &Global) -> Result<(), Fail> {
    crate::confine::read(&a.file)?;
    let bytes = std::fs::read(&a.file).map_err(|e| Fail::usage(format!("couldn't read {}: {e}", a.file)))?;
    if bytes.is_empty() {
        return Err(Fail::usage(format!("{} is empty", a.file)));
    }
    let file_name = Path::new(&a.file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| a.file.clone());
    let format = match reader_core::media::sniff(&bytes) {
        reader_core::media::Sniff::Media(f) => Some(f),
        reader_core::media::Sniff::Denied(why) => return Err(Fail::usage(format!("{file_name} is {why}, not audio"))),
        reader_core::media::Sniff::Unknown => None,
    };
    // Auto: a WAV is a /Sound unless the caller asked for a player (controls or autoplay); every
    // other container is a /Screen, since a /Sound stream can't carry it.
    let kind = match a.kind {
        AddKind::Sound => AddKind::Sound,
        AddKind::Screen => AddKind::Screen,
        AddKind::Auto => match format {
            Some(f) if f.mime == "audio/wav" && !a.controls.unwrap_or(false) && !a.auto_play => AddKind::Sound,
            _ => AddKind::Screen,
        },
    };
    let rect = match (&a.rect, a.hidden) {
        (Some(s), _) => box_of(s)?,
        (None, true) => [2.0, 2.0, 3.0, 3.0],
        (None, false) => return Err(Fail::usage("give --box x,y,w,h (or --hidden for a target a link activates)")),
    };
    if let Some(v) = a.volume && !(0.0..=1.0).contains(&v) {
        return Err(Fail::usage("--volume is 0 (silent) to 1"));
    }
    let poster = a.poster.as_deref().map(read_image).transpose()?;
    let bytes = Arc::new(bytes);
    let new_ref = std::cell::Cell::new(None);
    edit_each_saved(
        "media add",
        &a.files,
        g,
        |_, doc| {
            let page = a.page.checked_sub(1).filter(|p| *p < doc.page_count()).ok_or_else(|| Fail::usage(format!("page {} is not in the document ({} pages)", a.page, doc.page_count())))?;
            let ocg = match &a.layer {
                Some(layer) => Some(layers::find_layer(doc, layer).map_err(Fail::from)?),
                None => None,
            };
            let r = match kind {
                AddKind::Sound => {
                    let spec = SoundAnnotSpec {
                        page,
                        rect,
                        bytes: bytes.clone(),
                        title: a.title.clone(),
                        icon: None,
                        hidden: a.hidden,
                        color: None,
                        ocg,
                        poster: poster.clone(),
                    };
                    doc.apply(Op::AddSound { spec }).map_err(Fail::from)?
                }
                _ => {
                    let spec = ScreenMediaSpec {
                        page,
                        rect,
                        file_name: file_name.clone(),
                        bytes: bytes.clone(),
                        title: a.title.clone(),
                        hidden: a.hidden,
                        show_controls: a.controls.unwrap_or(true),
                        volume: a.volume,
                        repeat: a.repeat,
                        auto_play: a.auto_play,
                        ocg,
                        poster: poster.clone(),
                    };
                    doc.apply(Op::AddScreenMedia { spec }).map_err(Fail::from)?
                }
            };
            let OpResult::Annot(annot) = r else {
                return Err(Fail::usage("not an annotation"));
            };
            new_ref.set(Some(annot));
            Ok((SaveOptions::default(), serde_json::json!({"page": a.page, "kind": if kind == AddKind::Sound { "sound" } else { "screen" }}), vec![]))
        },
        |saved, details| {
            if let Some(r) = new_ref.take() {
                let (num, gn) = saved.saved_ref(r);
                details["id"] = serde_json::json!(format!("{num} {gn}"));
            }
        },
    )
}

pub fn run(a: &MediaArgs, g: &Global) -> Result<(), Fail> {
    if let Some(action) = &a.action {
        return match action {
            MediaAction::Add(a) => media_add(a, g),
        };
    }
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