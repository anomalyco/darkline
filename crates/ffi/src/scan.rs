//! Camera scanning, the mobile apps' scanner: a scan session over a draft folder (each photo as
//! the camera gave it, its corners, colour mode and turns, every file synced before the call
//! returns, so nothing taken is lost), pages processed by reader-scan (cut along their corners
//! and flattened, straightened, turned upright, classed Auto / Text / Colour and encoded as
//! lossless JBIG2 or G4, or JPEG), their recognised words, and the pages put into a document as
//! one undo step or written as a new one. Plus Android's live page detector (pure Rust, on the
//! camera's analysis frames) and PP-OCR's model files, pinned by SHA-256, for the app to fetch.
//!
//! Corners are TL, TR, BR, BL, x then y, normalised (0..1) to the photo turned upright (by its
//! `exif` degrees). A session is safe to use from several threads; processing doesn't hold it, so
//! the review's calls answer while a page is made.

use crate::{Fail, Format, ReaderCancel, ReaderEdit, ReaderEditState, ReaderStatus, ReaderString, bad, blit, buffer, call, format, get, out, text_arg, token};
use reader_core::{Document, PixelRect, RenderRequest};
use reader_ops::edit::{LayerWord, Op, SaveOptions, ScanPage};
use reader_scan::process::{ColourChoice, Options, Photo, Processed, detect_thumb_over_text, fill_margin_mask, flatten, flatten_rgb_to, glare_stats, merge_glare, merge_lowlight, process};
use std::collections::VecDeque;
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// A page's colour mode: each page as it needs (colour where it has coloured ink, grey, or black
/// and white).
pub const READER_SCAN_AUTO: u32 = 0;
/// Black and white text: lossless JBIG2 or G4, the smallest.
pub const READER_SCAN_TEXT: u32 = 1;
/// Colour (JPEG), as photographed.
pub const READER_SCAN_COLOUR: u32 = 2;

/// A scan in progress, over its draft folder.
pub struct ReaderScan {
    dir: PathBuf,
    state: Mutex<Draft>,
    #[cfg(not(target_os = "ios"))]
    engine: Arc<Engine>,
}

/// PP-OCR, loaded for the first page a scan reads and kept for its others (a load is 15-50 ms of
/// CPU and the models read again), with the models' folder and the languages it was made for. It
/// goes with the scan, or on a trim of everything (memory::trim).
#[cfg(not(target_os = "ios"))]
pub(crate) type Engine = Mutex<Option<(PathBuf, Vec<String>, reader_core::OcrEngine)>>;

/// One upright preview RGB8 frame buffered by the live detector for post-capture glare /
/// low-light burst merging (capped at <= 640 px long side, ~4 frames = ~2 MB RAM).
#[derive(Clone)]
struct BurstFrame {
    w: u32,
    h: u32,
    rgb: Vec<u8>,
}

/// Live page detector: one per camera, its smoothing across frames and a 4-frame preview ring
/// buffer for automatic post-capture glare and low-light burst merging.
pub struct ReaderDetector {
    d: Mutex<reader_scan::detect::Detector>,
    /// Ring buffer of recent upright RGB8 preview frames (sampled every 2nd look -> ~0.5 s span).
    burst: Mutex<(u64, VecDeque<BurstFrame>)>,
    /// The clock its frames are timed by (holding, steady and tips go by time, not frames).
    start: std::time::Instant,
}

/// A page of a scan.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderScanPageInfo {
    /// Where the page is in the photo (TL, TR, BR, BL), when `has_corners`; else the whole photo.
    pub corners: [f32; 8],
    /// Where the detector found it (what Reset goes back to), when `has_found`.
    pub found: [f32; 8],
    pub has_corners: u32,
    pub has_found: u32,
    /// READER_SCAN_*.
    pub mode: u32,
    /// Quarter turns the person added (clockwise).
    pub turn: u32,
    /// Degrees the photo is turned from upright (the camera's): 0, 90, 180, 270.
    pub exif: u32,
    /// Recognised words it has (its text layer).
    pub words: u32,
    /// Its bytes in the file in each mode (indexed by READER_SCAN_*), once reader_scan_process
    /// has made it; 0 before.
    pub sizes: [u64; 3],
    /// Its size as a page, in points, upright, in its mode (0 before it's processed).
    pub width: f32,
    pub height: f32,
}

/// A recognised word: its UTF-8 text (`text_len` bytes, not NUL-terminated) and its box's
/// corners (TL, TR, BR, BL from the first letter's top-left, x then y), normalised (0..1) to the
/// page as shown: upright, as reader_scan_preview draws it (Apple Vision's boxes, flipped to y down).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReaderScanWord {
    pub text: *const c_char,
    pub text_len: usize,
    pub quad: [f32; 8],
}

/// What the detector saw in a frame.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ReaderSeen {
    /// The page (TL, TR, BR, BL), normalised to the frame turned upright, when `found` (smoothed
    /// across frames, held a moment when it's lost).
    pub quad: [f32; 8],
    pub found: u32,
    /// Still and sharp for long enough to take (auto-capture).
    pub steady: u32,
    /// Found but small in the frame: move closer.
    pub small: u32,
    /// Too dark to see a page: the torch.
    pub dark: u32,
    /// How long the look took, microseconds.
    pub micros: u32,
    /// What would help when there's no page (READER_TIP_*): held a moment before it changes,
    /// so it can be shown as it is. READER_TIP_FOUND while there's a page.
    pub tip: u32,
    /// Progress towards `steady` (0 to 1) as the page is held still: it fills, and leaks
    /// rather than starting again over a frame of jitter or one where the page was missed, so a
    /// countdown shown by it doesn't restart for those. 0 after reader_detector_taken until a
    /// page turns or the camera moves. Take the page on `steady` (only ever a frame that found
    /// the page, still and sharp).
    pub progress: f32,
}

/// A page is found: no tip (a ReaderSeen's `tip`).
pub const READER_TIP_FOUND: u32 = 0;
/// Too dark: more light, or the torch.
pub const READER_TIP_DARK: u32 = 1;
/// Something's there but blurred: hold still.
pub const READER_TIP_BLURRY: u32 = 2;
/// The page is hardly lighter than what's around it: a darker background, or more light.
pub const READER_TIP_LOW_CONTRAST: u32 = 3;
/// Paper runs past the frame's edge: move back, or fit the whole page in.
pub const READER_TIP_PARTLY_OUT: u32 = 4;
/// Nothing like a page in view.
pub const READER_TIP_NO_PAGE: u32 = 5;

/// One of PP-OCR's model files the app fetches: NUL-terminated, static strings.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ReaderOcrModel {
    /// Where it goes in the models folder (`PP-OCRv6_small_det/inference.onnx`).
    pub path: *const c_char,
    /// Where to fetch it (HTTPS).
    pub url: *const c_char,
    /// Its SHA-256, lowercase hex: anything else isn't it.
    pub sha256: *const c_char,
}

// ---- Limits: what a draft, a call or a photo may hold ----

/// A photo's bytes (a 50 MP phone's JPEG is about 25 MB).
const MAX_JPEG: usize = 64 << 20;
/// Pages a scan holds.
const MAX_PAGES: usize = 500;
/// A manifest's bytes (pages, their words).
const MAX_MANIFEST: u64 = 16 << 20;
/// Words on a page, and a word's bytes.
const MAX_WORDS: usize = 50_000;
const MAX_WORD: usize = 1024;
/// The app's target JSON.
const MAX_TARGET: usize = 4096;

const MANIFEST: &str = "manifest.json";

fn scan_err(e: reader_scan::Error) -> Fail {
    let s = if e.kind == reader_scan::ErrorKind::Cancelled { ReaderStatus::Cancelled } else { ReaderStatus::InvalidArgument };
    Fail(s, e.message)
}

