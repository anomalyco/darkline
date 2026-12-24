//! `scan`: scanning into PDF through reader-scan, in this process (the app needn't run). A run
//! prints one JSON event a page (`reader.scan-event/1`) and ends with the PDF written; with
//! `--session` the pages wait in a private folder between steps (more pages, the backs, a jam
//! cleared) until `--finish` recognises their text and writes the PDF. The scanner is claimed for
//! the session ([`reader_scan::lock`]), so another session, the app included, finds it busy.
//!
//! MCP's `scan_start`, `scan_wait`, `scan_continue` and `scan_finish` run the same steps on a
//! thread of the MCP server ([`mcp_tools`], [`mcp_call`]).

use crate::Global;
use crate::out::{Fail, line, note, print_json, r2, schema};
use clap::{Args, Subcommand, ValueEnum};
use reader_ops::edit::{self, EditDoc, LayerWord, Op, SaveOptions, ScanPage};
use reader_scan::process::{ColourChoice, Options, process};
use reader_scan::{Cancel, ColourMode, DeviceId, Event, ErrorKind, Feeder, Scanners, Settings, Side, Size, Source};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ScanArgs {
    #[command(subcommand)]
    pub sub: Option<ScanSub>,
    #[command(flatten)]
    pub run: RunArgs,
}

#[derive(Subcommand, Debug)]
pub enum ScanSub {
    /// Scanners on the network and this computer: id, name, connection, sources, two-sided, resolutions, colour modes, whether paper is loaded.
    Devices(DevicesArgs),
    /// A scanner's state, its feeder's paper (loaded, empty, jam, double feed, cover open) and the session holding it.
    Status(StatusArgs),
}

#[derive(Args, Debug)]
pub struct DevicesArgs {
    /// How long to look, in seconds.
    #[arg(long, default_value_t = 3.0)]
    pub timeout: f32,
}

#[derive(Args, Debug)]
pub struct StatusArgs {
    /// The scanner: its id from `scan devices`, part of its name, or its address.
    pub device: String,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceArg {
    Feeder,
    Glass,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum ColourArg {
    /// Each page as it needs: colour, grey, or black and white.
    Auto,
    Colour,
    Grey,
    Bw,
}

/// A run's settings and where its pages go.
#[derive(Args, Debug, Clone)]
pub struct RunArgs {
    /// The scanner: its id from `scan devices`, part of its name, or its address (default: the only one found).
    pub device: Option<String>,
    /// Where the paper is (default: the feeder when it has paper, else the glass).
    #[arg(long, value_enum)]
    pub source: Option<SourceArg>,
    /// Both sides of each sheet (a feeder that does it).
    #[arg(long)]
    pub two_sided: bool,
    #[arg(long, value_enum, default_value_t = ColourArg::Auto)]
    pub colour: ColourArg,
    /// Resolution, dots per inch (the scanner's nearest is used).
    #[arg(long, default_value_t = 300)]
    pub dpi: u32,
    /// Paper: a4, letter, legal, or WxH in points (default: the scanner's largest for the source).
    #[arg(long)]
    pub size: Option<String>,
    /// Write the pages as a new PDF.
    #[arg(short, long, value_name = "OUT.pdf")]
    pub output: Option<String>,
    /// Add the pages to this PDF (an incremental update).
    #[arg(long, value_name = "FILE.pdf", conflicts_with = "output")]
    pub into: Option<String>,
    /// With --into: after this page, 1-based (default: at the end).
    #[arg(long, requires = "into")]
    pub after: Option<usize>,
    /// Keep the pages in a session for later steps (more pages, the backs, a jam cleared): its id, letters, digits, - and _.
    #[arg(long)]
    pub session: Option<String>,
    /// Sheets expected: fewer is a warning and done.complete false (a double feed may have hidden one).
    #[arg(long, value_name = "N")]
    pub expect: Option<u32>,
    /// Scan more into the session, with its settings (after loading paper or clearing a jam).
    #[arg(long = "continue", requires = "session")]
    pub cont: bool,
    /// End the session: recognise the pages' text and write the PDF.
    #[arg(long, requires = "session", conflicts_with = "cont")]
    pub finish: bool,
    /// Keep blank pages (they're left out by default).
    #[arg(long)]
    pub keep_blank: bool,
    /// Keep the scanner's own JPEG for colour and grey pages (not straightened or cropped).
    #[arg(long)]
    pub images: bool,
    /// Don't recognise text (no text layer).
    #[arg(long)]
    pub no_ocr: bool,
    /// Text recognition's language hints, BCP-47 (`en`, `de`, `ja`); repeat or comma-separate. Default: automatic.
    #[arg(long, value_delimiter = ',')]
    pub lang: Vec<String>,
}

/// `reader.scan-devices/1`
#[derive(Serialize, JsonSchema)]
pub struct DevicesDoc {
    schema: String,
    devices: Vec<DeviceDoc>,
}

#[derive(Serialize, JsonSchema)]
struct DeviceDoc {
    /// Pass it as DEVICE.
    id: String,
    name: String,
    /// `escl`, `sane`, `ica`, `wia`.
    backend: String,
    /// `network`, `usb` or `unknown`.
    connection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    /// `glass`, `feeder`.
    sources: Vec<&'static str>,
    two_sided: bool,
    dpi: Vec<u32>,
    /// `colour`, `grey`, `bw`.
    modes: Vec<&'static str>,
    /// Paper in the feeder, when the scanner says (`null`: it can't tell, or has no feeder).
    paper_loaded: Option<bool>,
    /// Why its capabilities couldn't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// `reader.scan-status/1`
#[derive(Serialize, JsonSchema)]
pub struct StatusDoc {
    schema: String,
    device: String,
    name: String,
    /// `idle`, `busy`, `warming_up`, `stopped` or `unknown`.
    state: String,
    /// `loaded`, `empty`, `jam`, `double_feed`, `cover_open` or `unknown`; `null` without a feeder.
    feeder: Option<String>,
    /// Who holds the scanner, if anyone.
    #[serde(skip_serializing_if = "Option::is_none")]
    held_by: Option<HeldBy>,
}

#[derive(Serialize, JsonSchema)]
struct HeldBy {
    owner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
}

/// `reader.scan-event/1`, one a line: `started`, `page` (each page kept or left out as blank),
/// `warning`, `waiting` (the run stopped for the person at the scanner: paper, a jam, a double
/// feed, the cover; the session goes on with --continue), `text` (a page's recognised text, when
/// finishing) and `done` (the PDF written).
#[derive(Serialize, JsonSchema, Default, Clone, Debug)]
pub struct ScanEvent {
    schema: String,
    event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// started: `feeder` or `glass`.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    two_sided: Option<bool>,
    /// page, text: its number in the session (1-based; for text, in the PDF).
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<u32>,
    /// page: `front` or `back`.
    #[serde(skip_serializing_if = "Option::is_none")]
    side: Option<String>,
    /// page: `colour`, `grey` or `bw`.
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<String>,
    /// page: `jpeg`, `jbig2` or `g4`.
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<String>,
    /// page: encoded bytes; done: the file's.
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// page: blank (left out unless --keep-blank).
    #[serde(skip_serializing_if = "Option::is_none")]
    blank: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed: Option<bool>,
    /// page: degrees straightened.
    #[serde(skip_serializing_if = "Option::is_none")]
    skew: Option<f32>,
    /// page: the page's turn to show it upright.
    #[serde(skip_serializing_if = "Option::is_none")]
    rotate: Option<u16>,
    /// waiting: `paper`, `jam`, `double_feed` or `cover_open`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// warning, waiting: a stable code.
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    /// done: pages added; waiting: pages kept so far.
    #[serde(skip_serializing_if = "Option::is_none")]
    pages: Option<usize>,
    /// done: sheets fed (fronts).
    #[serde(skip_serializing_if = "Option::is_none")]
    sheets: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blank_removed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    /// done: false when fewer sheets than --expect came, or a run stopped short.
    #[serde(skip_serializing_if = "Option::is_none")]
    complete: Option<bool>,
    /// done: the pages went into an existing file.
    #[serde(skip_serializing_if = "Option::is_none")]
    into: Option<bool>,
}

impl ScanEvent {
    fn new(event: &str, session: &str) -> Self {
        Self { schema: schema("scan-event"), event: event.into(), session: Some(session.into()), ..Default::default() }
    }
}

/// Where the pages go.
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Target {
    New(String),
    Into { file: String, after: Option<usize> },
}

/// A scanned page kept in a session's folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    file: String,
    side: Side,
    page: ScanPageMeta,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ScanPageMeta {
    encoding: edit::ScanEncoding,
    colour: edit::ScanColour,
    width: u32,
    height: u32,
    dpi: f32,
    rotate: u16,
}

/// A session, as its folder keeps it between steps.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Session {
    id: String,
    /// Made for a single run without --session: removed when it ends.
    single: bool,
    device: DeviceId,
    settings: Settings,
    options: Options,
    target: Target,
    expect: Option<u32>,
    keep_blank: bool,
    ocr: bool,
    lang: Vec<String>,
    pages: Vec<Saved>,
    sheets: u32,
    blank_removed: u32,
    /// A run stopped short (a jam, a double feed) and wasn't continued.
    stopped: bool,
}

/// Who holds a scanner, as its lock says to the app: this binary's name.
const OWNER: &str = concat!(env!("CARGO_BIN_NAME"), " scan");

fn state() -> Result<PathBuf, Fail> {
    let dir = reader_scan::lock::state_dir(crate::brand::BUNDLE_ID).ok_or_else(|| Fail::io("no folder for scanning state (HOME isn't set)"))?;
    for d in [dir.clone(), dir.join("locks"), dir.join("sessions")] {
        reader_scan::lock::private_dir(&d).map_err(|e| Fail::io(format!("{}: {e}", d.display())))?;
    }
    Ok(dir)
}

fn session_dir(id: &str) -> Result<PathBuf, Fail> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_') {
        return Err(Fail::usage(format!("--session `{id}`: use letters, digits, - and _ (up to 64)")));
    }
    Ok(state()?.join("sessions").join(id))
}

