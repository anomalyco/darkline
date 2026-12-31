//! Tear property tests for the Phase 0 format-plugin seam and its capability gating.
//!
//! Each trial opens the real synthetic read-only test document (and real PDFs, including valid
//! PDFs with a preamble or a `.rdrt` name, garbage, ZIP headers and truncated PDFs), renders
//! pages on the CPU and (with `READER_TEAR_GPU=1`) through the GPU page renderer across every
//! `PageTheme` at seeded scales, checks real text extraction, search, selection and document
//! export, reflows a reflowable document and follows its `DocLocation`, converts to PDF and
//! verifies exact page sizes, searchable text, outline/link/metadata preservation and rendered
//! pixel fidelity, prints via PDF, opens the converted PDF for editing and rotates a page, drives
//! the real desktop app, mobile view and C ABI through read-only gating, settings and error flows.
//!
//! Planted bugs (all real mutations of the path under test):
//! - `format-pdf-sniff-broken` (default) routes preamble or `.rdrt` PDFs past the PDF fast path;
//! - `format-readonly-edit-allowed` wraps the test format's backend with an editable capability;
//! - `format-disabled-ignored` enables a disabled format just before opening it;
//! - `format-convert-loses-text` converts with `text_layer: false`;
//! - `format-theme-ignored` renders non-original themes as `Original`;
//! - `format-convert-wrong-size` mutates the converted PDF's page sizes through a real page edit.
use crate::common;
use reader_core::test_format::{FORMAT_ID, SETTINGS_ID, TestDocBuilder, TestFormatPlugin};
use reader_core::{
    Backend, Bitmap, CancelToken, DocInfo, DocLocation, DocSource, Document, Error, ErrorKind,
    FormatCapabilities, FormatId, FormatMeta, FormatPlugin, FormatRegistry, Granularity, LinkTarget,
    OpenOptions, OutlineItem, PageTheme, PixelRect, Rasterizer, ReflowOptions, RenderRequest,
    SearchOptions, Selection, Size, TextSource,
};
use reader_desktop::app::App as DesktopApp;
use reader_desktop::chrome::Failure as OpenFailure;
use reader_desktop::rune::{Env, Runtime};
use reader_desktop::{commands, config, edit as desk_edit, export as desk_export, settings};
use reader_export::{Format as ExportFormat, Options as ExportOptions, TextMode};
use reader_mobile_view::{MobileView, Request as MobileRequest, Sheet as MobileSheet, Tool as MobileTool};
use reader_ops::convert::{ConvertOptions, to_edit_doc, to_pdf};
use reader_ops::edit::{Op, SaveMode, SaveOptions};
use reader_ops::print::{PrintOptions, print_to};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "format-readonly";
const BUG: &str = "format-pdf-sniff-broken";
const EDIT_BUG: &str = "format-readonly-edit-allowed";
const DISABLED_BUG: &str = "format-disabled-ignored";
const TEXT_BUG: &str = "format-convert-loses-text";
const THEME_BUG: &str = "format-theme-ignored";
const SIZE_BUG: &str = "format-convert-wrong-size";
const MAX_STEPS: usize = 3;
const WINDOW: (f32, f32) = (1200.0, 900.0);
const PHONE: (f32, f32) = (390.0, 844.0);
const FRAME: f64 = 1.0 / 60.0;
const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bug {
    None,
    PdfSniffBroken,
    ReadonlyEditAllowed,
    DisabledIgnored,
    ConvertLosesText,
    ThemeIgnored,
    ConvertWrongSize,
}

impl Bug {
    fn named(name: Option<&str>) -> Self {
        match name {
            Some(BUG) => Self::PdfSniffBroken,
            Some(EDIT_BUG) => Self::ReadonlyEditAllowed,
            Some(DISABLED_BUG) => Self::DisabledIgnored,
            Some(TEXT_BUG) => Self::ConvertLosesText,
            Some(THEME_BUG) => Self::ThemeIgnored,
            Some(SIZE_BUG) => Self::ConvertWrongSize,
            _ => Self::None,
        }
    }
}

fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn byte(z: u64, lo: u8, hi: u8) -> u8 {
    (u32::from(lo) + (z % u64::from(hi - lo + 1)) as u32) as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ThemeSpec {
    Original,
    Sepia,
    Sage,
    Night(bool),
    Custom { paper: [u8; 3], ink: [u8; 3], keep: bool },
}

impl ThemeSpec {
    fn theme(self) -> PageTheme {
        match self {
            Self::Original => PageTheme::Original,
            Self::Sepia => PageTheme::Sepia,
            Self::Sage => PageTheme::Sage,
            Self::Night(keep) => PageTheme::dark(keep),
            Self::Custom { paper, ink, keep } => PageTheme::custom(paper, ink, keep),
        }
    }
}

fn theme_specs() -> Vec<ThemeSpec> {
    vec![
        ThemeSpec::Original,
        ThemeSpec::Sepia,
        ThemeSpec::Sage,
        ThemeSpec::Night(true),
        ThemeSpec::Night(false),
        ThemeSpec::Custom { paper: [0xFA, 0xF4, 0xE8], ink: [0x3B, 0x30, 0x26], keep: true },
        ThemeSpec::Custom { paper: [0x1E, 0x22, 0x2A], ink: [0xDC, 0xE2, 0xEC], keep: false },
    ]
}

#[derive(Clone, Copy, Debug, Default)]
struct Layout {
    /// x, y, width, height in page points.
    rect: [f32; 4],
    photo: [f32; 4],
    text_x: f32,
    text_y: f32,
    text_size: f32,
}

#[derive(Clone, Debug)]
struct Spec {
    seed: u64,
    page_sizes: Vec<(f32, f32)>,
    layouts: Vec<Layout>,
    page_words: Vec<Vec<String>>,
    ink_rgb: [u8; 3],
    rect_rgba: [u8; 4],
    photo_rgb: [u8; 3],
    version: String,
    title: String,
    author: String,
    subject: String,
    uri: String,
    note_text: String,
    attach_payload: Vec<u8>,
    scale: f32,
    dpi: f32,
    reflow_width: f32,
    reflow_font: f32,
    reflow_height: f32,
    reflow_font_large: f32,
    reflow_width_large: f32,
}

const WORDS: [&str; 16] = [
    "amber", "brisk", "canyon", "dusk", "ember", "falcon", "garnet", "harbor",
    "island", "jasper", "lagoon", "meadow", "nectar", "orchard", "quartz", "velvet",
];

fn layout_for(w: f32, h: f32) -> Layout {
    Layout {
        rect: [0.08 * w, 0.08 * h, 0.24 * w, 0.22 * h],
        photo: [0.64 * w, 0.08 * h, 0.26 * w, 0.26 * h],
        text_x: 0.10 * w,
        text_y: 0.56 * h,
        text_size: 16.0,
    }
}

impl Spec {
    fn from_seed(seed: u64) -> Self {
        let dims = [
            (595.2756f32, 396.8504f32),
            (396.8504, 283.4646),
            (283.4646, 425.1969),
            (320.5, 430.25),
        ];
        let (bw, bh) = dims[(seed as usize) % dims.len()];
        let count = 1 + ((seed >> 8) as usize % 4);
        let page_sizes: Vec<(f32, f32)> = (0..count)
            .map(|p| (bw + p as f32 * 0.2756, bh + p as f32 * 0.1378))
            .collect();
        let layouts = page_sizes.iter().map(|&(w, h)| layout_for(w, h)).collect();
        let start = ((seed >> 16) as usize) % WORDS.len();
        let page_words: Vec<Vec<String>> = (0..count)
            .map(|p| (0..3).map(|j| WORDS[(start + p * 3 + j) % WORDS.len()].to_string()).collect())
            .collect();
        let h = |k: u64| mix64(seed.wrapping_add(k.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
        let ink_rgb = [byte(h(1), 10, 40), byte(h(2), 10, 40), byte(h(3), 10, 40)];
        let rect_rgba = [byte(h(4), 40, 210), byte(h(5), 40, 210), byte(h(6), 40, 210), 255];
        let photo_rgb = [byte(h(7), 40, 190), byte(h(8), 40, 190), byte(h(9), 40, 190)];
        let version = ["1.4", "1.7", "2.0"][((seed >> 24) as usize) % 3].to_string();
        let title = format!("Format Readonly {}", seed & 0xFFFF);
        let author = format!("Reader {}", (seed >> 32) & 15);
        let subject = "Phase 0 capability gating".to_string();
        let uri = format!("https://example.org/{}", page_words[0][2]);
        let note_text = format!("Note {}", page_words[0][0]);
        let attach_payload = format!("attachment-{}-{}", seed & 0xFFFF, page_words[0][1]).into_bytes();
        let scale = SCALES[((seed >> 40) as usize) % SCALES.len()];
        let dpi = [96.0f32, 120.0, 150.0][((seed >> 44) as usize) % 3];
        let reflow_width = [160.0f32, 190.0][((seed >> 48) as usize) % 2];
        let reflow_font = [11.0f32, 12.0, 13.0][((seed >> 52) as usize) % 3];
        Self {
            seed,
            page_sizes,
            layouts,
            page_words,
            ink_rgb,
            rect_rgba,
            photo_rgb,
            version,
            title,
            author,
            subject,
            uri,
            note_text,
            attach_payload,
            scale,
            dpi,
            reflow_width,
            reflow_font,
            reflow_height: 520.0,
            reflow_font_large: 18.0,
            reflow_width_large: 420.0,
        }
    }

    fn count(&self) -> usize {
        self.page_sizes.len()
    }

    fn outline(&self) -> Vec<OutlineItem> {
        let child_page = if self.count() > 1 { 1 } else { 0 };
        vec![
            OutlineItem {
                title: "Part One".into(),
                page: Some(0),
                top: Some(10.0),
                children: vec![OutlineItem {
                    title: "Chapter One".into(),
                    page: Some(child_page),
                    top: Some(20.0),
                    ..Default::default()
                }],
                ..Default::default()
            },
            OutlineItem {
                title: "Part Two".into(),
                page: Some(self.count() - 1),
                top: Some(30.0),
                ..Default::default()
            },
        ]
    }
}

fn build_fixed(spec: &Spec) -> Vec<u8> {
    let mut b = TestDocBuilder::new()
        .title(spec.title.clone())
        .author(spec.author.clone())
        .subject(spec.subject.clone())
        .keywords("format,readonly,capability".to_string())
        .creator("tear".to_string())
        .version(spec.version.clone());
    for p in 0..spec.count() {
        let (w, h) = spec.page_sizes[p];
        let l = spec.layouts[p];
        b = b.page(w, h);
        b = b.rect(l.rect[0], l.rect[1], l.rect[2], l.rect[3], spec.rect_rgba[0], spec.rect_rgba[1], spec.rect_rgba[2], spec.rect_rgba[3]);
        b = b.photo(l.photo[0], l.photo[1], l.photo[2], l.photo[3], spec.photo_rgb[0], spec.photo_rgb[1], spec.photo_rgb[2]);
        b = b.text(l.text_x, l.text_y, l.text_size, spec.ink_rgb[0], spec.ink_rgb[1], spec.ink_rgb[2], spec.page_words[p].join(" "));
        if p == 0 {
            let target = if spec.count() > 1 { 1 } else { 0 };
            b = b.link_page(10.0, h * 0.78, 70.0, h * 0.78 + 12.0, target, Some(15.5));
            b = b.link_uri(80.0, h * 0.78, 160.0, h * 0.78 + 12.0, spec.uri.clone());
        }
    }
    let child_page = if spec.count() > 1 { 1 } else { 0 };
    b = b
        .outline(0, 0, Some(10.0), "Part One")
        .outline(1, child_page, Some(20.0), "Chapter One")
        .outline(0, spec.count() - 1, Some(30.0), "Part Two")
        .note(0, 0, spec.note_text.clone())
        .attachment("notes.txt", "text/plain", &spec.attach_payload);
    b.build()
}

fn build_error_doc(drm: bool) -> Vec<u8> {
    let b = TestDocBuilder::new().title("Error fixture");
    let b = if drm { b.drm() } else { b.invalid() };
    b.page(220.0, 180.0).build()
}

struct ReflowFixture {
    bytes: Vec<u8>,
    blocks: Vec<(String, f32)>,
}

fn build_reflow(spec: &Spec) -> ReflowFixture {
    let mut blocks = Vec::new();
    let mut y = 44.0f32;
    let mut b = TestDocBuilder::new()
        .title("Reflow fixture")
        .author(spec.author.clone())
        .subject(spec.subject.clone())
        .version(spec.version.clone())
        .reflowable()
        .page(300.0, 400.0);
    for k in 0..4usize {
        let w = &spec.page_words[0];
        let o = (spec.seed as usize + k) % WORDS.len();
        let content = format!("{} {} {} {}", WORDS[o], WORDS[(o + 5) % WORDS.len()], WORDS[(o + 9) % WORDS.len()], w[2]);
        b = b.text(32.0, y, 14.0, spec.ink_rgb[0], spec.ink_rgb[1], spec.ink_rgb[2], content.clone());
        blocks.push((content, y));
        y += 60.0;
    }
    ReflowFixture { bytes: b.build(), blocks }
}

fn build_pdf_fixtures() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let plain = common::pages_by_width(&[420, 540]);
    let mut preamble = vec![b' '; 1018];
    preamble.extend_from_slice(&plain);
    let truncated = plain[..plain.len().min(48)].to_vec();
    let garbage = vec![b'G'; 4096];
    let mut zip = b"PK\x03\x04".to_vec();
    zip.extend_from_slice(&[0u8; 128]);
    (plain, preamble, truncated, garbage, zip)
}

// ---- Host-side open helpers with the planted format faults --------------------------------

fn pdf_sniff_broken(bytes: &[u8], name: Option<&str>) -> bool {
    if !reader_core::format::has_pdf_header(bytes) {
        return false;
    }
    let ext_ok = name
        .and_then(|n| Path::new(n).extension())
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
    let starts = bytes.starts_with(b"%PDF-");
    !starts || !ext_ok
}

fn open_bytes_host(bytes: Vec<u8>, name: Option<&str>, bug: Bug) -> Result<Document, Error> {
    if bug == Bug::PdfSniffBroken && pdf_sniff_broken(&bytes, name) {
        // A genuine broken dispatch: the misrouted file goes to the test-format plugin, whose
        // parser rejects the PDF bytes with its real error instead of a synthetic one.
        let mut source = DocSource::from_bytes(bytes);
        if let Some(name) = name {
            source = source.with_name(name);
        }
        return TestFormatPlugin::new()
            .open(source, &OpenOptions::default())
            .map(Document::from_backend);
    }
    Document::from_bytes_with(bytes, name, FormatRegistry::global(), &OpenOptions::default())
}

fn open_path_host(path: &Path, bug: Bug) -> Result<Document, Error> {
    let bytes = std::fs::read(path).map_err(|e| Error::new(ErrorKind::Io, e.to_string()))?;
    let name = path.file_name().and_then(|n| n.to_str());
    if bug == Bug::PdfSniffBroken && pdf_sniff_broken(&bytes, name) {
        return open_bytes_host(bytes, name, bug);
    }
    Document::open(path)
}

fn restore_formats() {
    config::set_format_enabled(FORMAT_ID, SETTINGS_ID, true);
    FormatRegistry::global().reset_enabled();
}

static FORMAT_LOCK: Mutex<()> = Mutex::new(());

struct FormatRestoreGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl FormatRestoreGuard {
    fn hold() -> Self {
        let lock = FORMAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        Self { _lock: lock }
    }

    fn disabled(bug: Bug) -> Self {
        let guard = Self::hold();
        config::set_format_enabled(FORMAT_ID, SETTINGS_ID, false);
        if bug == Bug::DisabledIgnored {
            FormatRegistry::global().set_enabled(FORMAT_ID, true);
        }
        guard
    }
}

impl Drop for FormatRestoreGuard {
    fn drop(&mut self) {
        restore_formats();
    }
}

// ---- Planted editable backend (only with format-readonly-edit-allowed) --------------------

struct EditableBackend {
    inner: Box<dyn Backend>,
}

impl Backend for EditableBackend {
    fn name(&self) -> &'static str {
        self.inner.name()
    }
    fn format(&self) -> FormatId {
        self.inner.format()
    }
    fn capabilities(&self) -> FormatCapabilities {
        self.inner.capabilities().union(FormatCapabilities::EDITABLE)
    }
    fn format_version(&self) -> Option<String> {
        self.inner.format_version()
    }
    fn reflow_options(&self) -> Option<&ReflowOptions> {
        self.inner.reflow_options()
    }
    fn reflow(&self, opts: &ReflowOptions, cancel: &CancelToken) -> Option<reader_core::Result<Box<dyn Backend>>> {
        self.inner
            .reflow(opts, cancel)
            .map(|r| r.map(|b| Box::new(EditableBackend { inner: b }) as Box<dyn Backend>))
    }
    fn pagination_state(&self) -> reader_core::PaginationState {
        self.inner.pagination_state()
    }
    fn settle_pagination(&self, cancel: &CancelToken) -> Option<reader_core::Result<Box<dyn Backend>>> {
        self.inner
            .settle_pagination(cancel)
            .map(|r| r.map(|b| Box::new(EditableBackend { inner: b }) as Box<dyn Backend>))
    }
    fn anchor_at(&self, page: usize, top: Option<f32>) -> DocLocation {
        self.inner.anchor_at(page, top)
    }
    fn locate(&self, loc: &DocLocation) -> Option<(usize, Option<f32>)> {
        self.inner.locate(loc)
    }
    fn note_preview(&self, page: usize, link_index: usize) -> Option<reader_core::NotePreview> {
        self.inner.note_preview(page, link_index)
    }
    fn seals(&self) -> &[reader_core::SealInfo] {
        self.inner.seals()
    }
    fn text_source(&self) -> TextSource {
        self.inner.text_source()
    }
    fn attachments_meta(&self) -> Vec<reader_core::AttachmentMeta> {
        self.inner.attachments_meta()
    }
    fn read_attachment(&self, index: usize, max_bytes: usize) -> reader_core::Result<Vec<u8>> {
        self.inner.read_attachment(index, max_bytes)
    }
    fn page_count(&self) -> usize {
        self.inner.page_count()
    }
    fn page_size(&self, page: usize) -> reader_core::Result<Size> {
        self.inner.page_size(page)
    }
    fn page_sizes(&self) -> Vec<Size> {
        self.inner.page_sizes()
    }
    fn page_sizes_known(&self) -> bool {
        self.inner.page_sizes_known()
    }
    fn seed_page_sizes(&self, sizes: Vec<Size>) -> bool {
        self.inner.seed_page_sizes(sizes)
    }
    fn info(&self) -> DocInfo {
        self.inner.info()
    }
    fn is_encrypted(&self) -> bool {
        self.inner.is_encrypted()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        self.inner.outline()
    }
    fn links(&self, page: usize) -> Vec<reader_core::outline::PageLink> {
        self.inner.links(page)
    }
    fn content(&self, page: usize) -> reader_core::Result<reader_core::PageContent> {
        self.inner.content(page)
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self.inner.rasterizer()
    }
    fn bytes(&self) -> Option<&[u8]> {
        self.inner.bytes()
    }
    fn display_list(&self, page: usize, scale: f32, opts: reader_core::display::ListOptions) -> Option<reader_core::display::PageList> {
        self.inner.display_list(page, scale, opts)
    }
}

struct EditableTestPlugin;

impl FormatPlugin for EditableTestPlugin {
    fn meta(&self) -> &'static FormatMeta {
        TestFormatPlugin::new().meta()
    }
    fn probe(&self, bytes: &[u8], ext: Option<&str>) -> u8 {
        TestFormatPlugin::new().probe(bytes, ext)
    }
    fn open(&self, source: DocSource, opts: &OpenOptions) -> reader_core::Result<Box<dyn Backend>> {
        TestFormatPlugin::new().open(source, opts).map(|b| Box::new(EditableBackend { inner: b }) as Box<dyn Backend>)
    }
}

// ---- Conversion helper with the planted conversion faults ---------------------------------

fn convert_to_pdf_host(doc: &Document, opts: &ConvertOptions, cancel: &CancelToken, bug: Bug) -> Result<Vec<u8>, String> {
    if bug != Bug::ConvertLosesText && bug != Bug::ConvertWrongSize {
        return to_pdf(doc, opts, cancel).map_err(|e| e.to_string());
    }
    if bug == Bug::ConvertLosesText {
        let mut o = opts.clone();
        o.text_layer = false;
        return to_pdf(doc, &o, cancel).map_err(|e| e.to_string());
    }
    let (mut ed, _report) = to_edit_doc(doc, opts, cancel).map_err(|e| e.to_string())?;
    let selected: Vec<usize> = match &opts.pages {
        Some(p) => p.clone(),
        None => (0..doc.page_count()).collect(),
    };
    for (out_idx, &src) in selected.iter().enumerate() {
        let s = doc.page_size(src).map_err(|e| e.to_string())?;
        let (rw, rh) = (f64::from(s.w), f64::from(s.h));
        let mut size = [rw.round(), rh.round()];
        if (size[0] - rw).abs() < 0.001 && (size[1] - rh).abs() < 0.001 {
            size[0] += 1.0;
        }
        ed.apply(Op::Resize { pages: vec![out_idx], size, fit: reader_ops::edit::crop::Fit::Scale })
            .map_err(|e| e.to_string())?;
    }
    ed.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).map_err(|e| e.to_string())
}

// ---- Pixel and geometry helpers -----------------------------------------------------------

fn effective_theme(theme: PageTheme, bug: Bug) -> PageTheme {
    if bug == Bug::ThemeIgnored && theme != PageTheme::Original {
        PageTheme::Original
    } else {
        theme
    }
}

fn render_cpu(doc: &Document, page: usize, scale: f32, theme: PageTheme, bug: Bug, region: Option<PixelRect>, cancel: &CancelToken) -> Result<Bitmap, String> {
    let req = RenderRequest { theme: effective_theme(theme, bug), region, ..RenderRequest::page(page, scale) };
    doc.render_complete(&req, cancel).map_err(|e| e.to_string())
}

fn pixel_at(data: &[u8], width: u32, height: u32, px: i64, py: i64) -> [u8; 4] {
    let x = px.clamp(0, i64::from(width) - 1) as u32;
    let y = py.clamp(0, i64::from(height) - 1) as u32;
    let i = (y * width + x) as usize * 4;
    [data[i], data[i + 1], data[i + 2], data[i + 3]]
}

fn point_at(data: &[u8], width: u32, height: u32, pt: (f32, f32), scale: f32) -> [u8; 4] {
    let x = (f64::from(pt.0) * f64::from(scale)).floor() as i64;
    let y = (f64::from(pt.1) * f64::from(scale)).floor() as i64;
    pixel_at(data, width, height, x, y)
}

fn near(got: [u8; 4], want: [u8; 4], tol: i32) -> bool {
    (0..3).all(|i| (i32::from(got[i]) - i32::from(want[i])).abs() <= tol)
}

fn require_near(got: [u8; 4], want: [u8; 4], tol: i32, what: &str) -> Result<(), String> {
    if !near(got, want, tol) {
        return Err(format!("{what}: pixel {got:?} is not within {tol} of {want:?}"));
    }
    Ok(())
}