fn io(what: &str, e: std::io::Error) -> Fail {
    Fail(ReaderStatus::Io, format!("{what}: {e}"))
}

// ---- The draft ----

/// A recognised word, its box normalised to the page as shown.
#[derive(Clone, Debug, PartialEq)]
struct Word {
    text: String,
    quad: [f32; 8],
}

/// A page made in every mode (Auto, Text, Colour), for the corners and turns it was made from.
struct Made {
    version: u64,
    modes: [Arc<Processed>; 3],
}

struct Entry {
    /// `page-0001`: its photo is `page-0001.jpg` in the draft.
    name: String,
    corners: Option<[f32; 8]>,
    found: Option<[f32; 8]>,
    mode: u32,
    turn: u32,
    exif: u32,
    words: Vec<Word>,
    /// Bumped when its photo or corners change (what it's made from).
    version: u64,
    made: Option<Arc<Made>>,
    /// Recent preview frames attached at capture time for glare / low-light burst restoration;
    /// cleared immediately once `made()` consumes them.
    burst: Vec<BurstFrame>,
    /// Optional user-painted manual margin brush mask (`(w, h, mask_u8)`), applied text-safely
    /// via `fill_margin_mask` inside `made()`; clearing restores the original untouched page.
    margin_mask: Option<(u32, u32, Vec<u8>)>,
    /// Non-destructive hint computed from the flattened page: true if a finger/thumb touches text.
    thumb_over_text: bool,
    /// Share of the last painted margin mask protected by the printed-ink guard (0..1).
    margin_guarded_share: f32,
}

impl Entry {
    /// Page made in its mode, turned as shown: the person's turns, if any, are its `/Rotate`
    /// (in place of the one found).
    fn shown(&self, m: &Made) -> ScanPage {
        let mut sp = m.modes[self.mode as usize].scan_page();
        if self.turn != 0 {
            sp.rotate = self.turn as u16 * 90;
        }
        sp
    }

    /// Quarter turns it's shown at, when known: the person's, or the one found once made.
    fn turns(&self) -> Option<u32> {
        let found = self.made.as_ref().filter(|m| m.version == self.version).map(|m| m.modes[0].rotate as u32 / 90);
        if self.turn != 0 { Some(self.turn) } else { found }
    }
}

struct Draft {
    created: i64,
    target: Option<Value>,
    pages: Vec<Entry>,
    /// The next photo's number (never reused).
    next: u32,
    versions: u64,
}

fn valid_name(n: &str) -> bool {
    n.len() <= 16 && n.strip_prefix("page-").is_some_and(|d| d.len() >= 4 && d.bytes().all(|b| b.is_ascii_digit()))
}

/// Corners as given: finite and near the photo (a hand's slip past its edge).
fn corners_ok(c: &[f32; 8]) -> bool {
    c.iter().all(|v| v.is_finite() && (-0.1..=1.1).contains(v))
}

fn quad_json(q: &[f32; 8]) -> Value {
    Value::Array(q.iter().map(|v| json!(*v as f64)).collect())
}

fn quad_of(v: Option<&Value>) -> Result<Option<[f32; 8]>, Fail> {
    let Some(v) = v.filter(|v| !v.is_null()) else { return Ok(None) };
    let a = v.as_array().filter(|a| a.len() == 8).ok_or_else(|| bad("a draft's corners aren't eight numbers"))?;
    let q: [f32; 8] = std::array::from_fn(|i| a[i].as_f64().unwrap_or(f64::NAN) as f32);
    if !corners_ok(&q) {
        return Err(bad("a draft's corners are outside the photo"));
    }
    Ok(Some(q))
}

impl Draft {
    fn manifest(&self) -> Value {
        let pages: Vec<Value> = self
            .pages
            .iter()
            .map(|p| {
                let mut o = json!({ "name": p.name, "mode": p.mode, "turn": p.turn, "exif": p.exif });
                if let Some(c) = &p.corners {
                    o["corners"] = quad_json(c);
                }
                if let Some(c) = &p.found {
                    o["found"] = quad_json(c);
                }
                if !p.words.is_empty() {
                    o["words"] = Value::Array(p.words.iter().map(|w| json!({ "text": w.text, "quad": quad_json(&w.quad) })).collect());
                }
                o
            })
            .collect();
        let mut o = json!({ "created": self.created, "pages": pages });
        if let Some(t) = &self.target {
            o["target"] = t.clone();
        }
        o
    }

    /// A manifest read back (the Android app's own format, with words): every name a photo's,
    /// every number in range, or the draft is refused.
    fn read(dir: &Path) -> Result<Draft, Fail> {
        let path = dir.join(MANIFEST);
        let f = std::fs::File::open(&path).map_err(|e| io("the draft's manifest", e))?;
        if f.metadata().map_err(|e| io("the draft's manifest", e))?.len() > MAX_MANIFEST {
            return Err(bad("the draft's manifest is too large"));
        }
        let v: Value = serde_json::from_reader(std::io::BufReader::new(f)).map_err(|e| bad(&format!("the draft's manifest isn't readable: {e}")))?;
        let created = v["created"].as_i64().unwrap_or(0);
        let target = v.get("target").filter(|t| t.is_object()).cloned();
        let list = v["pages"].as_array().cloned().unwrap_or_default();
        if list.len() > MAX_PAGES {
            return Err(bad("the draft has too many pages"));
        }
        let mut pages = Vec::new();
        let mut next = 1;
        for (i, p) in list.iter().enumerate() {
            let name = p["name"].as_str().filter(|n| valid_name(n)).ok_or_else(|| bad("a draft's page has no photo's name"))?.to_string();
            let small = |k: &str, max: u64| p[k].as_u64().unwrap_or(0).min(max) as u32;
            let (mode, turn, exif) = (small("mode", 2), small("turn", 3), small("exif", 270) / 90 * 90);
            let words = match p.get("words").and_then(Value::as_array) {
                Some(ws) if ws.len() > MAX_WORDS => return Err(bad("a draft's page has too many words")),
                Some(ws) => ws
                    .iter()
                    .map(|w| Ok(Word { text: w["text"].as_str().filter(|t| t.len() <= MAX_WORD).unwrap_or_default().to_string(), quad: quad_of(w.get("quad"))?.unwrap_or_default() }))
                    .collect::<Result<_, Fail>>()?,
                None => Vec::new(),
            };
            let (corners, found) = (quad_of(p.get("corners"))?, quad_of(p.get("found"))?);
            next = next.max(name[5..].parse::<u32>().unwrap_or(0).saturating_add(1));
            // A photo that didn't reach the disk (killed while writing it) isn't a page.
            if !dir.join(format!("{name}.jpg")).is_file() {
                continue;
            }
            pages.push(Entry { name, corners, found, mode, turn, exif, words, version: i as u64, made: None, burst: Vec::new(), margin_mask: None, thumb_over_text: false, margin_guarded_share: 0.0 });
        }
        let versions = pages.len() as u64;
        Ok(Draft { created, target, pages, next, versions })
    }

    fn page(&self, page: u32) -> Result<usize, Fail> {
        let n = self.pages.len();
        if page as usize >= n {
            return Err(Fail(ReaderStatus::PageOutOfRange, format!("page {page} is out of range (the scan has {n} pages)")));
        }
        Ok(page as usize)
    }
}

/// `bytes` written whole to `path` and on the disk before this returns: a temporary file, synced,
/// renamed over it, and the folder synced.
pub(crate) fn durable(path: &Path, bytes: &[u8]) -> Result<(), Fail> {
    let what = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Named after the whole name (`contract.pdf.reader-tmp`): `contract.tmp` could be a file of
    // the person's.
    let tmp = path.with_file_name(format!("{what}.reader-tmp"));
    let mut f = std::fs::File::create(&tmp).map_err(|e| io(&what, e))?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(|e| io(&what, e))?;
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| io(&what, e))?;
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
    Ok(())
}