impl Session {
    fn load(id: &str) -> Result<Session, Fail> {
        let path = session_dir(id)?.join("session.json");
        let text = std::fs::read(&path).map_err(|_| Fail::new("no_session", 2, format!("no scan session `{id}`")).hint("start one with `scan --session ID -o OUT.pdf`"))?;
        serde_json::from_slice(&text).map_err(|e| Fail::io(format!("{}: {e}", path.display())))
    }

    fn save(&self) -> Result<(), Fail> {
        let dir = session_dir(&self.id)?;
        let bytes = serde_json::to_vec(self).map_err(|e| Fail::io(e.to_string()))?;
        write_private(&dir.join("session.json.tmp"), &bytes).and_then(|_| std::fs::rename(dir.join("session.json.tmp"), dir.join("session.json"))).map_err(|e| Fail::io(format!("{}: {e}", dir.display())))
    }

    fn remove(&self) {
        if let Ok(d) = session_dir(&self.id) {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    fn holder(&self) -> reader_scan::lock::Holder {
        reader_scan::lock::Holder { owner: OWNER.into(), session: (!self.single).then(|| self.id.clone()) }
    }
}

/// A file only this user can read (0600), replacing what's there.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    f.write_all(bytes)?;
    reader_ops::pdf::durable::sync_file(&f)
}

fn scan_fail(e: reader_scan::Error) -> Fail {
    let (exit, hint) = match e.kind {
        ErrorKind::NotFound => (7, Some(format!("`{} scan devices` lists the scanners found; one not found can be given by its address", crate::out::BIN))),
        ErrorKind::Busy => (7, Some("another session or another computer is using it; try again when it's done".to_string())),
        ErrorKind::Offline => (7, Some("check it's on and on this network (or plugged in), or give its address".to_string())),
        ErrorKind::NoPaper => (7, Some("load the pages, then scan again".to_string())),
        ErrorKind::PaperJam | ErrorKind::DoubleFeed | ErrorKind::CoverOpen => (7, Some("see to the scanner, put back the sheets not scanned, then continue the session".to_string())),
        ErrorKind::Failed => (7, None),
        ErrorKind::Io => (3, None),
        ErrorKind::Cancelled | ErrorKind::Unsupported => (6, None),
    };
    let f = Fail::new(e.code(), exit, e.message);
    match hint {
        Some(h) => f.hint(h),
        None => f,
    }
}

/// The scanner a DEVICE argument names: an id, part of a discovered scanner's name, or an address.
fn resolve(scanners: &Scanners, arg: Option<&str>) -> Result<DeviceId, Fail> {
    if let Some(id) = arg.and_then(DeviceId::parse).filter(|id| scanners.backends().iter().any(|b| b.name() == id.backend())) {
        return Ok(id);
    }
    let found = scanners.discover(Duration::from_secs(3), &Cancel::new(), &mut |_| {});
    let hits: Vec<_> = match arg {
        None => found.iter().collect(),
        Some(a) => {
            let a = a.to_lowercase();
            found.iter().filter(|d| d.name.to_lowercase().contains(&a) || d.address.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&a))).collect()
        }
    };
    match (hits.as_slice(), arg) {
        ([one], _) => Ok(one.id.clone()),
        ([], Some(a)) if a.contains(['.', ':']) => reader_scan::escl::probe(a).map(|d| d.id).map_err(scan_fail),
        ([], _) => Err(scan_fail(reader_scan::Error::new(ErrorKind::NotFound, match arg {
            Some(a) => format!("no scanner matches `{a}`"),
            None => "no scanner found".into(),
        }))),
        (many, _) => Err(Fail::usage(format!("{} scanners match; name one: {}", many.len(), many.iter().map(|d| format!("{} ({})", d.name, d.id)).collect::<Vec<_>>().join(", ")))),
    }
}