fn ink_point(doc: &Document, page: usize) -> Result<(f32, f32), String> {
    let tp = doc.text_page(page).map_err(|e| e.to_string())?;
    let ch = tp.chars.iter().find(|c| !c.c.is_whitespace()).ok_or("page has no text glyph")?;
    let r = ch.quad.bbox();
    Ok(((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0))
}

fn photo_point(spec: &Spec, page: usize, cx: f32, cy: f32) -> (f32, f32) {
    let p = spec.layouts[page].photo;
    (p[0] + (cx + 0.5) / 16.0 * p[2], p[1] + (cy + 0.5) / 16.0 * p[3])
}

fn photo_cell_rgb(spec: &Spec, cx: i32, cy: i32) -> [u8; 3] {
    let t = cx + cy;
    let delta = 30 - (t * 60 / (2 * 15));
    [
        (i32::from(spec.photo_rgb[0]) + delta).clamp(0, 255) as u8,
        (i32::from(spec.photo_rgb[1]) + delta).clamp(0, 255) as u8,
        (i32::from(spec.photo_rgb[2]) + delta).clamp(0, 255) as u8,
    ]
}

fn rect_center(l: &Layout) -> (f32, f32) {
    (l.rect[0] + l.rect[2] / 2.0, l.rect[1] + l.rect[3] / 2.0)
}

// ---- GPU renderer (same path as the desktop views use) ------------------------------------

struct PageGpu {
    gpu: reader_render_gpu::Gpu,
    renderer: reader_render_gpu::Renderer,
}

fn page_gpu() -> Result<Option<&'static Mutex<PageGpu>>, String> {
    static GPU: OnceLock<Result<Mutex<PageGpu>, String>> = OnceLock::new();
    if !crate::ink_materials::gpu_requested() {
        return Ok(None);
    }
    GPU.get_or_init(|| PageGpu::new().map(Mutex::new)).as_ref().map(Some).map_err(Clone::clone)
}

impl PageGpu {
    fn new() -> Result<Self, String> {
        use reader_render_gpu::wgpu;
        reader_desktop::rune::gpu::register_wgsl_compiler();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = crate::ink_materials::poll_once(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .ok_or("GPU adapter request didn't finish")?
            .map_err(|e| format!("no GPU adapter: {e}"))?;
        let (device, queue) = crate::ink_materials::poll_once(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .ok_or("GPU device request didn't finish")?
            .map_err(|e| format!("no GPU device: {e}"))?;
        let renderer = reader_render_gpu::Renderer::new(&device).map_err(|e| e.to_string())?;
        Ok(Self { gpu: reader_render_gpu::Gpu { device, queue, adapter: adapter.get_info().name }, renderer })
    }

    fn draw(&mut self, doc: &Document, page: usize, scale: f32, theme: PageTheme) -> Result<(Vec<u8>, u32, u32), String> {
        use reader_core::display::vello_cpu::{kurbo::Affine, peniko::Color};
        use reader_render_gpu::{PageScene, Placement, wgpu};
        let list_opts = reader_core::display::ListOptions { theme, ..Default::default() };
        if doc.display_list(page, scale, list_opts).is_none() {
            return Err(format!("page {page} has no display list for GPU rendering"));
        }
        let scene = PageScene::build_with(doc, page, scale, list_opts).map_err(|e| e.to_string())?;
        let size = doc.page_size(page).map_err(|e| e.to_string())?;
        let (width, height) = RenderRequest::full_pixels(size, scale);
        let device = &self.gpu.device;
        let target = reader_render_gpu::target_texture(device, width, height);
        let view = target.create_view(&Default::default());
        let [r, g, b, a] = theme.paper();
        let placement = Placement { scene: &scene, transform: Affine::scale(f64::from(scale)), clip: None };
        self.renderer.render_complete(&self.gpu, &view, width, height, Color::from_rgba8(r, g, b, a), &[placement]).map_err(|e| e.to_string())?;
        let row = (width * 4).div_ceil(256) * 256;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: u64::from(row * height), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
            target.size(),
        );
        self.gpu.queue.submit([encoder.finish()]);
        let (tx, rx) = channel();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        rx.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        let mapped = buffer.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        Ok((mapped.chunks(row as usize).flat_map(|r| &r[..(width * 4) as usize]).copied().collect(), width, height))
    }
}
// ---- Worker thread owning the trial fixture and running each action ------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    OpenCore,
    TextSearchExport,
    Reflow,
    ConvertRoundTrip,
    RenderTheme { theme: ThemeSpec, scale: u8 },
    GpuParity { theme: ThemeSpec },
    DesktopReadonly,
    DesktopErrors,
    MobileReadonly,
    FfiAbi,
}

fn outline_matches(got: &[OutlineItem], want: &[OutlineItem], top_tol: Option<f32>) -> Result<(), String> {
    if got.len() != want.len() {
        return Err(format!("outline length {} != {}", got.len(), want.len()));
    }
    for (g, e) in got.iter().zip(want) {
        if g.title != e.title {
            return Err(format!("outline title {:?} != {:?}", g.title, e.title));
        }
        if g.page != e.page {
            return Err(format!("outline {:?} page {:?} != {:?}", g.title, g.page, e.page));
        }
        if let Some(tol) = top_tol {
            match (g.top, e.top) {
                (Some(a), Some(b)) if (a - b).abs() <= tol => {}
                (None, None) => {}
                _ => return Err(format!("outline {:?} top {:?} != {:?}", g.title, g.top, e.top)),
            }
        }
        outline_matches(&g.children, &e.children, top_tol)?;
    }
    Ok(())
}

fn remap_outline(items: &[OutlineItem], map: &HashMap<usize, usize>) -> Vec<OutlineItem> {
    let mut out = Vec::new();
    for item in items {
        let children = remap_outline(&item.children, map);
        let excluded = item.page.is_some_and(|p| !map.contains_key(&p));
        if excluded && children.is_empty() {
            continue;
        }
        out.push(OutlineItem {
            title: item.title.clone(),
            page: item.page.and_then(|p| map.get(&p).copied()),
            top: item.top,
            open: item.open,
            action: item.action.clone(),
            children,
        });
    }
    out
}

struct Worker {
    dir: PathBuf,
    spec: Spec,
    bug: Bug,
    valid_rdrt: PathBuf,
    drm_rdrt: PathBuf,
    invalid_rdrt: PathBuf,
    reflow_rdrt: PathBuf,
    pdf_plain_pdf: PathBuf,
    pdf_plain_rdrt: PathBuf,
    pdf_preamble_rdrt: PathBuf,
    fixed_bytes: Vec<u8>,
    preamble_bytes: Vec<u8>,
    truncated_bytes: Vec<u8>,
    garbage_bytes: Vec<u8>,
    zip_bytes: Vec<u8>,
    reflow: ReflowFixture,
    plugin_restore: bool,
}

impl Worker {
    fn new(dir: PathBuf, seed: u64, bug: Bug) -> Result<Self, String> {
        let spec = Spec::from_seed(seed);
        let fixed_bytes = build_fixed(&spec);
        let (pdf_bytes, preamble_bytes, truncated_bytes, garbage_bytes, zip_bytes) = build_pdf_fixtures();
        let reflow = build_reflow(&spec);
        let w = |name: &str, bytes: &[u8]| -> Result<PathBuf, String> {
            let p = dir.join(name);
            std::fs::write(&p, bytes).map_err(|e| format!("write {}: {e}", p.display()))?;
            Ok(p)
        };
        let valid_rdrt = w("valid.rdrt", &fixed_bytes)?;
        let drm_rdrt = w("drm.rdrt", &build_error_doc(true))?;
        let invalid_rdrt = w("invalid.rdrt", &build_error_doc(false))?;
        let reflow_rdrt = w("reflow.rdrt", &reflow.bytes)?;
        let pdf_plain_pdf = w("plain.pdf", &pdf_bytes)?;
        let pdf_plain_rdrt = w("plain.rdrt", &pdf_bytes)?;
        let pdf_preamble_rdrt = w("preamble.rdrt", &preamble_bytes)?;
        let plugin_restore = if bug == Bug::ReadonlyEditAllowed {
            FormatRegistry::global().register(Box::new(EditableTestPlugin));
            true
        } else {
            false
        };
        Ok(Self {
            dir,
            spec,
            bug,
            valid_rdrt,
            drm_rdrt,
            invalid_rdrt,
            reflow_rdrt,
            pdf_plain_pdf,
            pdf_plain_rdrt,
            pdf_preamble_rdrt,
            fixed_bytes,
            preamble_bytes,
            truncated_bytes,
            garbage_bytes,
            zip_bytes,
            reflow,
            plugin_restore,
        })
    }

    fn apply(&mut self, action: Action) -> Result<(), String> {
        restore_formats();
        match action {
            Action::OpenCore => self.open_core(),
            Action::TextSearchExport => self.text_search_export(),
            Action::Reflow => self.reflow_action(),
            Action::ConvertRoundTrip => self.convert_round_trip(),
            Action::RenderTheme { theme, scale } => self.render_theme(theme, scale),
            Action::GpuParity { theme } => self.gpu_parity(theme),
            Action::DesktopReadonly => self.desktop_readonly(),
            Action::DesktopErrors => self.desktop_errors(),
            Action::MobileReadonly => self.mobile_readonly(),
            Action::FfiAbi => self.ffi_abi(),
        }
    }

    fn cleanup(&mut self) {
        if self.plugin_restore {
            FormatRegistry::global().register(Box::new(TestFormatPlugin::new()));
            self.plugin_restore = false;
        }
        restore_formats();
    }

    fn open_doc(&self) -> Result<Document, String> {
        open_bytes_host(self.fixed_bytes.clone(), Some("valid.rdrt"), self.bug)
            .map_err(|e| format!("open valid .rdrt: {e}"))
    }