impl ReaderScan {
    fn save(&self, d: &Draft) -> Result<(), Fail> {
        let bytes = serde_json::to_vec(&d.manifest()).map_err(|e| Fail(ReaderStatus::Internal, e.to_string()))?;
        durable(&self.dir.join(MANIFEST), &bytes)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Draft> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Page `page` made in every mode, made now if it isn't (without holding the scan).
    fn made(&self, page: u32, cancel: &reader_core::CancelToken) -> Result<Arc<Made>, Fail> {
        let (name, corners, exif, version, burst, margin_mask) = {
            let mut d = self.lock();
            let i = d.page(page)?;
            if let Some(m) = d.pages[i].made.as_ref().filter(|m| m.version == d.pages[i].version) {
                return Ok(m.clone());
            }
            let e = &mut d.pages[i];
            let burst = std::mem::take(&mut e.burst);
            (e.name.clone(), e.corners, e.exif, e.version, burst, e.margin_mask.clone())
        };
        let jpeg = read_photo(&self.dir.join(format!("{name}.jpg")))?;
        let stop = || if cancel.is_cancelled() { Err(Fail(ReaderStatus::Cancelled, "cancelled".into())) } else { Ok(()) };
        stop()?;
        let mut flat = flatten(&Photo { jpeg: &jpeg, corners, exif: exif as u16, turn: 0 }).map_err(scan_err)?;
        drop(jpeg);
        // Automatic glare / low-light burst restoration when buffered frames exist (0 ms overhead
        // on normal well-lit pages):
        // - Low-light merge requires burst frames matching the capture's resolution (>= 75% w & h)
        //   so 640p previews NEVER blur full-resolution text.
        // - Clipped-only glare merge keeps the primary page at full resolution, leaves non-clipped
        //   pixels bit-for-bit untouched, and patches only truly saturated glare (R,G,B >= 252)
        //   directly from native-resolution warped previews (< 4 MB RAM even at 12 MP).
        if burst.len() >= 2 && matches!(flat.image.format, reader_scan::Format::Raw(reader_scan::Pixels::Rgb8)) {
            let (fw, fh) = (flat.image.width as usize, flat.image.height as usize);
            let gs = glare_stats(&flat.image.data, fw, fh);
            let need_glare = (0.01..=0.35).contains(&gs.share);
            let full_res_burst = burst.iter().all(|bf| bf.w * 4 >= flat.image.width * 3 && bf.h * 4 >= flat.image.height * 3);
            let need_low = !need_glare && full_res_burst && sample_mean_luma(&flat.image.data) < 75.0;
            if need_glare || need_low {
                let mut aux: Vec<reader_scan::Page> = Vec::with_capacity(burst.len());
                for bf in &burst {
                    let (ow, oh) = if need_low {
                        (flat.image.width, flat.image.height)
                    } else {
                        // Keep preview at its native long side with the exact aspect ratio of flat.
                        let scale = (bf.w.max(bf.h) as f32 / flat.image.width.max(flat.image.height) as f32).min(1.0);
                        (((flat.image.width as f32 * scale).round() as u32).max(64), ((flat.image.height as f32 * scale).round() as u32).max(64))
                    };
                    if let Ok(p) = flatten_rgb_to(&bf.rgb, bf.w, bf.h, corners, ow, oh, flat.dpi[0]) {
                        aux.push(p);
                    }
                }
                if !aux.is_empty() {
                    let mut refs: Vec<&reader_scan::Page> = Vec::with_capacity(1 + aux.len());
                    refs.push(&flat);
                    refs.extend(aux.iter());
                    let merged = if need_glare { merge_glare(&refs) } else { merge_lowlight(&refs) };
                    if let Ok(m) = merged {
                        flat = m;
                    }
                }
            }
        }
        drop(burst);
        // Compute non-destructive thumb-over-text hint & apply optional manual margin brush mask.
        let thumb_hint = matches!(flat.image.format, reader_scan::Format::Raw(reader_scan::Pixels::Rgb8))
            && detect_thumb_over_text(&flat.image.data, flat.image.width as usize, flat.image.height as usize);
        let mut guarded_share = 0.0f32;
        if let Some((mw, mh, ref mdata)) = margin_mask
            && mw > 0
            && mh > 0
            && mdata.len() >= (mw as usize * mh as usize)
        {
            let (fw, fh) = (flat.image.width as usize, flat.image.height as usize);
            let mut full_mask = vec![0u8; fw * fh];
            for y in 0..fh {
                let sy = (y * mh as usize / fh).min(mh as usize - 1);
                for x in 0..fw {
                    let sx = (x * mw as usize / fw).min(mw as usize - 1);
                    full_mask[y * fw + x] = mdata[sy * mw as usize + sx];
                }
            }
            if let Ok(filled) = fill_margin_mask(&flat, &full_mask) {
                flat = filled.page;
                guarded_share = filled.guarded_share;
            }
        }
        {
            let mut d = self.lock();
            if let Ok(i) = d.page(page)
                && d.pages[i].version == version
            {
                d.pages[i].thumb_over_text = thumb_hint;
                d.pages[i].margin_guarded_share = guarded_share;
            }
        }
        // A photo's page: cut out already (no feeder backing to crop), never dropped as blank, and
        // found upright (the person's turns, if any, go on as its /Rotate: Entry::shown).
        let o = |colour| Options { straighten: true, crop: false, upright: true, detect_blank: false, colour, keep_device_images: false };
        stop()?;
        let auto = Arc::new(process(&flat, &o(ColourChoice::Auto)).map_err(scan_err)?);
        stop()?;
        let text = if auto.class == reader_scan::ColourMode::BlackAndWhite { auto.clone() } else { Arc::new(process(&flat, &o(ColourChoice::BlackAndWhite)).map_err(scan_err)?) };
        stop()?;
        let colour = if auto.class == reader_scan::ColourMode::Colour { auto.clone() } else { Arc::new(process(&flat, &o(ColourChoice::Colour)).map_err(scan_err)?) };
        let made = Arc::new(Made { version, modes: [auto, text, colour] });
        let mut d = self.lock();
        if let Some(e) = d.pages.iter_mut().find(|e| e.name == name && e.version == version) {
            e.made = Some(made.clone());
        }
        Ok(made)
    }

    /// Page `page` as it goes into a document, in its mode, with its words in page space.
    fn scan_page(&self, page: u32, cancel: &reader_core::CancelToken) -> Result<(ScanPage, Vec<LayerWord>), Fail> {
        let made = self.made(page, cancel)?;
        let d = self.lock();
        let e = &d.pages[d.page(page)?];
        let sp = e.shown(&made);
        let (w, h) = shown_size(&sp);
        let words = e.words.iter().map(|wd| LayerWord { text: wd.text.clone(), quad: std::array::from_fn(|i| [wd.quad[i * 2] as f64 * w as f64, wd.quad[i * 2 + 1] as f64 * h as f64]) }).collect();
        Ok((sp, words))
    }
}

/// A page's size as shown, in points: its image at its resolution, turned by its `/Rotate`.
fn shown_size(p: &ScanPage) -> (f32, f32) {
    let (w, h) = (p.width as f32 * 72.0 / p.dpi, p.height as f32 * 72.0 / p.dpi);
    if p.rotate % 180 == 90 { (h, w) } else { (w, h) }
}

fn read_photo(path: &Path) -> Result<Vec<u8>, Fail> {
    let f = std::fs::File::open(path).map_err(|e| io("the page's photo", e))?;
    if f.metadata().map_err(|e| io("the page's photo", e))?.len() > MAX_JPEG as u64 {
        return Err(bad("the page's photo is too large"));
    }
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut std::io::BufReader::new(f), &mut v).map_err(|e| io("the page's photo", e))?;
    Ok(v)
}