fn size_of(s: &str) -> Result<Size, Fail> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "a4" => Size::A4,
        "letter" => Size::LETTER,
        "legal" => Size { w: 612.0, h: 1008.0 },
        "a5" => Size { w: 419.53, h: 595.28 },
        other => match other.split(['x', 'X']).map(|n| n.trim().parse::<f32>()).collect::<Result<Vec<_>, _>>().as_deref() {
            Ok([w, h]) if *w > 0.0 && *h > 0.0 => Size { w: *w, h: *h },
            _ => return Err(Fail::usage(format!("--size `{s}` is not a4, letter, legal, a5 or WxH (points)"))),
        },
    })
}

pub fn run(a: &ScanArgs, g: &Global) -> Result<(), Fail> {
    match &a.sub {
        Some(ScanSub::Devices(d)) => devices(d, g),
        Some(ScanSub::Status(s)) => status(s, g),
        None => {
            let json = g.json;
            steps(&a.run, &mut |e| emit(&e, json))
        }
    }
}

/// An event, as JSON or a line for people.
fn emit(e: &ScanEvent, json: bool) -> Result<(), Fail> {
    if json {
        return print_json(e);
    }
    let kb = |b: Option<u64>| b.map_or(String::new(), |b| format!("{} KB", b.div_ceil(1024)));
    match e.event.as_str() {
        "started" => line(format!("scanning on {} ({})", e.name.as_deref().unwrap_or(""), e.source.as_deref().unwrap_or(""))),
        "page" if e.removed == Some(true) => line(format!("page {} ({}): blank, left out", e.page.unwrap_or(0), e.side.as_deref().unwrap_or(""))),
        "page" => line(format!("page {} ({}): {}, {}, {}", e.page.unwrap_or(0), e.side.as_deref().unwrap_or(""), e.class.as_deref().unwrap_or(""), e.encoding.as_deref().unwrap_or(""), kb(e.bytes))),
        "warning" => {
            note(format!("warning: {}", e.message.as_deref().unwrap_or("")));
            Ok(())
        }
        "waiting" => line(format!("waiting: {} ({} pages so far; continue with --session {} --continue)", e.message.as_deref().unwrap_or(""), e.pages.unwrap_or(0), e.session.as_deref().unwrap_or(""))),
        "text" => Ok(()),
        "done" => line(format!("{} {} page{} to {} ({}{})", if e.into == Some(true) { "added" } else { "wrote" }, e.pages.unwrap_or(0), if e.pages == Some(1) { "" } else { "s" }, e.file.as_deref().unwrap_or(""), kb(e.bytes), if e.complete == Some(false) { ", incomplete" } else { "" })),
        _ => Ok(()),
    }
}

/// A run, a continued one, or the finish, as the arguments say, events to `sink`.
pub fn steps(a: &RunArgs, sink: &mut dyn FnMut(ScanEvent) -> Result<(), Fail>) -> Result<(), Fail> {
    // A later step may say how many sheets to expect.
    let load = |a: &RunArgs| -> Result<Session, Fail> {
        let mut s = Session::load(a.session.as_deref().unwrap_or_default())?;
        if a.expect.is_some() {
            s.expect = a.expect;
        }
        Ok(s)
    };
    if a.finish {
        let mut s = load(a)?;
        return finish(&mut s, sink);
    }
    let scanners = Scanners::platform();
    let mut s = if a.cont {
        load(a)?
    } else {
        begin(a, &scanners)?
    };
    let claim = reader_scan::lock::claim(&state()?.join("locks"), &s.device, &s.holder()).map_err(scan_fail);
    let claim = match claim {
        Ok(c) => c,
        Err(f) => {
            if s.single {
                s.remove();
            }
            return Err(f);
        }
    };
    let ended = scan_once(&mut s, &scanners, sink);
    s.save()?;
    match ended {
        Ok(()) if s.single => {
            drop(claim);
            let r = finish(&mut s, sink);
            s.remove();
            r
        }
        Ok(()) => Ok(()),
        Err(f) => {
            if s.single {
                // The pages so far are kept: written, and the stop reported after.
                if !s.pages.is_empty() && matches!(f.code, "paper_jam" | "double_feed" | "cover_open") {
                    s.stopped = true;
                    claim.release();
                    let r = finish(&mut s, sink);
                    s.remove();
                    r?;
                    return Err(f);
                }
                claim.release();
                s.remove();
            }
            Err(f)
        }
    }
}