    fn open_core(&self) -> Result<(), String> {
        let doc = self.open_doc()?;
        if doc.format() != FORMAT_ID {
            return Err(format!("format {:?} != {FORMAT_ID:?}", doc.format()));
        }
        if doc.is_pdf() {
            return Err("test document reported as PDF".into());
        }
        if doc.is_editable() {
            return Err("read-only test document reported editable".into());
        }
        let caps = doc.capabilities();
        if !caps.can_convert_to_pdf() {
            return Err("test document does not advertise convert_to_pdf".into());
        }
        if !caps.is_read_only() {
            return Err("test document is not read-only".into());
        }
        if !caps.contains(FormatCapabilities::FIXED_PAGE)
            || !caps.contains(FormatCapabilities::TEXT)
            || !caps.contains(FormatCapabilities::OUTLINE)
            || !caps.contains(FormatCapabilities::LINKS)
            || !caps.contains(FormatCapabilities::ATTACHMENTS)
        {
            return Err(format!("missing expected capabilities in {caps:?}"));
        }
        if caps.contains(FormatCapabilities::REFLOWABLE) {
            return Err("fixed test document claims reflowable".into());
        }
        if doc.text_source() != TextSource::Document {
            return Err(format!("text_source {:?} != Document", doc.text_source()));
        }
        if doc.page_count() != self.spec.count() {
            return Err(format!("page count {} != {}", doc.page_count(), self.spec.count()));
        }
        for (p, &(ew, eh)) in self.spec.page_sizes.iter().enumerate() {
            let s = doc.page_size(p).map_err(|e| e.to_string())?;
            if (s.w - ew).abs() > 0.001 || (s.h - eh).abs() > 0.001 {
                return Err(format!("page {p} size {}x{} != {ew}x{eh}", s.w, s.h));
            }
        }
        let info = doc.info();
        if info.title.as_deref() != Some(self.spec.title.as_str())
            || info.author.as_deref() != Some(self.spec.author.as_str())
            || info.subject.as_deref() != Some(self.spec.subject.as_str())
        {
            return Err(format!("metadata mismatch: {info:?}"));
        }
        if doc.format_version().as_deref() != Some(self.spec.version.as_str()) {
            return Err(format!("format_version {:?} != {:?}", doc.format_version(), self.spec.version));
        }
        outline_matches(&doc.outline(), &self.spec.outline(), Some(0.001))?;
        let links = doc.links(0);
        if links.len() < 2 {
            return Err(format!("page 0 links {} < 2", links.len()));
        }
        let target_page = if self.spec.count() > 1 { 1 } else { 0 };
        let mut saw_page = false;
        let mut saw_uri = false;
        for l in &links {
            match &l.target {
                LinkTarget::Page { page, top } => {
                    if *page == target_page {
                        if let Some(t) = top {
                            if (*t - 15.5).abs() > 0.01 {
                                return Err(format!("internal link top {t} != 15.5"));
                            }
                        } else {
                            return Err("internal link lost its top".into());
                        }
                        saw_page = true;
                    }
                }
                LinkTarget::Uri(u) if *u == self.spec.uri => saw_uri = true,
                _ => {}
            }
        }
        if !saw_page || !saw_uri {
            return Err(format!("links not preserved: {links:?}"));
        }
        let note = doc.note_preview(0, 0).ok_or("missing note preview")?;
        if note.text != self.spec.note_text {
            return Err(format!("note {:?} != {:?}", note.text, self.spec.note_text));
        }
        if doc.note_preview(1, 0).is_some() {
            return Err("unexpected note preview on page 1".into());
        }
        let metas = doc.attachments_meta();
        if metas.len() != 1 || metas[0].name != "notes.txt" || metas[0].mime_type.as_deref() != Some("text/plain") || metas[0].size != self.spec.attach_payload.len() as u64 {
            return Err(format!("attachment metadata mismatch: {metas:?}"));
        }
        let payload = doc.read_attachment(0, 1024).map_err(|e| e.to_string())?;
        if payload != self.spec.attach_payload {
            return Err("attachment payload mismatch".into());
        }
        if self.spec.attach_payload.len() > 0 {
            match doc.read_attachment(0, self.spec.attach_payload.len() - 1) {
                Err(e) if e.kind == ErrorKind::Limit => {}
                Err(e) => return Err(format!("attachment cap error kind {:?}", e.kind)),
                Ok(_) => return Err("attachment read ignored max_bytes cap".into()),
            }
        }
        match doc.read_attachment(9, 1024) {
            Err(e) if e.kind == ErrorKind::InvalidArgument => {}
            other => return Err(format!("out-of-range attachment result {:?}", other.map(|_| ()))),
        }

        // PDF fast path, including preamble (within the 1024-byte sniff window) and non-.pdf extension.
        if !self.preamble_bytes.get(1018..).is_some_and(|rest| rest.starts_with(b"%PDF-")) {
            return Err("preamble fixture does not place %PDF- at offset 1018".into());
        }
        let cases: [(Option<&Path>, Option<&str>, Option<Vec<u8>>); 5] = [
            (Some(&self.pdf_plain_pdf), None, None),
            (Some(&self.pdf_plain_rdrt), None, None),
            (Some(&self.pdf_preamble_rdrt), None, None),
            (None, Some("preamble.rdrt"), Some(self.preamble_bytes.clone())),
            (None, Some("preamble.pdf"), Some(self.preamble_bytes.clone())),
        ];
        for (path, name, bytes) in cases {
            let pdf = match (path, bytes) {
                (Some(p), _) => open_path_host(p, self.bug),
                (None, Some(b)) => open_bytes_host(b, name, self.bug),
                _ => unreachable!(),
            }
            .map_err(|e| format!("PDF fast-path open failed: {e}"))?;
            if pdf.format() != FormatId::Pdf || !pdf.is_pdf() {
                return Err("valid PDF did not open through PDF backend".into());
            }
            if !pdf.is_editable() {
                return Err("valid PDF is not editable".into());
            }
            if pdf.capabilities() != FormatCapabilities::PDF_DEFAULT {
                return Err(format!("PDF capabilities {:?} != PDF_DEFAULT", pdf.capabilities()));
            }
            if pdf.text_source() != TextSource::Pdf {
                return Err(format!("PDF text_source {:?} != Pdf", pdf.text_source()));
            }
            if pdf.page_count() != 2 {
                return Err(format!("PDF page count {} != 2", pdf.page_count()));
            }
            if pdf.capabilities().can_convert_to_pdf() {
                return Err("PDF unexpectedly advertises convert_to_pdf".into());
            }
        }

        // Garbage, ZIP header and truncated PDF must stay PDF-intake errors.
        let bad_cases: [(&str, Vec<u8>); 3] = [
            ("garbage.bin", self.garbage_bytes.clone()),
            ("archive.zip", self.zip_bytes.clone()),
            ("trunc.pdf", self.truncated_bytes.clone()),
        ];
        for (name, bytes) in bad_cases {
            match open_bytes_host(bytes, Some(name), self.bug) {
                Ok(_) => return Err(format!("{name} unexpectedly opened")),
                Err(e) => {
                    if !matches!(e.kind, ErrorKind::InvalidPdf | ErrorKind::Truncated) {
                        return Err(format!("{name} error kind {:?} is not PDF intake", e.kind));
                    }
                    if matches!(e.kind, ErrorKind::InvalidDocument | ErrorKind::FormatDisabled | ErrorKind::DrmProtected) {
                        return Err(format!("{name} got prohibited error kind {:?}", e.kind));
                    }
                }
            }
        }
        match open_bytes_host(build_error_doc(false), Some("invalid.rdrt"), self.bug) {
            Err(e) if e.kind == ErrorKind::InvalidDocument => {
                if reader_core::parse_format_error_code(&e.message) != Some(SETTINGS_ID) {
                    return Err(format!("invalid document error lacks format code: {}", e.message));
                }
            }
            other => return Err(format!("invalid document result {:?}", other.map(|_| ()))),
        }
        match open_bytes_host(build_error_doc(true), Some("drm.rdrt"), self.bug) {
            Err(e) if e.kind == ErrorKind::DrmProtected => {
                if e.message.contains("password-protected") {
                    return Err("DRM error looks like an encrypted PDF password prompt".into());
                }
            }
            other => return Err(format!("drm document result {:?}", other.map(|_| ()))),
        }

        // Disabled format in core, restored by the guard even on an early return or panic.
        let disabled = {
            let _guard = FormatRestoreGuard::disabled(self.bug);
            open_bytes_host(self.fixed_bytes.clone(), Some("disabled.rdrt"), self.bug)
        };
        match disabled {
            Err(e) if e.kind == ErrorKind::FormatDisabled => {
                if reader_core::parse_format_error_code(&e.message) != Some(SETTINGS_ID) {
                    return Err(format!("format disabled error lacks format code: {}", e.message));
                }
            }
            other => return Err(format!("disabled format result {:?}", other.map(|_| ()))),
        }
        if !FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("formats not restored after disabled check".into());
        }
        Ok(())
    }

    fn text_search_export(&self) -> Result<(), String> {
        let doc = self.open_doc()?;
        let cancel = CancelToken::new();
        for p in 0..self.spec.count() {
            let tp = doc.text_page(p).map_err(|e| e.to_string())?;
            if tp.source != TextSource::Document {
                return Err(format!("page {p} text source {:?} != Document", tp.source));
            }
            let expected = &self.spec.page_words[p];
            let page_text = tp.text();
            let tokens: Vec<&str> = page_text.split_whitespace().collect();
            if tokens.len() != expected.len() || tokens.iter().zip(expected).any(|(a, b)| *a != b.as_str()) {
                return Err(format!("page {p} text {tokens:?} != {expected:?}"));
            }
            if tp.words.len() != expected.len() {
                return Err(format!("page {p} word count {} != {}", tp.words.len(), expected.len()));
            }
            for (i, w) in tp.words.iter().enumerate() {
                let got = tp.text_range(w.chars.clone());
                if got != expected[i] {
                    return Err(format!("page {p} word {i} {got:?} != {:?}", expected[i]));
                }
            }
            let query = &expected[0];
            let mut found_pages = Vec::new();
            let mut saw_rect = false;
            doc.search(query, SearchOptions::default(), 0..self.spec.count(), &cancel, |pg, hits| {
                for h in &hits {
                    if h.rects.is_empty() {
                        continue;
                    }
                    saw_rect = true;
                    for r in &h.rects {
                        let (sw, sh) = (tp.size.w + 1.0, tp.size.h + 1.0);
                        if r.x0 < -0.5 || r.y0 < -0.5 || r.x1 > sw || r.y1 > sh || r.x1 <= r.x0 || r.y1 <= r.y0 {
                            return true;
                        }
                    }
                }
                if !hits.is_empty() {
                    found_pages.push(pg);
                }
                true
            })
            .map_err(|e| e.to_string())?;
            if found_pages != vec![p] || !saw_rect {
                return Err(format!("page {p} search for {query:?} hit pages {found_pages:?}, rects {saw_rect}"));
            }
            let word = &tp.words[0];
            let sel = Selection::start(&tp, word.chars.start, Granularity::Word);
            let text = doc.selection_text(&sel).map_err(|e| e.to_string())?;
            if text != expected[0] {
                return Err(format!("page {p} word selection {text:?} != {:?}", expected[0]));
            }
            let mut range = Selection::start(&tp, word.chars.start, Granularity::Char);
            range.extend(&tp, tp.words[1].chars.end);
            let range_text = doc.selection_text(&range).map_err(|e| e.to_string())?;
            let want_range = format!("{} {}", expected[0], expected[1]);
            if range_text != want_range {
                return Err(format!("page {p} range selection {range_text:?} != {want_range:?}"));
            }
        }
        let pages: Vec<usize> = (0..self.spec.count()).collect();
        for fmt in [ExportFormat::Markdown, ExportFormat::Text] {
            let opts = ExportOptions { format: fmt, text_mode: TextMode::Paragraphs, ..Default::default() };
            let mut out = Vec::new();
            let report = reader_export::export(&doc, &pages, &opts, None, &cancel, &mut out).map_err(|e| e.to_string())?;
            if !report.ocr_pages.is_empty() {
                return Err(format!("{fmt:?} export counted document text as OCR: {:?}", report.ocr_pages));
            }
            if !report.failed_pages.is_empty() || report.pages.len() != pages.len() {
                return Err(format!("{fmt:?} export report unexpected: pages {:?}, failed {:?}", report.pages, report.failed_pages));
            }
            let text = String::from_utf8(out).map_err(|e| e.to_string())?;
            for words in &self.spec.page_words {
                for w in words {
                    if !text.contains(w.as_str()) {
                        return Err(format!("{fmt:?} export missing word {w:?}"));
                    }
                }
            }
        }
        Ok(())
    }

    fn reflow_action(&self) -> Result<(), String> {
        let doc = open_path_host(&self.reflow_rdrt, self.bug).map_err(|e| e.to_string())?;
        if doc.format() != FORMAT_ID || !doc.capabilities().is_reflowable() {
            return Err(format!("reflow fixture format/caps wrong: {:?} {:?}", doc.format(), doc.capabilities()));
        }
        let cancel = CancelToken::new();
        let k = (self.spec.seed as usize) % self.reflow.blocks.len();
        let (block_text, block_y) = &self.reflow.blocks[k];
        let anchor = doc.anchor_at(0, Some(*block_y + 0.5));
        match anchor {
            DocLocation::Flow { block, .. } if block as usize == k => {}
            _ => return Err(format!("anchor for block {k} was {anchor:?}")),
        }
        if doc.locate(&anchor).is_none() {
            return Err("original document cannot locate its own anchor".into());
        }
        let expected_tokens: usize = self.reflow.blocks.iter().map(|(t, _)| t.split_whitespace().count()).sum();
        let original_tokens: usize = (0..doc.page_count()).map(|p| doc.text_page(p).map(|tp| tp.text().split_whitespace().count()).unwrap_or(0)).sum();
        if original_tokens != expected_tokens {
            return Err(format!("original tokens {original_tokens} != {expected_tokens}"));
        }
        let small = ReflowOptions {
            page_width_pt: self.spec.reflow_width,
            page_height_pt: self.spec.reflow_height,
            font_size_pt: self.spec.reflow_font,
            line_height: 1.35,
            margin_horizontal_pt: 22.0,
            margin_vertical_pt: 22.0,
            ..ReflowOptions::default()
        };
        let large = ReflowOptions {
            page_width_pt: self.spec.reflow_width_large,
            page_height_pt: self.spec.reflow_height,
            font_size_pt: self.spec.reflow_font_large,
            line_height: 1.35,
            margin_horizontal_pt: 22.0,
            margin_vertical_pt: 22.0,
            ..ReflowOptions::default()
        };
        for (label, opts) in [("small", small), ("large", large)] {
            let new_doc = doc.reflow(&opts, &cancel).map_err(|e| format!("{label} reflow: {e}"))?;
            if new_doc.id() == doc.id() {
                return Err(format!("{label} reflow reused document id"));
            }
            if new_doc.reflow_options() != Some(&opts) {
                return Err(format!("{label} reflow options not recorded"));
            }
            let s = new_doc.page_size(0).map_err(|e| e.to_string())?;
            if (s.w - opts.page_width_pt).abs() > 0.01 || (s.h - opts.page_height_pt).abs() > 0.01 {
                return Err(format!("{label} reflowed page size {}x{} != {}x{}", s.w, s.h, opts.page_width_pt, opts.page_height_pt));
            }
            let (page, top) = new_doc.locate(&anchor).ok_or(format!("{label} reflow lost anchor {anchor:?}"))?;
            if page >= new_doc.page_count() {
                return Err(format!("{label} anchored page {page} out of range"));
            }
            if !top.is_some_and(|t| t.is_finite() && t >= 0.0) {
                return Err(format!("{label} anchored top {top:?} invalid"));
            }
            let tp = new_doc.text_page(page).map_err(|e| e.to_string())?;
            let page_text = tp.text();
            let page_tokens: Vec<&str> = page_text.split_whitespace().collect();
            for word in block_text.split_whitespace() {
                if !page_tokens.contains(&word) {
                    return Err(format!("{label} anchored page {page} missing block word {word:?}"));
                }
            }
            let total: usize = (0..new_doc.page_count()).map(|p| new_doc.text_page(p).map(|tp| tp.text().split_whitespace().count()).unwrap_or(0)).sum();
            if total != expected_tokens {
                return Err(format!("{label} reflow tokens {total} != {expected_tokens}"));
            }
        }
        Ok(())
    }

    fn render_theme(&self, theme_spec: ThemeSpec, scale_idx: u8) -> Result<(), String> {
        let doc = self.open_doc()?;
        let cancel = CancelToken::new();
        let scale = SCALES[usize::from(scale_idx.min(2))];
        let page = (self.spec.seed as usize / 7) % self.spec.count();
        let theme = theme_spec.theme();
        let (pw, ph) = self.spec.page_sizes[page];
        let l = self.spec.layouts[page];
        let bmp = render_cpu(&doc, page, scale, theme, self.bug, None, &cancel)?;
        let (ew, eh) = RenderRequest::full_pixels(Size::new(pw, ph), scale);
        if (bmp.width, bmp.height) != (ew, eh) {
            return Err(format!("theme {theme_spec:?}: bitmap {}x{} != {ew}x{eh}", bmp.width, bmp.height));
        }
        let paper_pt = (pw * 0.5, ph * 0.93);
        let got = point_at(&bmp.data, bmp.width, bmp.height, paper_pt, scale);
        require_near(got, theme.paper(), 1, &format!("theme {theme_spec:?} paper"))?;
        let rc = rect_center(&l);
        let got = point_at(&bmp.data, bmp.width, bmp.height, rc, scale);
        let want_rect = theme.paint(self.spec.rect_rgba, false, false);
        require_near(got, want_rect, 2, &format!("theme {theme_spec:?} rect"))?;
        if theme == PageTheme::Original && !near(got, self.spec.rect_rgba, 0) {
            return Err(format!("Original rect pixel {got:?} != {:?}", self.spec.rect_rgba));
        }
        let ip = ink_point(&doc, page)?;
        let got = point_at(&bmp.data, bmp.width, bmp.height, ip, scale);
        let ink_in = [self.spec.ink_rgb[0], self.spec.ink_rgb[1], self.spec.ink_rgb[2], 255];
        let want_ink = theme.ink(ink_in, true);
        require_near(got, want_ink, 2, &format!("theme {theme_spec:?} ink"))?;
        if theme != PageTheme::Original {
            let orig_ink = [self.spec.ink_rgb[0], self.spec.ink_rgb[1], self.spec.ink_rgb[2], 255];
            if (0..3).all(|i| (i32::from(want_ink[i]) - i32::from(orig_ink[i])).abs() <= 5) {
                return Err(format!("theme {theme_spec:?} did not change ink {want_ink:?} from {orig_ink:?}"));
            }
        }
        let pp = photo_point(&self.spec, page, 3.0, 3.0);
        let got = point_at(&bmp.data, bmp.width, bmp.height, pp, scale);
        let cell = photo_cell_rgb(&self.spec, 3, 3);
        let want_photo = [cell[0], cell[1], cell[2], 255];
        if theme.keep_images() {
            require_near(got, want_photo, 2, &format!("theme {theme_spec:?} photo preserved"))?;
        } else {
            let diff = (0..3).map(|i| (i32::from(got[i]) - i32::from(want_photo[i])).abs()).max().unwrap_or(0);
            if diff <= 10 {
                return Err(format!("theme {theme_spec:?} failed to invert photo: {got:?} vs {want_photo:?}"));
            }
        }
        // Tiled region replay must match the whole-page render.
        let rx = (bmp.width / 5).min(bmp.width - 1);
        let ry = (bmp.height / 5).min(bmp.height - 1);
        let rw = ((bmp.width * 3) / 5).max(1).min(bmp.width - rx);
        let rh = ((bmp.height * 3) / 5).max(1).min(bmp.height - ry);
        let region = PixelRect::new(rx, ry, rw, rh);
        let tile = render_cpu(&doc, page, scale, theme, self.bug, Some(region), &cancel)?;
        if (tile.width, tile.height) != (rw, rh) {
            return Err(format!("region dims {}x{} != {rw}x{rh}", tile.width, tile.height));
        }
        let mut worst = (0u8, 0u32, 0u32);
        for y in 0..rh {
            for x in 0..rw {
                let a = pixel_at(&bmp.data, bmp.width, bmp.height, i64::from(rx + x), i64::from(ry + y));
                let b = pixel_at(&tile.data, rw, rh, i64::from(x), i64::from(y));
                for ch in 0..4 {
                    let d = a[ch].abs_diff(b[ch]);
                    if d > worst.0 {
                        worst = (d, x, y);
                    }
                }
            }
        }
        if worst.0 > 2 {
            return Err(format!("theme {theme_spec:?}: tiled region differs by {} at ({},{})", worst.0, worst.1, worst.2));
        }
        Ok(())
    }

    fn gpu_parity(&self, theme_spec: ThemeSpec) -> Result<(), String> {
        let Some(gpu) = page_gpu()? else { return Ok(()) };
        let doc = self.open_doc()?;
        let cancel = CancelToken::new();
        let scale = self.spec.scale;
        let theme = theme_spec.theme();
        let page = 0;
        let cpu = render_cpu(&doc, page, scale, theme, self.bug, None, &cancel)?;
        let (data, gw, gh) = {
            let mut guard = gpu.lock().unwrap_or_else(|e| e.into_inner());
            guard.draw(&doc, page, scale, effective_theme(theme, self.bug))?
        };
        if (cpu.width, cpu.height) != (gw, gh) {
            return Err(format!("theme {theme_spec:?}: CPU {}x{} vs GPU {gw}x{gh}", cpu.width, cpu.height));
        }
        let l = self.spec.layouts[page];
        let (pw, ph) = self.spec.page_sizes[page];
        let paper_pt = (pw * 0.5, ph * 0.93);
        let rc = rect_center(&l);
        let ip = ink_point(&doc, page)?;
        let p33 = photo_point(&self.spec, page, 3.0, 3.0);
        let p1212 = photo_point(&self.spec, page, 12.0, 12.0);
        for (name, pt) in [("paper", paper_pt), ("rect", rc), ("ink", ip), ("photo-a", p33), ("photo-b", p1212)] {
            let c = point_at(&cpu.data, cpu.width, cpu.height, pt, scale);
            let g = point_at(&data, gw, gh, pt, scale);
            for ch in 0..4 {
                if c[ch].abs_diff(g[ch]) > 3 {
                    return Err(format!("theme {theme_spec:?} {name}: CPU {c:?} vs GPU {g:?} (channel {ch})"));
                }
            }
        }
        let gpaper = point_at(&data, gw, gh, paper_pt, scale);
        require_near(gpaper, theme.paper(), 3, &format!("theme {theme_spec:?} GPU paper"))?;
        let gink = point_at(&data, gw, gh, ip, scale);
        let want_ink = theme.ink([self.spec.ink_rgb[0], self.spec.ink_rgb[1], self.spec.ink_rgb[2], 255], true);
        require_near(gink, want_ink, 3, &format!("theme {theme_spec:?} GPU ink"))?;
        Ok(())
    }
    fn convert_round_trip(&self) -> Result<(), String> {
        let doc = self.open_doc()?;
        let cancel = CancelToken::new();
        let count = self.spec.count();
        let opts = ConvertOptions { dpi: self.spec.dpi, ..Default::default() };
        let pdf = convert_to_pdf_host(&doc, &opts, &cancel, self.bug)?;
        if !pdf.starts_with(b"%PDF-") {
            return Err("converted bytes lack a PDF header".into());
        }
        let conv = Document::from_bytes(pdf.clone(), None).map_err(|e| format!("reopen converted PDF: {e}"))?;
        if !conv.is_pdf() || !conv.is_editable() {
            return Err("converted document is not an editable PDF".into());
        }
        if conv.capabilities() != FormatCapabilities::PDF_DEFAULT {
            return Err(format!("converted PDF capabilities {:?}", conv.capabilities()));
        }
        if conv.text_source() != TextSource::Pdf {
            return Err(format!("converted PDF text_source {:?}", conv.text_source()));
        }
        if conv.page_count() != count {
            return Err(format!("converted page count {} != {count}", conv.page_count()));
        }
        for (p, &(ew, eh)) in self.spec.page_sizes.iter().enumerate() {
            let s = conv.page_size(p).map_err(|e| e.to_string())?;
            if (f64::from(s.w) - f64::from(ew)).abs() > 0.01 || (f64::from(s.h) - f64::from(eh)).abs() > 0.01 {
                return Err(format!("converted page {p} size {}x{} != {ew}x{eh}", s.w, s.h));
            }
        }
        for p in 0..count {
            let tp = conv.text_page(p).map_err(|e| e.to_string())?;
            if tp.source != TextSource::Pdf {
                return Err(format!("converted page {p} text source {:?}", tp.source));
            }
            let text = tp.text();
            for word in &self.spec.page_words[p] {
                if !text.contains(word.as_str()) {
                    return Err(format!("converted page {p} lost word {word:?} in {text:?}"));
                }
                let mut hit_pages = Vec::new();
                let mut rects_ok = false;
                conv.search(word, SearchOptions::default(), 0..count, &cancel, |pg, hits| {
                    for h in &hits {
                        if !h.rects.is_empty() {
                            rects_ok = true;
                        }
                    }
                    if !hits.is_empty() {
                        hit_pages.push(pg);
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
                if !hit_pages.contains(&p) || !rects_ok {
                    return Err(format!("converted page {p} word {word:?} not searchable: pages {hit_pages:?} rects {rects_ok}"));
                }
            }
        }
        outline_matches(&conv.outline(), &self.spec.outline(), None)?;
        let links = conv.links(0);
        if links.len() < 2 {
            return Err(format!("converted page 0 links {} < 2", links.len()));
        }
        let target_page = if count > 1 { 1 } else { 0 };
        let mut saw_page = false;
        let mut saw_uri = false;
        for l in &links {
            match &l.target {
                LinkTarget::Uri(u) if *u == self.spec.uri => saw_uri = true,
                LinkTarget::Page { page, top } => {
                    if *page == target_page {
                        if let Some(t) = top {
                            if (*t - 15.5).abs() > 1.0 {
                                return Err(format!("converted internal link top {t} != 15.5"));
                            }
                        }
                        saw_page = true;
                    }
                }
                _ => {}
            }
        }
        if !saw_page || !saw_uri {
            return Err(format!("converted links not preserved: {links:?}"));
        }
        let info = conv.info();
        if info.title.as_deref() != Some(self.spec.title.as_str())
            || info.author.as_deref() != Some(self.spec.author.as_str())
            || info.subject.as_deref() != Some(self.spec.subject.as_str())
        {
            return Err(format!("converted metadata mismatch: {info:?}"));
        }

        // Rendered fidelity: paper, coloured rect and the photo cell interior.
        let src_bmp = render_cpu(&doc, 0, 1.0, PageTheme::Original, Bug::None, None, &cancel)?;
        let out_bmp = render_cpu(&conv, 0, 1.0, PageTheme::Original, Bug::None, None, &cancel)?;
        let l = self.spec.layouts[0];
        let (pw, ph) = self.spec.page_sizes[0];
        let paper_pt = (pw * 0.5, ph * 0.93);
        let rc = rect_center(&l);
        let p33 = photo_point(&self.spec, 0, 3.0, 3.0);
        let p1212 = photo_point(&self.spec, 0, 12.0, 12.0);
        for (name, pt) in [("paper", paper_pt), ("rect", rc), ("photo-a", p33), ("photo-b", p1212)] {
            let s = point_at(&src_bmp.data, src_bmp.width, src_bmp.height, pt, 1.0);
            let c = point_at(&out_bmp.data, out_bmp.width, out_bmp.height, pt, 1.0);
            if !near(s, c, 4) {
                return Err(format!("converted fidelity {name}: source {s:?} vs reopened {c:?} at {pt:?}"));
            }
        }

        // Page subset: reversed order, outline remapped, links filtered/remapped.
        let subset: Vec<usize> = if count >= 2 { vec![count - 1, 0] } else { vec![0] };
        let opts_sub = ConvertOptions { pages: Some(subset.clone()), dpi: self.spec.dpi, ..Default::default() };
        let pdf_sub = convert_to_pdf_host(&doc, &opts_sub, &cancel, self.bug)?;
        let conv_sub = Document::from_bytes(pdf_sub, None).map_err(|e| format!("reopen subset PDF: {e}"))?;
        if conv_sub.page_count() != subset.len() {
            return Err(format!("subset page count {} != {}", conv_sub.page_count(), subset.len()));
        }
        let mut map = HashMap::new();
        for (new_idx, &src) in subset.iter().enumerate() {
            map.insert(src, new_idx);
            let s = conv_sub.page_size(new_idx).map_err(|e| e.to_string())?;
            let (ew, eh) = self.spec.page_sizes[src];
            if (f64::from(s.w) - f64::from(ew)).abs() > 0.01 || (f64::from(s.h) - f64::from(eh)).abs() > 0.01 {
                return Err(format!("subset page {new_idx} size {}x{} != {ew}x{eh}", s.w, s.h));
            }
            let tp = conv_sub.text_page(new_idx).map_err(|e| e.to_string())?;
            let text = tp.text();
            for word in &self.spec.page_words[src] {
                if !text.contains(word.as_str()) {
                    return Err(format!("subset page {new_idx} lost word {word:?}"));
                }
                let mut found = false;
                conv_sub.search(word, SearchOptions::default(), 0..subset.len(), &cancel, |pg, hits| {
                    if pg == new_idx && !hits.is_empty() {
                        found = true;
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
                if !found {
                    return Err(format!("subset page {new_idx} word {word:?} not searchable"));
                }
            }
        }
        for (src, words) in self.spec.page_words.iter().enumerate() {
            if map.contains_key(&src) {
                continue;
            }
            for word in words {
                let mut found = false;
                conv_sub.search(word, SearchOptions::default(), 0..subset.len(), &cancel, |_, hits| {
                    if !hits.is_empty() {
                        found = true;
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
                if found {
                    return Err(format!("subset unexpectedly contains excluded word {word:?}"));
                }
            }
        }
        let expected_outline = remap_outline(&self.spec.outline(), &map);
        outline_matches(&conv_sub.outline(), &expected_outline, None)?;
        let src0_new = map[&0];
        let sub_links = conv_sub.links(src0_new);
        let mut saw_uri = false;
        let mut saw_page = false;
        for l in &sub_links {
            match &l.target {
                LinkTarget::Uri(u) if *u == self.spec.uri => saw_uri = true,
                LinkTarget::Page { page, .. } => {
                    let target_src = if count > 1 { 1 } else { 0 };
                    if let Some(&expected_new) = map.get(&target_src) {
                        if *page == expected_new {
                            saw_page = true;
                        }
                    } else {
                        return Err(format!("subset kept link to excluded page {page}"));
                    }
                }
                _ => {}
            }
        }
        let target_src = if count > 1 { 1 } else { 0 };
        if !saw_uri || saw_page != map.contains_key(&target_src) {
            return Err(format!("subset link remap wrong: uri {saw_uri}, page {saw_page}, links {sub_links:?}"));
        }

        // Print via PDF.
        let (ed_print, rep_print) = to_edit_doc(&doc, &ConvertOptions::for_print(None), &cancel).map_err(|e| e.to_string())?;
        if rep_print.pages != count {
            return Err(format!("print conversion pages {} != {count}", rep_print.pages));
        }
        let mut printed = Vec::new();
        let report = print_to(&ed_print, &PrintOptions::all(ed_print.page_count()), &mut printed).map_err(|e| format!("print_to: {e}"))?;
        if report.pages != count {
            return Err(format!("print report pages {} != {count}", report.pages));
        }
        let print_doc = Document::from_bytes(printed, None).map_err(|e| format!("reopen printed PDF: {e}"))?;
        if !print_doc.is_pdf() || print_doc.page_count() != count {
            return Err(format!("printed PDF invalid: pdf {} pages {}", print_doc.is_pdf(), print_doc.page_count()));
        }

        // Edit the converted PDF: open it and rotate page 0.
        let bytes = Arc::new(reader_ops::Bytes::Owned(pdf));
        let mut ed = reader_ops::edit::open(bytes, None, None).map_err(|e| format!("open converted for edit: {e}"))?;
        if ed.page_count() != count {
            return Err(format!("edit document pages {} != {count}", ed.page_count()));
        }
        ed.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).map_err(|e| format!("rotate: {e}"))?;
        let saved = ed.to_bytes(&SaveOptions::default()).map_err(|e| format!("save rotated: {e}"))?;
        let rotated = Document::from_bytes(saved, None).map_err(|e| format!("reopen rotated PDF: {e}"))?;
        if !rotated.is_pdf() || rotated.page_count() != count {
            return Err("rotated PDF did not reopen".into());
        }
        let orig = doc.page_size(0).map_err(|e| e.to_string())?;
        let rot = rotated.page_size(0).map_err(|e| e.to_string())?;
        if (rot.w - orig.h).abs() > 0.05 || (rot.h - orig.w).abs() > 0.05 {
            return Err(format!("rotated page size {}x{} != swapped {}x{}", rot.w, rot.h, orig.h, orig.w));
        }
        Ok(())
    }

    fn desktop_readonly(&self) -> Result<(), String> {
        restore_formats();
        let _guard = FormatRestoreGuard::hold();
        reader_desktop::init_headless_process();
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.update(|s, _| s.open_path(self.pdf_plain_pdf.clone()));
        desktop_settle(&mut rt);
        let pdf_tab_id = {
            let tab = rt.state.tab().ok_or("PDF tab did not open")?;
            let doc = tab.doc.clone().ok_or("PDF tab has no document")?;
            if !doc.is_pdf() {
                return Err("PDF tab did not open as PDF".into());
            }
            if !commands::has_editable_document(&rt.state) {
                return Err("PDF tab is not editable".into());
            }
            if rt.find("tool-highlight").is_none() {
                return Err("PDF edit toolbar not rendered".into());
            }
            tab.id
        };
        rt.update(|s, _| s.open_path(self.valid_rdrt.clone()));
        desktop_settle(&mut rt);
        {
            let tab = rt.state.tab().ok_or("rdrt tab missing")?;
            let doc = tab.doc.clone().ok_or("rdrt tab has no document")?;
            if doc.format() != FORMAT_ID {
                return Err(format!("desktop rdrt format {:?}", doc.format()));
            }
            if doc.is_editable() || commands::has_editable_document(&rt.state) {
                return Err("desktop read-only rdrt reported editable".into());
            }
            if !commands::can_convert_to_pdf(&rt.state) {
                return Err("desktop rdrt cannot convert to PDF".into());
            }
            if desk_edit::has_editor(&rt.state, rt.state.active) {
                return Err("read-only rdrt opened an editor".into());
            }
        }
        for id in ["highlight", "underline", "strike-through", "note", "draw", "edit-text", "text-box", "sign", "stamps"] {
            if rt.find(&format!("tool-{id}")).is_some() {
                return Err(format!("read-only rdrt rendered edit tool {id}"));
            }
        }
        if rt.find("readonly-notice").is_none() || rt.find("readonly-convert").is_none() {
            return Err("readonly notice or convert action missing".into());
        }
        let before = std::fs::read(&self.valid_rdrt).map_err(|e| e.to_string())?;
        for id in ["save", "rotate-left", "highlight", "underline", "strike-through", "delete-pages", "note", "draw", "edit-text", "text-box", "sign", "stamps"] {
            rt.update(|s, tx| {
                if let Some(cmd) = commands::by_id(id) {
                    cmd.run(s, tx);
                }
                if id == "save" {
                    desk_edit::save_command(s, tx);
                }
            });
            desktop_settle(&mut rt);
            if desk_edit::has_editor(&rt.state, rt.state.active) {
                return Err(format!("edit command {id} created an editor on a read-only document"));
            }
            let now = std::fs::read(&self.valid_rdrt).map_err(|e| e.to_string())?;
            if now != before {
                return Err(format!("edit command {id} changed source bytes"));
            }
            if rt.state.tab().and_then(|t| t.doc.as_ref()).is_none_or(|d| d.format() != FORMAT_ID) {
                return Err(format!("edit command {id} lost the document"));
            }
        }
        // Toolbar customizer opens on the read-only tab and closing it keeps every edit tool out
        // of the live toolbar.
        rt.update(|s, _| reader_desktop::tools::customize(s));
        desktop_settle(&mut rt);
        if rt.find("tools-grid").is_none() {
            return Err("toolbar customizer did not open on read-only document".into());
        }
        rt.try_click("tools-done").map_err(|e| format!("close toolbar customizer: {e}"))?;
        desktop_settle(&mut rt);
        if rt.find("tools-grid").is_some() {
            return Err("toolbar customizer stayed open on read-only document".into());
        }
        for id in ["highlight", "underline", "strike-through", "note", "draw", "edit-text", "text-box", "sign", "stamps"] {
            if rt.find(&format!("tool-{id}")).is_some() {
                return Err(format!("toolbar customizer restored edit tool {id} on read-only document"));
            }
        }
        rt.try_click("readonly-dismiss").map_err(|e| format!("click readonly-dismiss: {e}"))?;
        desktop_settle(&mut rt);
        if rt.find("readonly-notice").is_some() || rt.find("readonly-convert").is_some() {
            return Err("readonly notice stayed after dismiss".into());
        }
        let pdf_idx = find_tab_by_id(&rt.state, pdf_tab_id).ok_or("PDF tab vanished")?;
        rt.update(|s, _| s.activate(pdf_idx));
        desktop_settle(&mut rt);
        if !commands::has_editable_document(&rt.state) {
            return Err("switching back to PDF tab is not editable".into());
        }
        if rt.find("tool-highlight").is_none() {
            return Err("switching back to PDF tab lost edit toolbar".into());
        }
        let rdrt_idx = find_tab_by_path(&rt.state, &self.valid_rdrt).ok_or("rdrt tab vanished")?;
        rt.update(|s, _| s.activate(rdrt_idx));
        desktop_settle(&mut rt);
        if commands::has_editable_document(&rt.state) {
            return Err("rdrt tab editable after switching back".into());
        }
        // Settings -> Plugins: format switch rendered, toggles registry and persists.
        rt.update(|s, tx| settings::open_at(s, "plugins", tx));
        desktop_settle(&mut rt);
        if rt.find("settings-screen").is_none() {
            return Err("settings screen not rendered".into());
        }
        if rt.find("format-toggle-test-doc").is_none() {
            return Err("format-toggle-test-doc switch not rendered".into());
        }
        rt.try_click("format-toggle-test-doc").map_err(|e| format!("toggle format off: {e}"))?;
        desktop_settle(&mut rt);
        if FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("format switch did not disable test-doc".into());
        }
        let cfg_path = config::path().ok_or("no settings.toml path")?;
        let text = std::fs::read_to_string(&cfg_path).map_err(|e| format!("read settings.toml: {e}"))?;
        if !text.contains("test-doc") {
            return Err(format!("settings.toml did not record test-doc: {text}"));
        }
        FormatRegistry::global().reset_enabled();
        config::import(&text).map_err(|e| format!("reimport settings: {e}"))?;
        if FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("settings.toml did not persist disabled test-doc".into());
        }
        rt.invalidate();
        rt.frame(FRAME);
        rt.try_click("format-toggle-test-doc").map_err(|e| format!("toggle format on: {e}"))?;
        desktop_settle(&mut rt);
        if !FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("format switch did not re-enable test-doc".into());
        }
        let text2 = std::fs::read_to_string(&cfg_path).map_err(|e| format!("read settings.toml again: {e}"))?;
        FormatRegistry::global().reset_enabled();
        config::import(&text2).map_err(|e| format!("reimport settings again: {e}"))?;
        if !FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("settings.toml did not persist enabled test-doc".into());
        }
        rt.update(|s, _| settings::close(s));
        desktop_settle(&mut rt);
        let rdrt_idx = find_tab_by_path(&rt.state, &self.valid_rdrt).ok_or("rdrt tab vanished after settings")?;
        rt.update(|s, _| s.activate(rdrt_idx));
        desktop_settle(&mut rt);
        // Convert to PDF from the read-only tab through the real desktop export path.
        let out_path = self.dir.join(format!("desktop-converted-{}.pdf", self.spec.seed));
        let mut result: Option<Result<PathBuf, String>> = None;
        rt.update(|s, _tx| {
            result = Some(desk_export::convert_to_pdf_to_path(s, out_path.clone()));
        });
        desktop_settle(&mut rt);
        let returned = result.ok_or("convert_to_pdf_to_path did not run")?.map_err(|e| format!("convert_to_pdf_to_path: {e}"))?;
        if !same_path(&returned, &out_path) {
            return Err(format!("convert returned {} not {}", returned.display(), out_path.display()));
        }
        let conv_bytes = std::fs::read(&out_path).map_err(|e| format!("read converted output: {e}"))?;
        let conv_doc = Document::from_bytes(conv_bytes, None).map_err(|e| format!("open converted output: {e}"))?;
        if !conv_doc.is_pdf() || conv_doc.page_count() != self.spec.count() {
            return Err("desktop converted output is not a valid PDF with matching pages".into());
        }
        if rt.state.tab().and_then(|t| t.doc.as_ref()).is_none_or(|d| !d.is_pdf()) || !commands::has_editable_document(&rt.state) {
            return Err("converted PDF tab is not an editable PDF".into());
        }
        if rt.find("tool-highlight").is_none() {
            return Err("converted PDF tab missing edit toolbar".into());
        }
        let rdrt_idx = find_tab_by_path(&rt.state, &self.valid_rdrt).ok_or("rdrt tab vanished after export")?;
        rt.update(|s, _| s.activate(rdrt_idx));
        desktop_settle(&mut rt);
        if commands::has_editable_document(&rt.state) || rt.find("tool-highlight").is_some() {
            return Err("read-only tab editable after switching back from converted PDF".into());
        }
        let after = std::fs::read(&self.valid_rdrt).map_err(|e| e.to_string())?;
        if after != before {
            return Err("source bytes changed during desktop read-only workflow".into());
        }
        restore_formats();
        Ok(())
    }

    fn desktop_errors(&self) -> Result<(), String> {
        restore_formats();
        reader_desktop::init_headless_process();
        let app = reader_desktop::build_headless_app(WINDOW);
        let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
        rt.frame(FRAME);
        rt.update(|s, _| s.open_path(self.drm_rdrt.clone()));
        desktop_settle(&mut rt);
        {
            let tab = rt.state.tab().ok_or("drm tab missing")?;
            if tab.failure != Some(OpenFailure::Drm) {
                return Err(format!("drm failure {:?} != Drm", tab.failure));
            }
            if tab.error.as_deref().is_some_and(|e| e.contains("password-protected")) {
                return Err("drm error contains password-protected".into());
            }
        }
        if rt.find("open-password-dialog").is_some() {
            return Err("drm document showed a password prompt".into());
        }
        if rt.find("failed-enable-format").is_some() {
            return Err("drm failure offered format enable".into());
        }
        rt.update(|s, _| s.open_path(self.invalid_rdrt.clone()));
        desktop_settle(&mut rt);
        {
            let tab = rt.state.tab().ok_or("invalid format tab missing")?;
            if tab.failure != Some(OpenFailure::DamagedFormat(Some(FORMAT_ID))) {
                return Err(format!("invalid format failure {:?} != DamagedFormat(test-doc)", tab.failure));
            }
        }
        if rt.find("failed-enable-format").is_some() {
            return Err("damaged format failure offered format enable".into());
        }
        // Disabled format: keep it disabled across the click on failed-enable-format so the
        // button (not the guard's Drop) has to re-enable the format and open the tab.
        let guard = FormatRestoreGuard::disabled(self.bug);
        rt.update(|s, _| s.open_path(self.valid_rdrt.clone()));
        desktop_settle(&mut rt);
        let failure = rt.state.tab().and_then(|t| t.failure);
        if failure != Some(OpenFailure::FormatDisabled(Some(FORMAT_ID))) {
            return Err(format!("disabled format failure {:?} != FormatDisabled(test-doc)", failure));
        }
        if rt.find("failed-enable-format").is_none() {
            return Err("failed-enable-format button not rendered".into());
        }
        if FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("test-doc was enabled before clicking failed-enable-format".into());
        }
        if config::switch("formats.test-doc") != Some(false) {
            return Err(format!(
                "settings.toml format switch {:?} != Some(false) before enable click",
                config::switch("formats.test-doc")
            ));
        }
        rt.try_click("failed-enable-format").map_err(|e| format!("click failed-enable-format: {e}"))?;
        let mut opened = false;
        for _ in 0..60 {
            desktop_settle(&mut rt);
            if rt.state.tab().and_then(|t| t.doc.as_ref()).is_some() {
                opened = true;
                break;
            }
        }
        if !opened {
            return Err("enable button did not open a document".into());
        }
        if !FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("enable button did not re-enable test-doc".into());
        }
        {
            let tab = rt.state.tab().ok_or("enabled tab missing")?;
            if tab.failure.is_some() {
                return Err(format!("enable button left failure {:?}", tab.failure));
            }
            if tab.error.is_some() {
                return Err(format!("enable button left error {:?}", tab.error));
            }
            if tab.doc.is_none() {
                return Err("enable button did not open document".into());
            }
            let doc = tab.doc.clone().ok_or("enable button did not open document")?;
            if doc.format() != FORMAT_ID || doc.page_count() != self.spec.count() {
                return Err("enabled document has wrong format/pages".into());
            }
        }
        if commands::has_editable_document(&rt.state) || rt.find("tool-highlight").is_some() {
            return Err("enabled read-only document became editable".into());
        }
        if config::switch("formats.test-doc") == Some(false) {
            return Err("settings still holds test-doc disabled after enable".into());
        }
        drop(guard);
        Ok(())
    }

    fn mobile_readonly(&self) -> Result<(), String> {
        restore_formats();
        reader_desktop::init_headless_process();
        let mut rt = Runtime::new(MobileView::new(), |s, _| s.view(reader_mobile_view::kit(s.dark)), PHONE, Env::new(false, 1.0));
        rt.frame(FRAME);
        let fixed = self.fixed_bytes.clone();
        rt.state.open_bytes("sample.rdrt", fixed.clone()).map_err(|e| format!("mobile open: {e}"))?;
        mobile_paint(&mut rt);
        if rt.state.is_editable() {
            return Err("mobile read-only rdrt reported editable".into());
        }
        if !rt.state.can_convert_to_pdf() {
            return Err("mobile rdrt cannot convert to PDF".into());
        }
        if rt.find("mobile-canvas").is_none() {
            return Err("mobile canvas not rendered".into());
        }
        if rt.find("mobile-readonly-notice").is_none() {
            return Err("mobile read-only notice missing".into());
        }
        if rt.find("mobile-readonly-convert").is_none() {
            return Err("mobile read-only notice lacks mobile-readonly-convert".into());
        }
        if rt.find("mobile-readonly-dismiss").is_none() {
            return Err("mobile read-only notice lacks mobile-readonly-dismiss".into());
        }
        rt.try_click("mobile-readonly-dismiss").map_err(|e| format!("click mobile-readonly-dismiss: {e}"))?;
        mobile_paint(&mut rt);
        if rt.find("mobile-readonly-notice").is_some()
            || rt.find("mobile-readonly-convert").is_some()
            || rt.find("mobile-readonly-dismiss").is_some()
        {
            return Err("mobile read-only notice stayed after dismiss".into());
        }
        if rt.find("mobile-dock-0").is_none() {
            return Err("mobile dock-0 missing".into());
        }
        for i in 1..=4 {
            if rt.find(&format!("mobile-dock-{i}")).is_some() {
                return Err(format!("read-only mobile dock rendered edit tool mobile-dock-{i}"));
            }
        }
        rt.update(|s, _| s.show(Some(MobileSheet::More)));
        mobile_paint(&mut rt);
        if rt.find("mobile-convert-to-pdf").is_none() {
            return Err("mobile More sheet lacks mobile-convert-to-pdf".into());
        }
        rt.update(|s, _| s.show(None));
        mobile_paint(&mut rt);
        rt.update(|s, _| s.select_tool(MobileTool::Highlight));
        mobile_paint(&mut rt);
        if rt.state.tool().is_some() || rt.find("active-tool").is_some() {
            return Err("mobile select_tool accepted Highlight on read-only document".into());
        }
        match rt.state.save_bytes() {
            Err(e) if !e.trim().is_empty() => {}
            Err(_) => return Err("mobile save_bytes refused with empty message".into()),
            Ok(_) => return Err("mobile save_bytes succeeded on read-only document".into()),
        }
        rt.state.convert_to_pdf().map_err(|e| format!("mobile convert_to_pdf: {e}"))?;
        let mut download = None;
        while let Some(req) = rt.state.take_request() {
            if let MobileRequest::Download(name, bytes) = req {
                download = Some((name, bytes));
            }
        }
        let (name, bytes) = download.ok_or("mobile convert_to_pdf emitted no Download request")?;
        if !name.ends_with(".pdf") {
            return Err(format!("mobile converted download name {name:?} is not .pdf"));
        }
        let conv = Document::from_bytes(bytes, None).map_err(|e| format!("mobile converted PDF invalid: {e}"))?;
        if !conv.is_pdf() || !conv.is_editable() || conv.page_count() != self.spec.count() {
            return Err(format!("mobile converted PDF wrong: pdf {}, editable {}, pages {}", conv.is_pdf(), conv.is_editable(), conv.page_count()));
        }
        match rt.state.open_bytes("drm.rdrt", build_error_doc(true)) {
            Err(msg) if !msg.trim().is_empty() && !msg.contains("drm_protected:") => {}
            Err(msg) => return Err(format!("mobile drm error not localized: {msg:?}")),
            Ok(_) => return Err("mobile drm document unexpectedly opened".into()),
        }
        let disabled = {
            let _guard = FormatRestoreGuard::disabled(self.bug);
            rt.state.open_bytes("disabled.rdrt", fixed.clone())
        };
        match disabled {
            Err(msg) if !msg.trim().is_empty() && !msg.contains("format_disabled:") => {}
            Err(msg) => return Err(format!("mobile disabled error not localized: {msg:?}")),
            Ok(_) => return Err("mobile disabled document unexpectedly opened".into()),
        }
        if !FormatRegistry::global().is_enabled(FORMAT_ID) {
            return Err("formats not restored after mobile disabled check".into());
        }
        Ok(())
    }

    fn ffi_abi(&self) -> Result<(), String> {
        restore_formats();
        let _guard = FormatRestoreGuard::hold();
        let abi = reader::reader_abi_version();
        if abi != 56 || reader::READER_ABI_VERSION != 56 {
            return Err(format!("ABI version {abi}/{} != 56", reader::READER_ABI_VERSION));
        }
        let bit = FormatRegistry::FORMAT_BIT_TEST;
        let registered = reader::reader_registered_formats();
        if registered & bit == 0 {
            return Err(format!("registered formats {registered:#x} lack test-doc bit"));
        }
        let enabled = reader::reader_enabled_formats();
        if enabled & bit == 0 {
            return Err(format!("enabled formats {enabled:#x} lack test-doc bit"));
        }
        reader::reader_set_enabled_formats(0);
        let off = reader::reader_enabled_formats();
        if off & bit != 0 {
            return Err(format!("set_enabled_formats(0) left test-doc enabled: {off:#x}"));
        }
        reader::reader_set_enabled_formats(!0u32);
        if reader::reader_enabled_formats() != !0u32 {
            return Err(format!("enabled formats {} != !0 after restore", reader::reader_enabled_formats()));
        }
        let (d, st) = ffi_open(&self.valid_rdrt)?;
        let res = (|| -> Result<(), String> {
            if st != reader::ReaderStatus::Ok || d.is_null() {
                return Err(format!("ffi open valid rdrt: {st:?}"));
            }
            let format = unsafe { reader::reader_document_format(d) };
            if format != reader::READER_FORMAT_OTHER {
                return Err(format!("ffi format {format} != READER_FORMAT_OTHER"));
            }
            let editable = unsafe { reader::reader_document_is_editable(d) };
            if editable {
                return Err("ffi read-only rdrt reported editable".into());
            }
            let caps = unsafe { reader::reader_document_capabilities(d) };
            if caps & reader::READER_CAP_CONVERT_TO_PDF == 0 {
                return Err(format!("ffi caps {caps:#x} lack convert_to_pdf"));
            }
            if caps & reader::READER_CAP_EDITABLE != 0 {
                return Err(format!("ffi caps {caps:#x} include editable"));
            }
            let mut buf = [0u8; 64];
            let n = unsafe { reader::reader_document_format_name(d, buf.as_mut_ptr(), buf.len()) };
            if n != "Test Document".len() || &buf[..n] != b"Test Document" {
                return Err(format!("ffi format name {:?} != Test Document", String::from_utf8_lossy(&buf[..n.min(buf.len())])));
            }
            let mut edit = std::ptr::null_mut();
            let est = unsafe { reader::reader_edit_begin(d, std::ptr::null(), 0, std::ptr::null(), std::ptr::null(), &mut edit) };
            if !edit.is_null() {
                unsafe { reader::reader_edit_end(edit) };
            }
            if est != reader::ReaderStatus::Unsupported {
                return Err(format!("ffi reader_edit_begin {est:?} != Unsupported"));
            }
            let out_path = self.dir.join(format!("ffi-export-{}.pdf", self.spec.seed));
            let file = std::fs::File::create(&out_path).map_err(|e| format!("create export fd: {e}"))?;
            let mut report = reader::ReaderExportReport::default();
            let fd = file.as_raw_fd();
            let xst = unsafe { reader::reader_export(d, reader::READER_EXPORT_PDF, fd, std::ptr::null(), &mut report) };
            drop(file);
            if xst != reader::ReaderStatus::Ok {
                return Err(format!("ffi reader_export {xst:?}"));
            }
            if report.pages as usize != self.spec.count() {
                return Err(format!("ffi export report pages {} != {}", report.pages, self.spec.count()));
            }
            let bytes = std::fs::read(&out_path).map_err(|e| format!("read ffi export: {e}"))?;
            let exported = Document::from_bytes(bytes, None).map_err(|e| format!("ffi exported PDF invalid: {e}"))?;
            if !exported.is_pdf() || exported.page_count() != self.spec.count() {
                return Err("ffi exported PDF wrong page count".into());
            }
            let (dd, dst) = ffi_open(&self.drm_rdrt)?;
            if !dd.is_null() {
                unsafe { reader::reader_close(dd) };
            }
            if dst != reader::ReaderStatus::DrmProtected {
                return Err(format!("ffi drm status {dst:?} != DrmProtected"));
            }
            let (di, ist) = ffi_open(&self.invalid_rdrt)?;
            if !di.is_null() {
                unsafe { reader::reader_close(di) };
            }
            if ist != reader::ReaderStatus::InvalidDocument {
                return Err(format!("ffi invalid status {ist:?} != InvalidDocument"));
            }
            let orig_mask = reader::reader_enabled_formats();
            reader::reader_set_enabled_formats(orig_mask & !bit);
            let mask_off = reader::reader_enabled_formats();
            if mask_off & bit != 0 {
                return Err(format!("mask off {mask_off:#x} still enables test-doc"));
            }
            if self.bug == Bug::DisabledIgnored {
                reader::reader_set_enabled_formats(!0u32);
            }
            let dis_res = ffi_open(&self.valid_rdrt);
            reader::reader_set_enabled_formats(!0u32);
            let (ddoc, dst) = dis_res?;
            if !ddoc.is_null() {
                unsafe { reader::reader_close(ddoc) };
            }
            if dst != reader::ReaderStatus::FormatDisabled {
                return Err(format!("ffi disabled status {dst:?} != FormatDisabled"));
            }
            if reader::reader_enabled_formats() & bit == 0 {
                return Err("ffi enabled formats not restored".into());
            }
            Ok(())
        })();
        if !d.is_null() {
            unsafe { reader::reader_close(d) };
        }
        restore_formats();
        res
    }
}

fn desktop_settle(rt: &mut Runtime<DesktopApp>) {
    rt.invalidate();
    for _ in 0..3 {
        rt.frame(FRAME);
    }
}

fn mobile_paint(rt: &mut Runtime<MobileView>) {
    rt.invalidate();
    for _ in 0..3 {
        rt.frame(FRAME);
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

fn find_tab_by_id(state: &reader_desktop::app::App, id: u64) -> Option<usize> {
    state.tabs.iter().position(|t| t.id == id)
}

fn find_tab_by_path(state: &reader_desktop::app::App, path: &Path) -> Option<usize> {
    state.tabs.iter().position(|t| same_path(&t.path, path))
}

fn ffi_open(path: &Path) -> Result<(*mut reader::ReaderDocument, reader::ReaderStatus), String> {
    let c = CString::new(path.display().to_string()).map_err(|e| format!("c-string path: {e}"))?;
    let mut d = std::ptr::null_mut();
    let st = unsafe { reader::reader_open_path(c.as_ptr(), std::ptr::null(), 0, &mut d) };
    Ok((d, st))
}

// ---- Tear test and host glue -----------------------------------------------------------------

struct Suite;

impl Test for Suite {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "format-plugin seam and capability gating: read-only test document open/render/text/search/selection/export/reflow, CPU+GPU theme parity, PDF conversion/print/edit round-trip, and desktop/mobile/FFI read-only gating and error flows".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        if *w.state >= MAX_STEPS {
            return Vec::new();
        }
        let mut out = Vec::new();
        out.push(Choice::exact(Action::OpenCore).weight(3));
        out.push(Choice::exact(Action::TextSearchExport).weight(2));
        out.push(Choice::exact(Action::Reflow).weight(2));
        out.push(Choice::exact(Action::ConvertRoundTrip).weight(3));
        out.push(Choice::exact(Action::DesktopReadonly).weight(2));
        out.push(Choice::exact(Action::DesktopErrors).weight(2));
        out.push(Choice::exact(Action::MobileReadonly).weight(2));
        out.push(Choice::exact(Action::FfiAbi).weight(2));
        for theme in theme_specs() {
            for s in 0..3u8 {
                out.push(Choice::exact(Action::RenderTheme { theme, scale: s }).weight(1));
            }
            out.push(Choice::exact(Action::GpuParity { theme }).weight(1));
        }
        out
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

enum Cmd {
    Run(Action, Sender<Result<(), String>>),
    Quit,
}

struct Runner {
    tx: Sender<Cmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Runner {
    fn start(dir: PathBuf, seed: u64, bug: Bug) -> Result<Self, Failure> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let thread = std::thread::Builder::new()
            .name(HOST.into())
            .spawn(move || owner(dir, seed, bug, rx, ready_tx))
            .map_err(|e| Failure::assert("format-readonly/spawn", e.to_string()))?;
        ready_rx.recv().map_err(|e| Failure::assert("format-readonly/start", e.to_string()))??;
        Ok(Self { tx, thread: Some(thread) })
    }

    fn run(&self, action: Action) -> Result<(), String> {
        let (tx, rx) = channel();
        self.tx.send(Cmd::Run(action, tx)).map_err(|_| "worker closed".to_string())?;
        rx.recv().map_err(|_| "worker crashed".to_string())?
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn owner(dir: PathBuf, seed: u64, bug: Bug, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    static ENV_INIT: std::sync::Once = std::sync::Once::new();
    ENV_INIT.call_once(|| {
        let root = std::env::temp_dir().join(format!("reader-tear-format-readonly-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&root);
        // SAFETY: tear runs one trial at a time in this process, and these are set once before
        // any app state reads them. An existing RUNE_DIRS_ROOT or READER_GPU is preserved.
        unsafe {
            if std::env::var_os("RUNE_DIRS_ROOT").is_none_or(|v| v.is_empty()) {
                std::env::set_var("RUNE_DIRS_ROOT", root.join("dirs"));
            }
            if std::env::var_os("READER_GPU").is_none() {
                std::env::set_var("READER_GPU", "0");
            }
        }
    });
    reader_desktop::init_headless_process();
    restore_formats();
    let mut worker = match Worker::new(dir, seed, bug) {
        Ok(w) => w,
        Err(e) => {
            let _ = ready.send(Err(Failure::assert("format-readonly/worker", e)));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        worker.cleanup();
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(action, reply) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.apply(action)))
                    .unwrap_or_else(|p| Err(format!("panic: {}", panic_text(p))));
                let _ = reply.send(result);
            }
            Cmd::Quit => break,
        }
    }
    worker.cleanup();
}

impl Host for Suite {
    type App = Runner;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let bug = Bug::named(ctx.bug.as_deref());
        Runner::start(dir, ctx.seed, bug)
    }

    fn act(&self, app: &mut Runner, action: Action, _ctx: &HostCtx) -> Result<(), Failure> {
        let label = format!("{action:?}");
        app.run(action).map_err(|e| Failure::assert(HOST, format!("{label}: {e}")))
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}