unsafe fn scan_ref<'a>(scan: *const ReaderScan) -> Result<&'a ReaderScan, Fail> {
    // SAFETY: a scan from reader_scan_open, not yet closed (the header's rule).
    unsafe { scan.as_ref() }.ok_or_else(|| bad("no scan"))
}

/// Eight floats at `p` (null: none), checked.
unsafe fn corners_arg(p: *const f32) -> Result<Option<[f32; 8]>, Fail> {
    if p.is_null() {
        return Ok(None);
    }
    // SAFETY: the caller passes eight floats.
    let c: [f32; 8] = unsafe { std::ptr::read_unaligned(p.cast::<[f32; 8]>()) };
    if !corners_ok(&c) {
        return Err(bad("the corners are outside the photo"));
    }
    Ok(Some(c))
}

/// Words the caller passes, checked: UTF-8, at most MAX_WORD bytes each, boxes finite and near
/// the page.
unsafe fn words_arg(words: *const ReaderScanWord, count: usize) -> Result<Vec<Word>, Fail> {
    if count == 0 {
        return Ok(Vec::new());
    }
    if words.is_null() || count > MAX_WORDS {
        return Err(bad("too many words (or none given)"));
    }
    // SAFETY: `count` records at `words`, the caller's.
    let ws = unsafe { std::slice::from_raw_parts(words, count) };
    ws.iter()
        .map(|w| {
            if w.text_len > MAX_WORD || (w.text.is_null() && w.text_len > 0) {
                return Err(bad("a word is too long"));
            }
            let t = if w.text_len == 0 { "" } else { std::str::from_utf8(unsafe { std::slice::from_raw_parts(w.text.cast::<u8>(), w.text_len) }).map_err(|_| bad("a word isn't UTF-8"))? };
            if !corners_ok(&w.quad) {
                return Err(bad("a word's box is outside the page"));
            }
            Ok(Word { text: t.to_string(), quad: w.quad })
        })
        .collect()
}

fn info_of(e: &Entry) -> ReaderScanPageInfo {
    let mut i = ReaderScanPageInfo {
        corners: e.corners.unwrap_or_default(),
        found: e.found.unwrap_or_default(),
        has_corners: e.corners.is_some() as u32,
        has_found: e.found.is_some() as u32,
        mode: e.mode,
        turn: e.turn,
        exif: e.exif,
        words: e.words.len() as u32,
        ..Default::default()
    };
    if let Some(m) = e.made.as_ref().filter(|m| m.version == e.version) {
        i.sizes = std::array::from_fn(|k| m.modes[k].image.data.len() as u64);
        (i.width, i.height) = shown_size(&e.shown(m));
    }
    i
}

/// Open the scan whose draft is the folder `dir` (UTF-8), made if it isn't there, its pages read
/// back from it if it is (a scan resumed after a crash or a close). Close it with
/// reader_scan_close (the draft stays) or reader_scan_discard (it goes).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_open(dir: *const c_char, scan: *mut *mut ReaderScan) -> ReaderStatus {
    call(|| {
        let dir = PathBuf::from(unsafe { text_arg(dir, "the folder") }?.filter(|d| !d.is_empty()).ok_or_else(|| bad("no draft folder"))?);
        let new = !dir.join(MANIFEST).is_file();
        let draft = if new {
            std::fs::create_dir_all(&dir).map_err(|e| io("the draft folder", e))?;
            let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            Draft { created, target: None, pages: Vec::new(), next: 1, versions: 0 }
        } else {
            Draft::read(&dir)?
        };
        let s = ReaderScan {
            dir,
            state: Mutex::new(draft),
            #[cfg(not(target_os = "ios"))]
            engine: Arc::default(),
        };
        #[cfg(not(target_os = "ios"))]
        crate::memory::scan_opened(&s.engine);
        // A draft read back is as its manifest has it: only a new one is written (opening one
        // to list it, or its first page, syncs nothing).
        if new {
            s.save(&s.lock())?;
        }
        unsafe { out(scan, Box::into_raw(Box::new(s))) }
    })
}

/// Close the scan; its draft stays on the disk.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_close(scan: *mut ReaderScan) {
    if !scan.is_null() {
        // SAFETY: from reader_scan_open, closed once.
        drop(unsafe { Box::from_raw(scan) });
    }
}

/// Close the scan and delete its draft folder (the pages are in a document now, or thrown away).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_discard(scan: *mut ReaderScan) -> ReaderStatus {
    call(|| {
        if scan.is_null() {
            return Err(bad("no scan"));
        }
        // SAFETY: from reader_scan_open, closed once.
        let s = unsafe { Box::from_raw(scan) };
        std::fs::remove_dir_all(&s.dir).map_err(|e| io("the draft folder", e))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_page_count(scan: *const ReaderScan) -> u32 {
    get(0, || unsafe { scan_ref(scan) }.map_or(0, |s| s.lock().pages.len() as u32))
}

/// Page `page` of the scan.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_page(scan: *const ReaderScan, page: u32, info: *mut ReaderScanPageInfo) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let d = s.lock();
        let i = info_of(&d.pages[d.page(page)?]);
        unsafe { out(info, i) }
    })
}

/// Add a photo: `len` bytes of the camera's JPEG at `jpeg`, kept as they are, with the page's
/// `corners` in it (8 floats; null: the whole photo), which are also what the detector found, and
/// `exif` the degrees it's turned from upright. Appended (`replace` -1), or in place of page
/// `replace` (a retake: its mode kept, its turns and words not). Synced to the draft, with the
/// manifest, before this returns; the page's index in `page` (may be null). A new page is Auto,
/// not turned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_add(scan: *mut ReaderScan, jpeg: *const u8, len: usize, corners: *const f32, exif: u32, replace: i32, page: *mut u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        if jpeg.is_null() || len == 0 || len > MAX_JPEG {
            return Err(bad("the photo is missing or too large"));
        }
        // SAFETY: `len` bytes at `jpeg`, the caller's.
        let bytes = unsafe { std::slice::from_raw_parts(jpeg, len) };
        if !bytes.starts_with(&[0xff, 0xd8]) {
            return Err(bad("the photo isn't a JPEG"));
        }
        let c = unsafe { corners_arg(corners) }?;
        if !exif.is_multiple_of(90) || exif >= 360 {
            return Err(bad("the photo's turn isn't a quarter turn"));
        }
        let mut d = s.lock();
        if replace < 0 && d.pages.len() >= MAX_PAGES {
            return Err(bad("the scan has as many pages as it can"));
        }
        let at = if replace >= 0 { Some(d.page(replace as u32)?) } else { None };
        let name = format!("page-{:04}", d.next);
        durable(&s.dir.join(format!("{name}.jpg")), bytes)?;
        d.next += 1;
        d.versions += 1;
        let version = d.versions;
        let entry = Entry { name, corners: c, found: c, mode: READER_SCAN_AUTO, turn: 0, exif, words: Vec::new(), version, made: None, burst: Vec::new(), margin_mask: None, thumb_over_text: false, margin_guarded_share: 0.0 };
        let photo = s.dir.join(format!("{}.jpg", entry.name));
        let (index, old) = match at {
            Some(i) => {
                let mode = d.pages[i].mode;
                (i, Some(std::mem::replace(&mut d.pages[i], Entry { mode, ..entry })))
            }
            None => {
                d.pages.push(entry);
                (d.pages.len() - 1, None)
            }
        };
        // Not kept until the manifest names it: a manifest that can't be written leaves the draft
        // as it was in memory too (the page the app didn't get, or the photo it retook), so its
        // pages and the app's stay one for one.
        if let Err(e) = s.save(&d) {
            match old {
                Some(o) => d.pages[index] = o,
                None => {
                    d.pages.pop();
                }
            }
            let _ = std::fs::remove_file(&photo);
            return Err(e);
        }
        // The retaken photo goes once the manifest no longer names it.
        if let Some(o) = old {
            let _ = std::fs::remove_file(s.dir.join(format!("{}.jpg", o.name)));
        }
        if !page.is_null() {
            unsafe { out(page, index as u32) }?;
        }
        Ok(())
    })
}