/// A new session: the scanner, the settings, where the pages go.
fn begin(a: &RunArgs, scanners: &Scanners) -> Result<Session, Fail> {
    let target = match (&a.output, &a.into) {
        (Some(o), None) => {
            crate::confine::write(o)?;
            let dir = Path::new(o).parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            if !dir.is_dir() {
                return Err(Fail::io(format!("{}: the directory doesn't exist", dir.display())));
            }
            Target::New(o.clone())
        }
        (None, Some(f)) => {
            crate::confine::read(f)?;
            crate::confine::write(f)?;
            if !Path::new(f).is_file() {
                return Err(Fail::io(format!("{f}: no such file")));
            }
            Target::Into { file: f.clone(), after: a.after }
        }
        _ => return Err(Fail::usage("say where the pages go: -o OUT.pdf or --into FILE.pdf")),
    };
    let (id, single) = match &a.session {
        Some(id) => {
            let dir = session_dir(id)?;
            if dir.join("session.json").exists() {
                return Err(Fail::new("session_exists", 2, format!("scan session `{id}` is already open")).hint("scan more with --continue, or end it with --finish"));
            }
            (id.clone(), false)
        }
        None => (format!("run-{}-{:x}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)), true),
    };
    let device = resolve(scanners, a.device.as_deref())?;
    let mut d = scanners.open(&device).map_err(scan_fail)?;
    let caps = d.capabilities().map_err(scan_fail)?;
    let source = match a.source {
        Some(SourceArg::Feeder) => Source::Feeder,
        Some(SourceArg::Glass) => Source::Flatbed,
        // The feeder when paper is in it (or it can't say and there's no glass), else the glass.
        None => {
            let feeder = caps.source(Source::Feeder).is_some();
            let loaded = feeder && d.status().ok().and_then(|s| s.feeder) == Some(Feeder::Loaded);
            if loaded || (feeder && caps.source(Source::Flatbed).is_none()) { Source::Feeder } else { Source::Flatbed }
        }
    };
    let colour = match a.colour {
        ColourArg::Bw => ColourMode::BlackAndWhite,
        ColourArg::Grey => ColourMode::Grey,
        _ => ColourMode::Colour,
    };
    let settings = Settings { source, duplex: a.two_sided && source == Source::Feeder, colour, dpi: a.dpi, size: a.size.as_deref().map(size_of).transpose()? };
    let options = Options {
        colour: match a.colour {
            ColourArg::Auto => ColourChoice::Auto,
            ColourArg::Colour => ColourChoice::Colour,
            ColourArg::Grey => ColourChoice::Grey,
            ColourArg::Bw => ColourChoice::BlackAndWhite,
        },
        keep_device_images: a.images,
        ..Options::default()
    };
    let s = Session { id, single, device, settings, options, target, expect: a.expect, keep_blank: a.keep_blank, ocr: !a.no_ocr, lang: a.lang.clone(), pages: Vec::new(), sheets: 0, blank_removed: 0, stopped: false };
    reader_scan::lock::private_dir(&session_dir(&s.id)?).map_err(|e| Fail::io(e.to_string()))?;
    s.save()?;
    Ok(s)
}

fn reason_of(kind: ErrorKind) -> Option<&'static str> {
    Some(match kind {
        ErrorKind::NoPaper => "paper",
        ErrorKind::PaperJam => "jam",
        ErrorKind::DoubleFeed => "double_feed",
        ErrorKind::CoverOpen => "cover_open",
        _ => return None,
    })
}

/// One run of the scanner into the session: each page processed as it arrives and kept.
fn scan_once(s: &mut Session, scanners: &Scanners, sink: &mut dyn FnMut(ScanEvent) -> Result<(), Fail>) -> Result<(), Fail> {
    let mut d = scanners.open(&s.device).map_err(scan_fail)?;
    let mut e = ScanEvent::new("started", &s.id);
    e.device = Some(s.device.to_string());
    e.name = Some(d.info().name.clone());
    e.source = Some(if s.settings.source == Source::Feeder { "feeder" } else { "glass" }.into());
    e.two_sided = Some(s.settings.duplex);
    sink(e)?;
    let dir = session_dir(&s.id)?;
    let mut failure: Option<Fail> = None;
    let settings = s.settings.clone();
    let r = d.scan(&settings, &Cancel::new(), &mut |ev| {
        if failure.is_some() {
            return;
        }
        let res = (|| -> Result<(), Fail> {
            match ev {
                Event::Page(p) => {
                    if p.side == Side::Front {
                        s.sheets += 1;
                    }
                    let out = process(&p, &s.options).map_err(scan_fail)?;
                    let n = s.pages.len() as u32 + s.blank_removed + 1;
                    let mut e = ScanEvent::new("page", &s.id);
                    e.page = Some(n);
                    e.side = Some(if p.side == Side::Back { "back" } else { "front" }.into());
                    e.class = Some(match out.class {
                        ColourMode::Colour => "colour",
                        ColourMode::Grey => "grey",
                        ColourMode::BlackAndWhite => "bw",
                    }.into());
                    e.encoding = Some(format!("{:?}", out.image.encoding).to_lowercase());
                    e.bytes = Some(out.image.data.len() as u64);
                    e.blank = Some(out.blank);
                    e.skew = Some(r2(out.skew));
                    e.rotate = Some(out.rotate);
                    let removed = out.blank && !s.keep_blank;
                    e.removed = Some(removed);
                    if removed {
                        s.blank_removed += 1;
                    } else {
                        let sp = out.scan_page();
                        let ext = match sp.encoding {
                            edit::ScanEncoding::Jpeg => "jpg",
                            edit::ScanEncoding::Jbig2 => "jb2",
                            edit::ScanEncoding::G4 => "g4",
                        };
                        let file = format!("{n:04}.{ext}");
                        write_private(&dir.join(&file), &out.image.data).map_err(|e| Fail::io(format!("{file}: {e}")))?;
                        s.pages.push(Saved { file, side: p.side, page: ScanPageMeta { encoding: sp.encoding, colour: sp.colour, width: sp.width, height: sp.height, dpi: sp.dpi, rotate: sp.rotate } });
                        // On disk before it's reported: a crash after this keeps the page.
                        s.save()?;
                    }
                    sink(e)
                }
                Event::Warning(w) => {
                    let mut e = ScanEvent::new("warning", &s.id);
                    e.code = Some(w.kind.code().into());
                    e.message = Some(w.message);
                    sink(e)
                }
                Event::PageStarted { .. } | Event::Done(_) => Ok(()),
            }
        })();
        if let Err(f) = res {
            failure = Some(f);
        }
    });
    if let Some(f) = failure {
        return Err(f);
    }
    match r {
        Ok(_) => {
            s.stopped = false;
            Ok(())
        }
        Err(err) => {
            let reason = reason_of(err.kind);
            if let (Some(reason), false) = (reason, s.single) {
                // The session waits for the person at the scanner; this isn't a failure.
                s.stopped = err.kind != ErrorKind::NoPaper || !s.pages.is_empty();
                let mut e = ScanEvent::new("waiting", &s.id);
                e.reason = Some(reason.into());
                e.code = Some(err.code().into());
                e.message = Some(err.message.clone());
                e.pages = Some(s.pages.len());
                return sink(e);
            }
            Err(scan_fail(err))
        }
    }
}

/// The session's pages into the PDF, their text recognised, and the session closed.
fn finish(s: &mut Session, sink: &mut dyn FnMut(ScanEvent) -> Result<(), Fail>) -> Result<(), Fail> {
    if s.pages.is_empty() {
        let f = Fail::new("no_pages", 7, "nothing was scanned in this session");
        if !s.single {
            return Err(f.hint("scan with --continue first, or leave the session to lapse"));
        }
        s.remove();
        return Err(f);
    }
    let dir = session_dir(&s.id)?;
    let pages: Vec<ScanPage> = s
        .pages
        .iter()
        .map(|p| {
            let data = std::fs::read(dir.join(&p.file)).map_err(|e| Fail::io(format!("{}: {e}", p.file)))?;
            let m = &p.page;
            Ok(ScanPage { encoding: m.encoding, colour: m.colour, width: m.width, height: m.height, dpi: m.dpi, rotate: m.rotate, data: reader_ops::pdf::Data::Bytes(data.into()) })
        })
        .collect::<Result<_, Fail>>()?;
    let n = pages.len();
    // The roots (MCP's) may have changed since the session began.
    match &s.target {
        Target::New(o) => crate::confine::write(o)?,
        Target::Into { file, .. } => crate::confine::write(file)?,
    }
    let (mut doc, at, out, in_place, total) = match &s.target {
        Target::New(o) => (edit::scans_to_pdf(&pages).map_err(Fail::from)?, 0, o.clone(), false, n),
        Target::Into { file, after } => {
            let input = crate::input::Input::open(file, None)?;
            let mut doc = crate::cmd::edit::open(&input, None)?;
            let count = doc.pages().len();
            let at = after.unwrap_or(count).min(count);
            doc.apply(Op::InsertScans { at, pages }).map_err(|e| Fail::from(e).file(file))?;
            (doc, at, file.clone(), true, count + n)
        }
    };
    if s.ocr {
        text_layer(s, &mut doc, at, n, sink)?;
    }
    let w = crate::write::WriteOpts::default();
    // Scanned into a file encrypted only to restrict it (one that needs a password doesn't open
    // here): it keeps its restrictions.
    let encrypt = if in_place { reader_ops::pdf::crypt::kept(doc.source(0)).map_err(Fail::from)? } else { None };
    let written = crate::cmd::edit::save_doc(&doc, &out, in_place, &w, SaveOptions { object_streams: Some(true), encrypt, ..Default::default() }, total)?;
    let short = s.expect.filter(|&e| s.sheets < e);
    if let Some(e) = short {
        let mut w = ScanEvent::new("warning", &s.id);
        w.code = Some("fewer_sheets".into());
        w.message = Some(format!("expected {e} sheets, got {}", s.sheets));
        sink(w)?;
    }
    let mut e = ScanEvent::new("done", &s.id);
    e.pages = Some(n);
    e.sheets = Some(s.sheets);
    e.blank_removed = Some(s.blank_removed);
    e.file = Some(out);
    e.bytes = Some(written.bytes);
    e.complete = Some(short.is_none() && !s.stopped);
    e.into = Some(in_place);
    sink(e)?;
    if let Ok(c) = reader_scan::lock::claim(&state()?.join("locks"), &s.device, &s.holder()) {
        c.release();
    }
    s.remove();
    Ok(())
}

/// The new pages' text, recognised by the platform's engine and laid over them. Without an engine
/// (PP-OCR's models not installed), a warning, and the PDF has no text layer.
fn text_layer(s: &Session, doc: &mut EditDoc, at: usize, n: usize, sink: &mut dyn FnMut(ScanEvent) -> Result<(), Fail>) -> Result<(), Fail> {
    let engine = match reader_core::OcrEngine::platform_default(None, s.lang.clone(), false) {
        Ok(e) => e,
        Err(e) => {
            let mut w = ScanEvent::new("warning", &s.id);
            w.code = Some("no_text".into());
            w.message = Some(format!("the pages' text wasn't recognised: {}", e.message));
            return sink(w);
        }
    };
    let bytes = doc.to_bytes(&SaveOptions { new_file: true, ..Default::default() }).map_err(Fail::from)?;
    let read = reader_core::Document::from_bytes(bytes, None).map_err(Fail::from)?;
    let pages: Vec<usize> = (at..at + n).collect();
    let params = reader_core::OcrParams { force: true, dpi: 300.0 };
    let results = crate::out::par_map(&pages, 2, |&p| read.recognize(p, &engine, params, &reader_core::CancelToken::new()));
    let mut ops = Vec::with_capacity(pages.len());
    let mut events = Vec::with_capacity(pages.len());
    for (&p, r) in pages.iter().zip(results) {
        let ocr = match r {
            Ok(o) => o,
            Err(e) => {
                let mut w = ScanEvent::new("warning", &s.id);
                w.code = Some("no_text".into());
                w.message = Some(format!("page {}: text not recognised: {}", p + 1, e.message));
                sink(w)?;
                continue;
            }
        };
        let words = LayerWord::from_ocr(&ocr);
        ops.push(Op::AddTextLayer { page: p, words });
        let mut e = ScanEvent::new("text", &s.id);
        e.page = Some(p as u32 + 1);
        e.text = Some(ocr.lines.iter().map(|l| l.text()).collect::<Vec<_>>().join("\n"));
        events.push(e);
    }
    doc.apply_batch(ops).map_err(Fail::from)?;
    for e in events {
        sink(e)?;
    }
    Ok(())
}

fn devices(a: &DevicesArgs, g: &Global) -> Result<(), Fail> {
    let scanners = Scanners::platform();
    let found = scanners.discover(Duration::from_secs_f32(a.timeout.clamp(0.1, 60.0)), &Cancel::new(), &mut |_| {});
    // Each scanner's capabilities and paper, all at once.
    let docs: Vec<DeviceDoc> = std::thread::scope(|sc| {
        let handles: Vec<_> = found
            .iter()
            .map(|d| {
                let scanners = &scanners;
                sc.spawn(move || {
                    let mut doc = DeviceDoc {
                        id: d.id.to_string(),
                        name: d.name.clone(),
                        backend: d.id.backend().to_string(),
                        connection: format!("{:?}", d.connection).to_lowercase(),
                        uuid: d.uuid.clone(),
                        address: d.address.clone(),
                        sources: vec![],
                        two_sided: false,
                        dpi: vec![],
                        modes: vec![],
                        paper_loaded: None,
                        error: None,
                    };
                    match scanners.open(&d.id).and_then(|mut dev| Ok((dev.capabilities()?, dev.status().ok()))) {
                        Ok((caps, st)) => {
                            for c in &caps.sources {
                                doc.sources.push(if c.source == Source::Feeder { "feeder" } else { "glass" });
                                doc.two_sided |= c.duplex;
                                doc.dpi.extend(&c.resolutions);
                                for m in &c.colour_modes {
                                    let m = match m {
                                        ColourMode::Colour => "colour",
                                        ColourMode::Grey => "grey",
                                        ColourMode::BlackAndWhite => "bw",
                                    };
                                    if !doc.modes.contains(&m) {
                                        doc.modes.push(m);
                                    }
                                }
                            }
                            doc.dpi.sort_unstable();
                            doc.dpi.dedup();
                            doc.paper_loaded = st.and_then(|s| s.feeder).and_then(|f| match f {
                                Feeder::Loaded => Some(true),
                                Feeder::Empty => Some(false),
                                _ => None,
                            });
                        }
                        Err(e) => doc.error = Some(e.message),
                    }
                    doc
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    if g.json {
        return print_json(&DevicesDoc { schema: schema("scan-devices"), devices: docs });
    }
    if docs.is_empty() {
        note("no scanner found");
    }
    for d in docs {
        line(format!("{}  {} ({}, {})", d.id, d.name, d.connection, if d.sources.is_empty() { "?".into() } else { d.sources.join(", ") }))?;
    }
    Ok(())
}

fn status(a: &StatusArgs, g: &Global) -> Result<(), Fail> {
    let scanners = Scanners::platform();
    let id = resolve(&scanners, Some(&a.device))?;
    let mut d = scanners.open(&id).map_err(scan_fail)?;
    let st = d.status().map_err(scan_fail)?;
    let held = state().ok().and_then(|dir| reader_scan::lock::holder(&dir.join("locks"), &id)).map(|h| HeldBy { owner: h.owner, session: h.session });
    let doc = StatusDoc {
        schema: schema("scan-status"),
        device: id.to_string(),
        name: d.info().name.clone(),
        state: format!("{:?}", st.state).to_lowercase().replace("warmingup", "warming_up"),
        feeder: st.feeder.map(|f| match f {
            Feeder::Loaded => "loaded",
            Feeder::Empty => "empty",
            Feeder::Jam => "jam",
            Feeder::DoubleFeed => "double_feed",
            Feeder::CoverOpen => "cover_open",
            Feeder::Unknown => "unknown",
        }.to_string()),
        held_by: held,
    };
    if g.json {
        return print_json(&doc);
    }
    line(format!("{}: {}{}{}", doc.name, doc.state, doc.feeder.as_deref().map_or(String::new(), |f| format!(", feeder {f}")), doc.held_by.as_ref().map_or(String::new(), |h| format!(", held by {}", h.owner))))
}

/// MCP's session steps (`scan_wait` and the rest): their arguments, as clap would parse them.
#[derive(Args, Debug)]
struct WaitArgs {
    /// The session `scan_start` gave.
    #[arg(long)]
    session: String,
    /// Seconds to wait for something new (at most 60).
    #[arg(long, default_value_t = 30)]
    timeout_s: u64,
}

#[derive(Args, Debug)]
struct StepArgs {
    /// The session `scan_start` gave.
    #[arg(long)]
    session: String,
    /// Sheets expected: fewer is a warning and done.complete false.
    #[arg(long, value_name = "N")]
    expect: Option<u32>,
}

/// A session MCP runs: its events so far, and whether its scanner is busy.
#[derive(Default)]
struct Live {
    state: std::sync::Mutex<LiveState>,
    changed: std::sync::Condvar,
}

#[derive(Default)]
struct LiveState {
    events: Vec<serde_json::Value>,
    seen: usize,
    running: bool,
    /// When it last stopped or was waited on (for forgetting it, SESSION_IDLE).
    touched: Option<std::time::Instant>,
}

static LIVE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<Live>>>> = std::sync::LazyLock::new(Default::default);

/// Sessions scanning at once (each runs on a thread of its own while it scans); one more is
/// refused until one stops.
const MAX_RUNNING: usize = 4;
/// A session that stopped is forgotten after this long without a call (its events and its
/// entry), so sessions never finished don't pile up.
const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);

/// `mcp --allow-any-scanner`: the scan tools may reach any address a call names.
pub static ALLOW_ANY_SCANNER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The scanners `scan_devices` found in this server (their ids and addresses): what a call may
/// name without `--allow-any-scanner`.
static DISCOVERED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Whether an MCP call may scan with `device`: never one that reads as a flag; an id or an
/// address (where any network service could be named: this machine's own, a cloud's metadata
/// service, on a prompt's say-so) only when this server found it, or the server allows any. Names
/// (matched against what discovery finds) are fine.
fn mcp_device(d: &str) -> Result<(), Fail> {
    if d.starts_with('-') {
        return Err(Fail::usage(format!("not a scanner: {d}")));
    }
    let explicit = match DeviceId::parse(d) {
        // Any id this server didn't discover is explicit — a SANE net:/airscan: id names a remote target the same way an escl: address does.
        Some(_) => true,
        None => d.contains(['.', ':', '/']),
    };
    if explicit && !ALLOW_ANY_SCANNER.load(std::sync::atomic::Ordering::Relaxed) && !DISCOVERED.lock().unwrap_or_else(|e| e.into_inner()).contains(d) {
        return Err(Fail::new("not_discovered", 2, format!("{d} isn't a scanner scan_devices found")).hint("call scan_devices and name a device it lists (or start the server with --allow-any-scanner)"));
    }
    Ok(())
}

fn tool(name: &str, desc: &str, schema: serde_json::Value, read_only: bool) -> reader_mcp::Tool {
    // They talk to scanners on the network (an open world); a step that scans or writes a file
    // isn't the same twice, and writing can replace a file.
    reader_mcp::Tool::new(name, desc, schema, !read_only, true)
}

/// The scan tools: `scan_devices` and `scan_status` (the subcommands), and a session's steps:
/// `scan_start` returns at once, `scan_wait` long-polls its events, `scan_continue` scans more
/// after the person at the scanner sees to it, `scan_finish` writes the PDF.
pub fn mcp_tools() -> Vec<reader_mcp::Tool> {
    use clap::CommandFactory;
    let mut root = crate::Cli::command();
    root.build();
    let Some(scan) = root.find_subcommand("scan") else { return Vec::new() };
    let sub = |n: &str| scan.find_subcommand(n).map(|c| (c.get_about().map(|a| a.to_string()).unwrap_or_default(), crate::mcp::input_schema(c, &[])));
    let mut out = Vec::new();
    for (name, n) in [("scan_devices", "devices"), ("scan_status", "status")] {
        if let Some((about, schema)) = sub(n) {
            out.push(tool(name, &format!("{about} Returns {} JSON.", schema_name(n)), schema, true));
        }
    }
    let wait = <WaitArgs as Args>::augment_args(clap::Command::new("scan_wait"));
    let step = <StepArgs as Args>::augment_args(clap::Command::new("scan_step"));
    out.push(tool(
        "scan_start",
        "Start scanning into a PDF (-o, or --into a file); returns {session} at once while the scanner runs. Pages are straightened, cropped, turned upright, blank ones left out, each black and white (lossless JBIG2), grey or colour (JPEG). Then call scan_wait for the events (reader.scan-event/1); a \"waiting\" event means the person at the scanner must load paper or clear a jam: ask them, then call scan_continue. scan_finish recognises the text and writes the PDF.",
        crate::mcp::input_schema(scan, &["continue", "finish"]),
        false,
    ));
    out.push(tool("scan_wait", "New events of a scan session (reader.scan-event/1), waiting up to timeout_s (60 at most) for any; running false when the scanner has stopped (done, or waiting for the person at it).", crate::mcp::input_schema(&wait, &[]), true));
    out.push(tool("scan_continue", "Scan more into a session with its settings, after the person at the scanner loaded paper or cleared a jam; returns at once (then scan_wait).", crate::mcp::input_schema(&step, &[]), false));
    out.push(tool("scan_finish", "End a scan session: wait for its scanner, recognise the pages' text and write the PDF. Returns its events: text per page and done (pages, file, bytes, complete).", crate::mcp::input_schema(&step, &[]), false));
    out
}

fn schema_name(sub: &str) -> String {
    schema(&format!("scan-{sub}"))
}

fn tool_result(v: serde_json::Value, error: bool) -> reader_mcp::Reply {
    let r = reader_mcp::Reply::json(v);
    if error { r.failed() } else { r }
}

/// A result holding what came from outside (recognised text, names scanners announce), marked
/// as the other tools mark document content.
fn untrusted(r: reader_mcp::Reply) -> reader_mcp::Reply {
    r.untrusted()
}

fn tool_error(f: &Fail) -> reader_mcp::Reply {
    tool_result(f.json(), true)
}

/// A scan tool's call; `None` for other tools.
pub fn mcp_call(name: &str, args: &serde_json::Map<String, serde_json::Value>) -> Option<reader_mcp::Reply> {
    let arg_str = |k: &str| args.get(k).map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()));
    Some(match name {
        "scan_devices" | "scan_status" => {
            let mut argv = vec!["scan".to_string(), name.trim_start_matches("scan_").to_string(), "--json".into()];
            if let Some(t) = arg_str("timeout") {
                argv.extend(["--timeout".into(), t]);
            }
            if let Some(d) = arg_str("device") {
                if let Err(f) = mcp_device(&d) {
                    return Some(tool_error(&f));
                }
                argv.extend(["--".into(), d]);
            }
            let (code, cap) = crate::run_captured(&argv, &Global::default());
            let text = String::from_utf8_lossy(if code == 0 { &cap.stdout } else { &cap.stderr }).trim().to_string();
            // What discovery found, for the calls that name a device after.
            if name == "scan_devices"
                && code == 0
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
            {
                let mut found = DISCOVERED.lock().unwrap_or_else(|e| e.into_inner());
                for d in v["devices"].as_array().into_iter().flatten() {
                    found.extend(["id", "address"].iter().filter_map(|k| d[*k].as_str().map(str::to_string)));
                }
            }
            untrusted(match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => tool_result(v, code != 0),
                Err(_) => tool_result(serde_json::json!({"output": text}), code != 0),
            })
        }
        "scan_start" => match start(args) {
            Ok(id) => tool_result(serde_json::json!({"session": id}), false),
            Err(f) => tool_error(&f),
        },
        "scan_wait" => {
            let Some(id) = arg_str("session") else { return Some(tool_error(&Fail::usage("scan_wait needs session"))) };
            let timeout = args.get("timeout_s").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).unwrap_or(30).min(60);
            match wait(&id, Duration::from_secs(timeout)) {
                Ok(v) => untrusted(tool_result(v, false)),
                Err(f) => tool_error(&f),
            }
        }
        "scan_continue" | "scan_finish" => {
            let Some(id) = arg_str("session") else { return Some(tool_error(&Fail::usage(format!("{name} needs session")))) };
            let mut argv = vec!["scan".to_string(), "--session".into(), id.clone(), if name == "scan_finish" { "--finish" } else { "--continue" }.into()];
            if let Some(e) = arg_str("expect") {
                argv.extend(["--expect".into(), e]);
            }
            let run = match parse_run(&argv) {
                Ok(r) => r,
                Err(f) => return Some(tool_error(&f)),
            };
            let r = if name == "scan_continue" { spawn(&id, run).map(|()| serde_json::json!({"session": id})) } else { finish_live(&id, &run) };
            match r {
                Ok(v) => untrusted(tool_result(v, false)),
                Err(f) => tool_error(&f),
            }
        }
        _ => return None,
    })
}

fn parse_run(argv: &[String]) -> Result<RunArgs, Fail> {
    use clap::Parser;
    let full: Vec<String> = std::iter::once(crate::out::BIN.to_string()).chain(argv.iter().cloned()).collect();
    match crate::Cli::try_parse_from(&full) {
        Ok(crate::Cli { command: crate::Command::Scan(ScanArgs { sub: None, run }), .. }) => Ok(run),
        Ok(_) => Err(Fail::usage("not a scan")),
        Err(e) => Err(Fail::usage(e.to_string().lines().next().unwrap_or("bad arguments").to_string())),
    }
}

fn start(args: &serde_json::Map<String, serde_json::Value>) -> Result<String, Fail> {
    if let Some(d) = args.get("device") {
        mcp_device(d.as_str().unwrap_or_default())?;
    }
    let mut argv = crate::mcp::argv("scan", args).map_err(Fail::usage)?;
    argv.retain(|a| a != "--json");
    let mut run = parse_run(&argv)?;
    if run.cont || run.finish {
        return Err(Fail::usage("scan_start starts a session; use scan_continue or scan_finish"));
    }
    // Refused here, at the call, rather than by the run after it returned.
    if let Some(o) = &run.output {
        crate::confine::write(o)?;
    }
    if let Some(f) = &run.into {
        crate::confine::read(f)?;
        crate::confine::write(f)?;
    }
    let id = run.session.clone().unwrap_or_else(|| format!("mcp-{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64)));
    run.session = Some(id.clone());
    spawn(&id, run)?;
    Ok(id)
}

/// Run `run` for session `id` on a thread of its own, its events kept for `scan_wait`.
fn spawn(id: &str, run: RunArgs) -> Result<(), Fail> {
    let live = {
        let mut all = LIVE.lock().unwrap_or_else(|e| e.into_inner());
        // Stopped sessions idle past SESSION_IDLE go; a new one waits for a running one to stop.
        all.retain(|_, l| l.state.lock().unwrap_or_else(|e| e.into_inner()).touched.is_none_or(|t| t.elapsed() < SESSION_IDLE));
        let running = all.values().filter(|l| l.state.lock().unwrap_or_else(|e| e.into_inner()).running).count();
        if running >= MAX_RUNNING && !all.contains_key(id) {
            return Err(Fail::new("scanner_busy", 7, format!("{running} scan sessions are running")).hint("wait for one (scan_wait until running is false) or finish it"));
        }
        let live = all.entry(id.to_string()).or_default().clone();
        let mut st = live.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.running {
            return Err(Fail::new("scanner_busy", 7, format!("session {id} is still scanning")).hint("call scan_wait until running is false"));
        }
        st.running = true;
        drop(st);
        live
    };
    std::thread::spawn(move || {
        let push = |v: serde_json::Value| {
            let mut st = live.state.lock().unwrap_or_else(|e| e.into_inner());
            st.events.push(v);
            live.changed.notify_all();
        };
        // A panic (a page the processing can't cope with) ends the run with an error, not a
        // session that never stops running.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            steps(&run, &mut |e| {
                push(serde_json::to_value(&e).unwrap_or_default());
                Ok(())
            })
        }))
        .unwrap_or_else(|_| Err(Fail::new("internal", 6, "the scan failed unexpectedly; the server goes on").hint("this is a bug; please report it")));
        if let Err(f) = r {
            push(f.json());
        }
        let mut st = live.state.lock().unwrap_or_else(|e| e.into_inner());
        st.running = false;
        st.touched = Some(std::time::Instant::now());
        live.changed.notify_all();
    });
    Ok(())
}