/// The path (UTF-8) of page `page`'s photo in the draft, the camera's JPEG as it came (free it
/// with reader_string_free): for the corner editor, which shows the whole photo. Valid while the
/// page keeps that photo (a retake or a delete removes it).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_photo_path(scan: *const ReaderScan, page: u32, path: *mut *mut ReaderString) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let d = s.lock();
        let p = s.dir.join(format!("{}.jpg", d.pages[d.page(page)?].name));
        let utf8 = p.to_str().ok_or_else(|| bad("the draft's folder isn't UTF-8"))?.as_bytes().to_vec();
        unsafe { out(path, Box::into_raw(Box::new(ReaderString { utf8 }))) }
    })
}

/// Change page `page`: its `corners` (8 floats; null: the whole photo), colour `mode`
/// (READER_SCAN_*) and `turn` (quarter turns, clockwise). Saved in the draft. New corners clear
/// its words; a turn turns them with the page (nothing is made or recognised again).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_set(scan: *mut ReaderScan, page: u32, corners: *const f32, mode: u32, turn: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let c = unsafe { corners_arg(corners) }?;
        if mode > READER_SCAN_COLOUR || turn > 3 {
            return Err(bad("no such mode or turn"));
        }
        let mut d = s.lock();
        let i = d.page(page)?;
        d.versions += 1;
        let version = d.versions;
        let e = &mut d.pages[i];
        // New corners make a new page (its words were the old one's); a mode only picks another of
        // the encodings made, and a turn is the page's /Rotate, its words turning with it (gone
        // when it isn't known what they were shown at: not made since the draft was opened).
        if e.corners != c {
            (e.corners, e.turn, e.version, e.made) = (c, turn, version, None);
            e.words.clear();
        } else if e.turn != turn {
            let was = e.turns();
            e.turn = turn;
            match (was, e.turns()) {
                (Some(a), Some(b)) => {
                    for w in &mut e.words {
                        for _ in 0..(b + 4 - a) % 4 {
                            // A quarter turn clockwise of the page: (x, y) to (1 - y, x).
                            w.quad = std::array::from_fn(|i| if i % 2 == 0 { 1.0 - w.quad[i + 1] } else { w.quad[i - 1] });
                        }
                    }
                }
                _ => e.words.clear(),
            }
        }
        e.mode = mode;
        s.save(&d)
    })
}

/// Move page `from` to index `to` (the others shift). Saved in the draft.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_move(scan: *mut ReaderScan, from: u32, to: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let mut d = s.lock();
        let (f, t) = (d.page(from)?, d.page(to)?);
        let e = d.pages.remove(f);
        d.pages.insert(t, e);
        s.save(&d)
    })
}

/// Delete page `page` (its photo goes from the draft).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_delete(scan: *mut ReaderScan, page: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let mut d = s.lock();
        let i = d.page(page)?;
        let e = d.pages.remove(i);
        s.save(&d)?;
        let _ = std::fs::remove_file(s.dir.join(format!("{}.jpg", e.name)));
        Ok(())
    })
}

/// Where the pages go, the app's own: a JSON object (UTF-8, at most 4 KB; null: none), kept in
/// the draft's manifest as its `target`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_set_target(scan: *mut ReaderScan, json: *const c_char) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let t = match unsafe { text_arg(json, "the target") }? {
            None => None,
            Some(j) if j.len() > MAX_TARGET => return Err(bad("the target is too long")),
            Some(j) => Some(serde_json::from_str::<Value>(j).ok().filter(Value::is_object).ok_or_else(|| bad("the target isn't a JSON object"))?),
        };
        let mut d = s.lock();
        d.target = t;
        s.save(&d)
    })
}

/// The target set, or null when there's none (free it with reader_string_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_target(scan: *const ReaderScan, target: *mut *mut ReaderString) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let t = s.lock().target.as_ref().map(|t| t.to_string());
        let p = t.map_or(std::ptr::null_mut(), |t| Box::into_raw(Box::new(ReaderString { utf8: t.into_bytes() })));
        unsafe { out(target, p) }
    })
}

/// Make page `page` as it will go into the document: cut along its corners and flattened,
/// turned, straightened, upright found, encoded in each mode (Auto's result is Text's or
/// Colour's for most pages, so it's rarely three encodes), its sizes and page size in `info` (may
/// be null). Kept in memory until the page changes. A 12 MP photo is a few hundred milliseconds
/// on a phone; `cancel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_process(scan: *const ReaderScan, page: u32, cancel: *const ReaderCancel, info: *mut ReaderScanPageInfo) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        s.made(page, &token(cancel))?;
        if info.is_null() {
            return Ok(());
        }
        let d = s.lock();
        let i = info_of(&d.pages[d.page(page)?]);
        unsafe { out(info, i) }
    })
}

/// A one-page document of `p`, to draw or read.
fn one_page(p: &ScanPage) -> Result<Document, Fail> {
    let doc = reader_ops::edit::scans_to_pdf(std::slice::from_ref(p))?;
    Ok(Document::from_bytes(doc.to_bytes(&SaveOptions::default())?, None)?)
}

/// Draw page `page` as it will be (processed first if it isn't), upright, scaled to fit
/// `max_width` × `max_height`, into `pixels` as reader_render's (`flags` READER_RENDER_RGBX or
/// BGRX, or 0), its size in `width` and `height`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_preview(
    scan: *const ReaderScan,
    page: u32,
    max_width: u32,
    max_height: u32,
    pixels: *mut u8,
    stride: usize,
    capacity: usize,
    flags: u32,
    width: *mut u32,
    height: *mut u32,
) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let fmt = format(flags)?;
        if max_width == 0 || max_height == 0 || !RenderRequest::fits(max_width, max_height) {
            return Err(bad("the preview's size is out of range"));
        }
        let (sp, _) = s.scan_page(page, &reader_core::CancelToken::new())?;
        let d = one_page(&sp)?;
        let size = d.page_size(0)?;
        let scale = (max_width as f32 / size.w.max(1.0)).min(max_height as f32 / size.h.max(1.0));
        let (w, h) = (((size.w * scale).floor() as u32).clamp(1, max_width), ((size.h * scale).floor() as u32).clamp(1, max_height));
        let px = unsafe { buffer(pixels, stride, capacity, w, h) }?;
        let bm = d.render(&RenderRequest::page(0, scale).region(PixelRect::new(0, 0, w, h)), &reader_core::CancelToken::new())?;
        blit(&bm, w, h, px, stride, if matches!(fmt, Format::Rgba) { Format::Rgba } else { fmt });
        unsafe { out(width, w) }?;
        unsafe { out(height, h) }
    })
}

/// Page `page`'s recognised words (iOS: Apple Vision's on the preview), replacing any it had;
/// kept in the draft, and laid over the page as invisible text when it goes into a document.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_set_words(scan: *mut ReaderScan, page: u32, words: *const ReaderScanWord, count: usize) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let ws = unsafe { words_arg(words, count) }?;
        let mut d = s.lock();
        let i = d.page(page)?;
        d.pages[i].words = ws;
        s.save(&d)
    })
}

/// The PP-OCR models folder reader_ocr_set_models checked.
static MODELS: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Recognise page `page`'s words with PP-OCR (the models reader_ocr_set_models found), as
/// reader_scan_set_words keeps them. `languages`: BCP 47 tags, comma-separated (null: the
/// models' default). READER_STATUS_UNSUPPORTED on iOS (Vision is the app's) or before the models
/// are set. Seconds a page on a phone: off the main thread, `cancel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_recognize(scan: *mut ReaderScan, page: u32, languages: *const c_char, cancel: *const ReaderCancel) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let langs: Vec<String> = unsafe { text_arg(languages, "the languages") }?.map(|l| l.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).take(8).collect()).unwrap_or_default();
        let ws = recognize(s, page, langs, &token(cancel))?;
        let mut d = s.lock();
        let i = d.page(page)?;
        d.pages[i].words = ws;
        s.save(&d)
    })
}

#[cfg(not(target_os = "ios"))]
fn recognize(s: &ReaderScan, page: u32, langs: Vec<String>, cancel: &reader_core::CancelToken) -> Result<Vec<Word>, Fail> {
    let dir = MODELS.lock().unwrap_or_else(|e| e.into_inner()).clone().ok_or_else(|| Fail(ReaderStatus::Unsupported, "text recognition's models aren't set (reader_ocr_set_models)".into()))?;
    let engine = {
        let mut e = s.engine.lock().unwrap_or_else(|e| e.into_inner());
        match e.as_ref() {
            Some((d, l, engine)) if *d == dir && *l == langs => engine.clone(),
            _ => {
                // Text looked for at 1280 pixels, not 2048: an A4 or Letter page's is found as well
                // there (a phone's photos of forms, papers, books, Chinese), in 10-35% less time and CPU.
                let engine = reader_core::OcrEngine::platform_default(Some(&dir), langs.clone(), false)?.with_engine(Some("paddle".into())).with_detect_max_side(1280);
                *e = Some((dir, langs, engine.clone()));
                engine
            }
        }
    };
    let (sp, _) = s.scan_page(page, cancel)?;
    let d = one_page(&sp)?;
    let size = d.page_size(0)?;
    let ocr = d.recognize(0, &engine, reader_core::OcrParams { force: true, dpi: 300.0 }, cancel)?;
    let (w, h) = (size.w.max(1.0), size.h.max(1.0));
    Ok(ocr
        .lines
        .iter()
        .flat_map(|l| &l.words)
        .take(MAX_WORDS)
        .map(|wd| Word { text: wd.text.chars().take(256).collect(), quad: std::array::from_fn(|i| { let p = wd.quad.points[i / 2]; if i % 2 == 0 { (p.x / w).clamp(-0.1, 1.1) } else { (p.y / h).clamp(-0.1, 1.1) } }) })
        .collect())
}

#[cfg(target_os = "ios")]
fn recognize(_: &ReaderScan, _: u32, _: Vec<String>, _: &reader_core::CancelToken) -> Result<Vec<Word>, Fail> {
    Err(Fail(ReaderStatus::Unsupported, "on iOS the app recognises a page with Apple Vision (reader_scan_set_words)".into()))
}

/// The scan as a new document: `path` (UTF-8), or with `path` null `fd` (open for writing,
/// emptied first); every page processed, in order, with its text layer. A path's file is written
/// beside it, synced and renamed into place, so it's whole or not there; discard the draft only
/// once this returns READER_STATUS_OK.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_write_pdf(scan: *const ReaderScan, path: *const c_char, fd: i32, cancel: *const ReaderCancel) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let path = unsafe { text_arg(path, "the path") }?.map(PathBuf::from);
        let cancel = token(cancel);
        let n = s.lock().pages.len() as u32;
        let mut pages = Vec::new();
        let mut layers = Vec::new();
        for p in 0..n {
            let (sp, words) = s.scan_page(p, &cancel)?;
            pages.push(sp);
            layers.push(words);
        }
        let mut doc = reader_ops::edit::scans_to_pdf(&pages)?;
        for (i, words) in layers.into_iter().enumerate().filter(|(_, w)| !w.is_empty()) {
            doc.apply(Op::AddTextLayer { page: i, words })?;
        }
        let bytes = doc.to_bytes(&SaveOptions::default())?;
        match path {
            Some(p) => durable(&p, &bytes),
            None => write_fd(fd, &bytes),
        }
    })
}

#[cfg(unix)]
pub(crate) fn write_fd(fd: i32, bytes: &[u8]) -> Result<(), Fail> {
    use std::os::fd::BorrowedFd;
    if fd < 0 {
        return Err(bad("no path and no file descriptor"));
    }
    // SAFETY: the caller's open descriptor, borrowed for the call (duplicated, then closed).
    let own = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().map_err(|e| io("the file descriptor", e))?;
    let mut f = std::fs::File::from(own);
    f.set_len(0).and_then(|_| f.write_all(bytes)).and_then(|_| f.sync_all()).map_err(|e| io("the file descriptor", e))
}

#[cfg(not(unix))]
pub(crate) fn write_fd(_: i32, _: &[u8]) -> Result<(), Fail> {
    Err(Fail(ReaderStatus::Unsupported, "no file descriptors here".into()))
}

/// Put the scan's pages into the edit session's document at index `at` (0: before the first page;
/// after page N is N + 1), each processed in its mode with its text layer, as one undo step (one
/// reader_edit_undo takes them all out). Keep the draft until the document is saved
/// (reader_edit_save): until then it's what has the pages for certain (the session's journal has
/// them too when ReaderEditState.journaled is 1); discard it after.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_insert_scan(edit: *mut ReaderEdit, scan: *const ReaderScan, at: u32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let cancel = reader_core::CancelToken::new();
        let n = s.lock().pages.len() as u32;
        if n == 0 {
            return Err(bad("the scan has no pages"));
        }
        // Made before the session is taken: the reader goes on drawing meanwhile.
        let mut pages = Vec::new();
        let mut layers = Vec::new();
        for p in 0..n {
            let (sp, words) = s.scan_page(p, &cancel)?;
            pages.push(sp);
            layers.push(words);
        }
        unsafe {
            crate::edit::session(edit, state, |e| {
                let count = e.state().page_count;
                if at > count {
                    return Err(Fail(ReaderStatus::PageOutOfRange, format!("index {at} is past the document's {count} pages")));
                }
                let mut ops = vec![Op::InsertScans { at: at as usize, pages }];
                ops.extend(layers.into_iter().enumerate().filter(|(_, w)| !w.is_empty()).map(|(i, words)| Op::AddTextLayer { page: at as usize + i, words }));
                e.apply(ops)
            })
        }
    })
}

/// Attach the live detector's recent buffered preview frames (up to 4) to page `page` so
/// `reader_scan_process` can automatically run glare or low-light burst merging when needed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_attach_burst(scan: *mut ReaderScan, page: u32, detector: *const ReaderDetector) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let Some(det) = (unsafe { detector.as_ref() }) else {
            return Ok(());
        };
        let frames: Vec<BurstFrame> = {
            let b = det.burst.lock().unwrap_or_else(|e| e.into_inner());
            b.1.iter().cloned().collect()
        };
        if frames.is_empty() {
            return Ok(());
        }
        let mut d = s.lock();
        let i = d.page(page)?;
        d.pages[i].burst = frames;
        Ok(())
    })
}

/// Non-destructive thumb-over-text hint for page `page` (`*detected = 1` if a finger/thumb
/// touches printed text; `0` otherwise). Call after `reader_scan_process`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_thumb_over_text(scan: *const ReaderScan, page: u32, detected: *mut u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let d = s.lock();
        let i = d.page(page)?;
        unsafe { out(detected, u32::from(d.pages[i].thumb_over_text)) }
    })
}