fn live(id: &str) -> Result<std::sync::Arc<Live>, Fail> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned().ok_or_else(|| Fail::new("no_session", 2, format!("no scan session `{id}` in this server")).hint("start one with scan_start"))
}

fn wait(id: &str, timeout: Duration) -> Result<serde_json::Value, Fail> {
    let live = live(id)?;
    let end = std::time::Instant::now() + timeout;
    let mut st = live.state.lock().unwrap_or_else(|e| e.into_inner());
    while st.events.len() == st.seen && st.running {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        st = live.changed.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    let new = st.events[st.seen..].to_vec();
    st.seen = st.events.len();
    if !st.running {
        st.touched = Some(std::time::Instant::now());
    }
    Ok(serde_json::json!({"session": id, "running": st.running, "events": new}))
}

fn finish_live(id: &str, run: &RunArgs) -> Result<serde_json::Value, Fail> {
    if let Ok(live) = live(id) {
        let mut st = live.state.lock().unwrap_or_else(|e| e.into_inner());
        while st.running {
            st = live.changed.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
    let mut events = Vec::new();
    steps(run, &mut |e| {
        events.push(serde_json::to_value(&e).unwrap_or_default());
        Ok(())
    })?;
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    Ok(serde_json::json!({"session": id, "events": events}))
}

#[cfg(test)]
mod tests {
    use super::{ALLOW_ANY_SCANNER, mcp_device};
    use std::sync::atomic::Ordering;

    /// T08-F02: a SANE `net:` host and port or `airscan:` device names a remote target as surely
    /// as an `escl:` address does; an id this server didn't discover is refused before any
    /// connection, unless the server was started with `--allow-any-scanner`.
    #[test]
    fn an_explicit_sane_id_needs_discovery_or_allow_any_scanner() {
        let allowed = ALLOW_ANY_SCANNER.swap(false, Ordering::Relaxed);
        for device in ["sane:net:scanner-tests.invalid:6566", "sane:airscan:e0:evil"] {
            let refused = mcp_device(device).expect_err(device);
            assert_eq!(refused.code, "not_discovered", "{device}");
        }
        ALLOW_ANY_SCANNER.store(true, Ordering::Relaxed);
        assert!(mcp_device("sane:net:scanner-tests.invalid:6566").is_ok(), "the server's opt-in is refused");
        ALLOW_ANY_SCANNER.store(allowed, Ordering::Relaxed);
    }
}