/// Apply a user-painted manual margin brush mask (`mask_w` × `mask_h`, non-zero = brush) to page
/// `page` using text-safe harmonic fill (0 printed-ink pixels touched). Returns the share of the
/// painted mask protected by the ink guard (`0..1`) in `guarded_share` (if non-null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_fill_margin(
    scan: *mut ReaderScan,
    page: u32,
    mask: *const u8,
    mask_len: usize,
    mask_w: u32,
    mask_h: u32,
    guarded_share: *mut f32,
) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let need = mask_w as usize * mask_h as usize;
        if mask.is_null() || mask_w == 0 || mask_h == 0 || mask_len < need {
            return Err(bad("invalid margin mask"));
        }
        let data = unsafe { std::slice::from_raw_parts(mask, need) }.to_vec();
        {
            let mut d = s.lock();
            let i = d.page(page)?;
            d.versions += 1;
            d.pages[i].version = d.versions;
            d.pages[i].made = None;
            d.pages[i].margin_mask = Some((mask_w, mask_h, data));
        }
        let cancel = reader_core::CancelToken::new();
        let _ = s.made(page, &cancel)?;
        let share = {
            let d = s.lock();
            let i = d.page(page)?;
            d.pages[i].margin_guarded_share
        };
        if !guarded_share.is_null() {
            unsafe { out(guarded_share, share) }?;
        }
        Ok(())
    })
}

/// Clear any manual margin brush strokes on page `page`, restoring the untouched original page.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_scan_clear_margin(scan: *mut ReaderScan, page: u32) -> ReaderStatus {
    call(|| {
        let s = unsafe { scan_ref(scan) }?;
        let mut d = s.lock();
        let i = d.page(page)?;
        d.versions += 1;
        d.pages[i].version = d.versions;
        d.pages[i].made = None;
        d.pages[i].margin_mask = None;
        d.pages[i].margin_guarded_share = 0.0;
        Ok(())
    })
}

/// A page detector for one camera (free it with reader_detector_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_detector_new(detector: *mut *mut ReaderDetector) -> ReaderStatus {
    call(|| unsafe {
        out(
            detector,
            Box::into_raw(Box::new(ReaderDetector {
                d: Mutex::new(reader_scan::detect::Detector::new()),
                burst: Mutex::new((0, VecDeque::with_capacity(4))),
                start: std::time::Instant::now(),
            })),
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_detector_free(detector: *mut ReaderDetector) {
    if !detector.is_null() {
        // SAFETY: from reader_detector_new, freed once.
        drop(unsafe { Box::from_raw(detector) });
    }
}

/// Forget what it saw (the camera moved to another page, or came back).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_detector_reset(detector: *mut ReaderDetector) {
    // SAFETY: from reader_detector_new (may be null).
    if let Some(d) = unsafe { detector.as_ref() } {
        d.d.lock().unwrap_or_else(|e| e.into_inner()).reset();
        d.burst.lock().unwrap_or_else(|e| e.into_inner()).1.clear();
    }
}

/// A page was just taken (by Auto or the shutter): `steady` waits until a page turns or the
/// camera moves, so a page held still isn't taken twice. (A hand's jolt can count as a turn.)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_detector_taken(detector: *mut ReaderDetector) {
    // SAFETY: from reader_detector_new (may be null).
    if let Some(d) = unsafe { detector.as_ref() } {
        d.d.lock().unwrap_or_else(|e| e.into_inner()).taken();
    }
}

/// Look for a page in a frame's luma plane: `width` × `height` bytes, rows `row_stride` apart
/// (`len` bytes in all, CameraX's plane 0), `rotation` the degrees the frame is turned from
/// upright. About 640 × 480 is what it's made for (bigger frames are sampled down). Timed as it's
/// called: holding a page, steady and tips go by time, so frames may come at any rate (fewer to
/// save power); a pause longer than half a second starts afresh.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_detector_look(detector: *mut ReaderDetector, luma: *const u8, len: usize, width: u32, height: u32, row_stride: u32, rotation: u32, seen: *mut ReaderSeen) -> ReaderStatus {
    call(|| {
        // SAFETY: from reader_detector_new.
        let d = unsafe { detector.as_ref() }.ok_or_else(|| bad("no detector"))?;
        if luma.is_null() || len == 0 {
            return Err(bad("no frame"));
        }
        // SAFETY: `len` bytes at `luma`, the caller's.
        let plane = unsafe { std::slice::from_raw_parts(luma, len) };
        let t = std::time::Instant::now();
        let mut det = d.d.lock().unwrap_or_else(|e| e.into_inner());
        let s = det.look(plane, width as usize, height as usize, row_stride as usize, rotation, d.start.elapsed().as_secs_f64()).ok_or_else(|| bad("the frame is shorter than its size"))?;
        let progress = det.progress();
        drop(det);
        use reader_scan::detect::Tip;
        let tip = match s.tip {
            Tip::Found => READER_TIP_FOUND,
            Tip::Dark => READER_TIP_DARK,
            Tip::Blurry => READER_TIP_BLURRY,
            Tip::LowContrast => READER_TIP_LOW_CONTRAST,
            Tip::PartlyOut => READER_TIP_PARTLY_OUT,
            Tip::NoPage => READER_TIP_NO_PAGE,
        };
        let r = ReaderSeen { quad: s.quad.unwrap_or_default(), found: s.quad.is_some() as u32, steady: s.steady as u32, small: s.small as u32, dark: s.dark as u32, micros: t.elapsed().as_micros().min(u32::MAX as u128) as u32, tip, progress };
        unsafe { out(seen, r) }
    })
}

/// Look for a page in a camera's YUV 4:2:0 frame (luma + half-resolution Cb and Cr planes,
/// `uv_px` = 1 for planar I420 or 2 for semi-planar NV12/NV21): uses colour-agnostic coarse
/// silhouette detection on misses and keeps a tiny 4-frame preview ring buffer for automatic
/// post-capture glare and low-light burst merging.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn reader_detector_look_yuv(
    detector: *mut ReaderDetector,
    luma: *const u8,
    luma_len: usize,
    width: u32,
    height: u32,
    luma_stride: u32,
    cb: *const u8,
    cb_len: usize,
    cr: *const u8,
    cr_len: usize,
    uv_stride: u32,
    uv_px: u32,
    rotation: u32,
    seen: *mut ReaderSeen,
) -> ReaderStatus {
    call(|| {
        let d = unsafe { detector.as_ref() }.ok_or_else(|| bad("no detector"))?;
        if luma.is_null() || luma_len == 0 {
            return Err(bad("no frame"));
        }
        let y_plane = unsafe { std::slice::from_raw_parts(luma, luma_len) };
        let cb_plane = if !cb.is_null() && cb_len > 0 { unsafe { std::slice::from_raw_parts(cb, cb_len) } } else { &[] };
        let cr_plane = if !cr.is_null() && cr_len > 0 { unsafe { std::slice::from_raw_parts(cr, cr_len) } } else { &[] };
        let t = std::time::Instant::now();
        let mut det = d.d.lock().unwrap_or_else(|e| e.into_inner());
        let s = det
            .look_yuv(
                y_plane,
                width as usize,
                height as usize,
                luma_stride as usize,
                cb_plane,
                cr_plane,
                uv_stride as usize,
                uv_px as usize,
                rotation,
                d.start.elapsed().as_secs_f64(),
            )
            .ok_or_else(|| bad("the frame is shorter than its size"))?;
        let progress = det.progress();
        drop(det);
        // Sample every 2nd frame (~7.5 Hz) into the 4-frame preview ring buffer (~0.5 s span).
        {
            let mut b = d.burst.lock().unwrap_or_else(|e| e.into_inner());
            b.0 = b.0.wrapping_add(1);
            if b.0.is_multiple_of(2)
                && let Some(bf) = yuv_to_upright_rgb(
                    y_plane,
                    cb_plane,
                    cr_plane,
                    width as usize,
                    height as usize,
                    luma_stride as usize,
                    uv_stride as usize,
                    uv_px as usize,
                    rotation,
                )
            {
                if b.1.len() >= 4 {
                    b.1.pop_front();
                }
                b.1.push_back(bf);
            }
        }
        use reader_scan::detect::Tip;
        let tip = match s.tip {
            Tip::Found => READER_TIP_FOUND,
            Tip::Dark => READER_TIP_DARK,
            Tip::Blurry => READER_TIP_BLURRY,
            Tip::LowContrast => READER_TIP_LOW_CONTRAST,
            Tip::PartlyOut => READER_TIP_PARTLY_OUT,
            Tip::NoPage => READER_TIP_NO_PAGE,
        };
        let r = ReaderSeen { quad: s.quad.unwrap_or_default(), found: s.quad.is_some() as u32, steady: s.steady as u32, small: s.small as u32, dark: s.dark as u32, micros: t.elapsed().as_micros().min(u32::MAX as u128) as u32, tip, progress };
        unsafe { out(seen, r) }
    })
}

fn sample_mean_luma(rgb: &[u8]) -> f32 {
    if rgb.len() < 3 {
        return 255.0;
    }
    let (mut sum, mut n) = (0u64, 0u64);
    for px in rgb.as_chunks::<3>().0.iter().step_by(17) {
        sum += (px[0] as u64 * 77 + px[1] as u64 * 150 + px[2] as u64 * 29) >> 8;
        n += 1;
    }
    if n == 0 { 255.0 } else { sum as f32 / n as f32 }
}

/// Convert a YUV 4:2:0 frame downsampled to <= 640 px long side into an upright RGB8 `BurstFrame`.
#[allow(clippy::too_many_arguments)]
fn yuv_to_upright_rgb(
    y_plane: &[u8],
    cb_plane: &[u8],
    cr_plane: &[u8],
    w: usize,
    h: usize,
    y_stride: usize,
    uv_stride: usize,
    uv_px: usize,
    rotation: u32,
) -> Option<BurstFrame> {
    if w < 16 || h < 16 || y_stride < w || y_plane.len() < y_stride * (h - 1) + w {
        return None;
    }
    let step = (w.max(h) / 640).max(1);
    let (sw, sh) = (w / step, h / step);
    let (uw, uh) = (w / 2, h / 2);
    let has_uv = uv_px >= 1
        && uw >= 8
        && uh >= 8
        && uv_stride >= uw.saturating_mul(uv_px)
        && cb_plane.len() > uv_stride.saturating_mul(uh - 1) + (uw - 1) * uv_px
        && cr_plane.len() > uv_stride.saturating_mul(uh - 1) + (uw - 1) * uv_px;
    let rot = rotation % 360;
    let (ow, oh) = if rot == 90 || rot == 270 { (sh, sw) } else { (sw, sh) };
    let mut rgb = vec![0u8; ow * oh * 3];
    for sy in 0..sh {
        let py = sy * step;
        let uy = (py / 2).min(uh.saturating_sub(1)) * uv_stride;
        for sx in 0..sw {
            let px = sx * step;
            let yv = y_plane[py * y_stride + px] as i32;
            let (r, g, b) = if has_uv {
                let ux = (px / 2).min(uw.saturating_sub(1)) * uv_px;
                let cb = cb_plane[uy + ux] as i32 - 128;
                let cr = cr_plane[uy + ux] as i32 - 128;
                let r = (yv + ((359 * cr) >> 8)).clamp(0, 255) as u8;
                let g = (yv - ((88 * cb + 183 * cr) >> 8)).clamp(0, 255) as u8;
                let b = (yv + ((454 * cb) >> 8)).clamp(0, 255) as u8;
                (r, g, b)
            } else {
                let g = yv.clamp(0, 255) as u8;
                (g, g, g)
            };
            let (ox, oy) = match rot {
                90 => (sh - 1 - sy, sx),
                180 => (sw - 1 - sx, sh - 1 - sy),
                270 => (sy, sw - 1 - sx),
                _ => (sx, sy),
            };
            let k = (oy * ow + ox) * 3;
            rgb[k] = r;
            rgb[k + 1] = g;
            rgb[k + 2] = b;
        }
    }
    Some(BurstFrame { w: ow as u32, h: oh as u32, rgb })
}

/// PP-OCR's files (the four Windows fetches: PP-OCRv6 small's detection and recognition), as
/// crates/ocr/scripts/fetch-models.sh pins them: folder/file, where the release service serves it
/// by content hash, and the SHA-256.
fn models() -> &'static [(CString, CString, CString)] {
    static M: OnceLock<Vec<(CString, CString, CString)>> = OnceLock::new();
    M.get_or_init(|| {
        let script = include_str!("../../ocr/scripts/fetch-models.sh");
        let base = script.lines().find_map(|l| l.strip_prefix("BASE=")).unwrap_or_default();
        script
            .lines()
            .filter_map(|l| {
                let mut w = l.strip_prefix("fetch ")?.split_whitespace();
                let (model, file, sha, remote) = (w.next()?, w.next()?, w.next()?, w.next()?);
                matches!(model, "PP-OCRv6_small_det" | "PP-OCRv6_small_rec").then(|| {
                    let c = |s: String| CString::new(s).unwrap_or_default();
                    (c(format!("{model}/{file}")), c(format!("{base}/{sha}/{remote}")), c(sha.to_string()))
                })
            })
            .collect()
    })
}

/// How many model files PP-OCR needs (reader_ocr_model).
#[unsafe(no_mangle)]
pub extern "C" fn reader_ocr_model_count() -> usize {
    get(0, || models().len())
}

/// Model file `index`: where it goes, where to fetch it, and its SHA-256.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_ocr_model(index: usize, model: *mut ReaderOcrModel) -> ReaderStatus {
    call(|| {
        let (p, u, h) = models().get(index).ok_or_else(|| bad("no such model file"))?;
        unsafe { out(model, ReaderOcrModel { path: p.as_ptr(), url: u.as_ptr(), sha256: h.as_ptr() }) }
    })
}

/// Whether `path`'s bytes have the SHA-256 `sha`.
fn hash_is(path: &Path, sha: &CStr) -> Result<bool, Fail> {
    use sha2::{Digest, Sha256};
    let mut f = std::fs::File::open(path).map_err(|e| io(&path.display().to_string(), e))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = std::io::Read::read(&mut f, &mut buf).map_err(|e| io(&path.display().to_string(), e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let hex: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex.as_bytes() == sha.to_bytes())
}

/// Whether the file at `path` is model file `index` (its SHA-256): check a download before it's
/// moved into place. READER_STATUS_INVALID_ARGUMENT when it isn't.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_ocr_check_model(index: usize, path: *const c_char) -> ReaderStatus {
    call(|| {
        let (p, _, h) = models().get(index).ok_or_else(|| bad("no such model file"))?;
        let path = unsafe { text_arg(path, "the path") }?.ok_or_else(|| bad("no path"))?;
        if !hash_is(Path::new(path), h)? {
            return Err(bad(&format!("{path} isn't {}", p.to_string_lossy())));
        }
        Ok(())
    })
}

/// Use the models in folder `dir` (each file at its reader_ocr_model path, every one checked):
/// READER_STATUS_INVALID_ARGUMENT naming the first missing or wrong one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_ocr_set_models(dir: *const c_char) -> ReaderStatus {
    call(|| {
        let dir = PathBuf::from(unsafe { text_arg(dir, "the folder") }?.ok_or_else(|| bad("no folder"))?);
        for (p, _, h) in models() {
            let file = dir.join(p.to_string_lossy().as_ref());
            if !file.is_file() || !hash_is(&file, h)? {
                return Err(bad(&format!("{} is missing or isn't the pinned file", p.to_string_lossy())));
            }
        }
        *MODELS.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
        Ok(())
    })
}
