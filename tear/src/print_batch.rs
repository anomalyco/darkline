//! Batch printing into one print-ready PDF and spool job planning: seeded sequences of tabs
//! (valid, encrypted, locked, corrupt, unavailable and in-memory), closed and reordered, run as
//! one batch with and without cancellation; and the shared CUPS/DEVMODE option planner checked
//! against valid and adversarial options.

use crate::common;
use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::{self, EncryptOptions, SaveOptions};
use reader_ops::print::{self, PrintOptions, Sheet};
use reader_ops::print::batch::{BatchItem, BatchOptions, BatchOutcome, BatchSource, prepare_batch};
use reader_ops::print::spool::cups::{self, CupsCaps};
use reader_ops::print::spool::devmode::{
    self, DM_COLOR, DM_COPIES, DM_DEFAULTSOURCE, DM_DUPLEX, DM_ORIENTATION, DM_PAPERLENGTH, DM_PAPERSIZE, DM_PAPERWIDTH, DMCOLOR_COLOR, DMCOLOR_MONOCHROME, DMDUP_HORIZONTAL, DMDUP_SIMPLEX,
    DMDUP_VERTICAL, DMPAPER_USER, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT,
};
use reader_ops::print::spool::{ColorMode, Duplex, PaperInfo, PrinterTarget, SpoolError, SpoolOptions, TrayInfo, resolve_paper, resolve_tray};
use reader_ops::print::Scale as PrintScale;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

const HOST: &str = "print-batch";
/// Planted in the host: batch preparation ignores the caller's cancellation flag while the
/// progress callback still sets it. Proves the cancellation checks can fail.
const BUG: &str = "batch-print-ignores-cancel";
/// Planted in the host: the markups pass drops `/AP`-less markup annotations instead of
/// synthesizing their printable appearances. Proves the rendered-print checks can fail.
const BUG_APLESS_PRINT: &str = "apless-markup-dropped-on-print";
const MAX_TABS: usize = 6;
const PASSWORD: &str = "user";
const SCRATCH: &str = "scratch";
const OUT: &str = "combined.pdf";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TabKind {
    ValidP1,
    ValidP2,
    ValidL1,
    ValidMixed2,
    ValidInMemoryDoc,
    EncryptedDenied,
    EncryptedLowQuality,
    EncryptedLocked,
    Corrupt,
    Unavailable,
    Start,
}

const ALL_KINDS: [TabKind; 11] = [
    TabKind::ValidP1,
    TabKind::ValidP2,
    TabKind::ValidL1,
    TabKind::ValidMixed2,
    TabKind::ValidInMemoryDoc,
    TabKind::EncryptedDenied,
    TabKind::EncryptedLowQuality,
    TabKind::EncryptedLocked,
    TabKind::Corrupt,
    TabKind::Unavailable,
    TabKind::Start,
];

fn tab_title(kind: TabKind, id: u64) -> String {
    let name = match kind {
        TabKind::ValidP1 => "portrait-one",
        TabKind::ValidP2 => "portrait-two",
        TabKind::ValidL1 => "landscape-one",
        TabKind::ValidMixed2 => "mixed-two",
        TabKind::ValidInMemoryDoc => "in-memory",
        TabKind::EncryptedDenied => "denied",
        TabKind::EncryptedLowQuality => "low-quality",
        TabKind::EncryptedLocked => "locked",
        TabKind::Corrupt => "corrupt",
        TabKind::Unavailable => "unavailable",
        TabKind::Start => "start",
    };
    format!("{name} #{id}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabView {
    pub id: u64,
    pub title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum SpoolCase {
    Valid {
        printer: String,
        title: String,
        copies: u16,
        duplex: Option<Duplex>,
        color: Option<ColorMode>,
        paper: Option<String>,
        tray: Option<String>,
        landscape: bool,
        prelaid_out: bool,
        files: Vec<String>,
    },
    BadCopies(u16),
    BadPrinter(String),
    BadTray { tray: String, empty_caps: bool },
    BadPaper(String),
    BadMargins { negative: bool },
    BadScaleZero,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Open(TabKind),
    Close(usize),
    Reorder { from: usize, to: usize },
    RunBatch { cancel_after: Option<usize> },
    PlanSpool(SpoolCase),
    AplessMarkupPrint,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutcomeView {
    Included { id: u64, title: String, pages: usize, bytes: u64, low_quality: bool },
    Failed { id: u64, title: String, reason: String },
    Cancelled { id: u64, title: String },
}

impl From<BatchOutcome> for OutcomeView {
    fn from(o: BatchOutcome) -> Self {
        match o {
            BatchOutcome::Included { id, title, pages, bytes, low_quality } => OutcomeView::Included { id, title, pages, bytes, low_quality },
            BatchOutcome::Failed { id, title, reason } => OutcomeView::Failed { id, title, reason },
            BatchOutcome::Cancelled { id, title } => OutcomeView::Cancelled { id, title },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchReply {
    pub outcomes: Vec<OutcomeView>,
    pub included: usize,
    pub failed: usize,
    pub total_pages: usize,
    pub cancelled: bool,
    pub output_present: bool,
    pub out_exists: bool,
    pub output_pages: Option<Vec<[f64; 2]>>,
    pub output_open_error: Option<String>,
    pub scratch_entries: Vec<String>,
    pub scratch_error: Option<String>,
    pub leftovers_beside: Vec<String>,
    pub progress: Vec<(usize, usize, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevModeView {
    pub set_fields: u32,
    pub clear_fields: u32,
    pub orientation: Option<i16>,
    pub paper_size: Option<i16>,
    pub paper_width_tenths_mm: Option<i16>,
    pub paper_length_tenths_mm: Option<i16>,
    pub copies: i16,
    pub default_source: Option<i16>,
    pub color: Option<i16>,
    pub duplex: Option<i16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpoolReply {
    pub stage: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub lp_args: Vec<Vec<String>>,
    pub job_ids: Vec<Option<String>>,
    pub patch: Option<DevModeView>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkupView {
    pub square: [u8; 3],
    pub ink: [u8; 3],
    pub highlight: [u8; 3],
    pub ap_square: [u8; 3],
    pub hidden: [u8; 3],
    pub freetext_nonwhite: usize,
    pub freetext_dark: usize,
    pub freetext_line1_dark: usize,
    pub freetext_line2_dark: usize,
    pub freetext_line3_dark: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AplessReply {
    pub original: MarkupView,
    pub printed_markups: MarkupView,
    pub printed_no_markups: MarkupView,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Tabs { tabs: Vec<TabView> },
    Batch { batch: BatchReply, tabs_before: Vec<TabView>, tabs_after: Vec<TabView> },
    Spool(SpoolReply),
    Apless(AplessReply),
}

struct HostTab {
    id: u64,
    kind: TabKind,
}

impl HostTab {
    fn view(&self) -> TabView {
        TabView { id: self.id, title: tab_title(self.kind, self.id) }
    }
}

struct ScratchDir(PathBuf);

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Fixtures {
    valid_p1: PathBuf,
    valid_p2: PathBuf,
    valid_l1: PathBuf,
    valid_mixed2: PathBuf,
    in_memory: PathBuf,
    denied: PathBuf,
    low: PathBuf,
    locked: PathBuf,
    corrupt: PathBuf,
}

pub struct App {
    dir: PathBuf,
    fixtures: Fixtures,
    tabs: Vec<HostTab>,
    next_id: u64,
}

impl App {
    fn scratch(&self) -> PathBuf {
        self.dir.join(SCRATCH)
    }
    fn out(&self) -> PathBuf {
        self.dir.join(OUT)
    }
    fn tabs_view(&self) -> Vec<TabView> {
        self.tabs.iter().map(HostTab::view).collect()
    }
    fn fixture(&self, kind: TabKind) -> Option<&PathBuf> {
        match kind {
            TabKind::ValidP1 => Some(&self.fixtures.valid_p1),
            TabKind::ValidP2 => Some(&self.fixtures.valid_p2),
            TabKind::ValidL1 => Some(&self.fixtures.valid_l1),
            TabKind::ValidMixed2 => Some(&self.fixtures.valid_mixed2),
            TabKind::ValidInMemoryDoc => Some(&self.fixtures.in_memory),
            TabKind::EncryptedDenied => Some(&self.fixtures.denied),
            TabKind::EncryptedLowQuality => Some(&self.fixtures.low),
            TabKind::EncryptedLocked => Some(&self.fixtures.locked),
            TabKind::Corrupt => Some(&self.fixtures.corrupt),
            TabKind::Unavailable | TabKind::Start => None,
        }
    }
    fn source(&self, kind: TabKind) -> Result<BatchSource, Failure> {
        match kind {
            TabKind::Start => Err(Failure::assert("start-tab-sent", "")),
            TabKind::ValidInMemoryDoc => {
                let path = self.fixture(kind).ok_or_else(|| Failure::assert("fixture", "in-memory"))?;
                let bytes = std::fs::read(path).map_err(|e| Failure::assert("fixture-read", e.to_string()))?;
                let doc = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("in-memory-open", e.message))?;
                Ok(BatchSource::Doc(doc))
            }
            TabKind::EncryptedDenied | TabKind::EncryptedLowQuality => {
                let path = self.fixture(kind).ok_or_else(|| Failure::assert("fixture", "encrypted"))?;
                Ok(BatchSource::File { path: path.clone(), password: Some(PASSWORD.into()) })
            }
            TabKind::EncryptedLocked | TabKind::Corrupt | TabKind::ValidP1 | TabKind::ValidP2 | TabKind::ValidL1 | TabKind::ValidMixed2 => {
                let path = self.fixture(kind).ok_or_else(|| Failure::assert("fixture", "file"))?;
                Ok(BatchSource::File { path: path.clone(), password: None })
            }
            TabKind::Unavailable => Ok(BatchSource::Unavailable("not open".into())),
        }
    }
}

fn pdf_pages(sizes: &[(u32, u32)]) -> Vec<u8> {
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string()];
    let kids: Vec<String> = (0..sizes.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), sizes.len()));
    let content = sizes.len() + 3;
    for (w, h) in sizes {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {content} 0 R >>"));
    }
    objs.push("<< /Length 0 >>\nstream\n\nendstream".to_string());
    common::pdf(&objs)
}

fn apless_markup_pdf() -> Vec<u8> {
    apless_markup_pdf_variant(true)
}

fn apless_markup_pdf_variant(include_apless: bool) -> Vec<u8> {
    let annots = if include_apless {
        "[4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R]"
    } else {
        "[8 0 R 9 0 R]"
    };
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Annots {annots} >>"),
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [20 200 100 260] /IC [1 0 0] >>".into(),
        "<< /Type /Annot /Subtype /Ink /F 4 /Rect [120 200 200 260] /InkList [[130 230 190 230]] /C [0 0.7 0] /BS << /W 6 >> >>".into(),
        "<< /Type /Annot /Subtype /Highlight /F 4 /Rect [0 0 0 0] /QuadPoints [20 150 140 150 20 120 140 120] /C [1 1 0] >>".into(),
        "<< /Type /Annot /Subtype /FreeText /F 4 /Rect [20 30 180 90] /Contents (LINE1\\r\\nLINE2) /DA (/Helv 14 Tf 0 0 0 rg) /BS << /W 1 >> >>".into(),
        "<< /Type /Annot /Subtype /Square /F 0 /Rect [220 20 280 80] /IC [1 0 1] >>".into(),
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [220 200 260 240] /AP << /N 10 0 R >> >>".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 40 40] /Resources << >> /Length 24 >>\nstream\n0 0 1 rg 0 0 40 40 re f\nendstream".into(),
    ];
    common::pdf(&objs)
}

fn pixel3(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn render_annotations(doc: &Document, annotations: bool) -> Result<Bitmap, Failure> {
    let mut req = RenderRequest::page(0, 1.0);
    req.annotations = annotations;
    doc.render(&req, &CancelToken::new()).map_err(|e| Failure::assert("apless-render", e.message))
}

fn dark_pixel(p: [u8; 3]) -> bool {
    p[0] < 100 && p[1] < 100 && p[2] < 100
}

fn dark_band(b: &Bitmap, y0: u32, y1: u32) -> usize {
    let mut count = 0usize;
    for y in y0..y1 {
        for x in 23..177u32 {
            if dark_pixel(pixel3(b, x, y)) {
                count += 1;
            }
        }
    }
    count
}

fn markup_view(b: &Bitmap) -> Result<MarkupView, Failure> {
    if b.width < 300 || b.height < 300 {
        return Err(Failure::assert("apless-bitmap-size", format!("{}x{}", b.width, b.height)));
    }
    let (mut freetext_nonwhite, mut freetext_dark) = (0usize, 0usize);
    for y in 210..270u32 {
        for x in 20..180u32 {
            let p = pixel3(b, x, y);
            if p != [255, 255, 255] {
                freetext_nonwhite += 1;
            }
            if dark_pixel(p) {
                freetext_dark += 1;
            }
        }
    }
    Ok(MarkupView {
        square: pixel3(b, 60, 70),
        ink: pixel3(b, 160, 70),
        highlight: pixel3(b, 80, 165),
        ap_square: pixel3(b, 240, 80),
        hidden: pixel3(b, 250, 250),
        freetext_nonwhite,
        freetext_dark,
        freetext_line1_dark: dark_band(b, 212, 226),
        freetext_line2_dark: dark_band(b, 227, 242),
        freetext_line3_dark: dark_band(b, 246, 262),
    })
}

fn encrypted_pdf(print: bool, high: bool, user: &str) -> Result<Vec<u8>, Failure> {
    let bytes = pdf_pages(&[(300, 500)]);
    let doc = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("encrypt-open", e.message))?;
    let opts = SaveOptions {
        encrypt: Some(EncryptOptions {
            user_password: user.to_string(),
            owner_password: "owner".to_string(),
            print,
            print_high_quality: high,
            modify: true,
            copy: true,
            annotate: true,
            fill_forms: true,
            accessibility: true,
            assemble: true,
            encrypt_metadata: true,
        }),
        ..Default::default()
    };
    doc.to_bytes(&opts).map(|b| b.to_vec()).map_err(|e| Failure::assert("encrypt-save", e.message))
}

fn write_fixture(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, Failure> {
    let path = dir.join(name);
    std::fs::write(&path, bytes).map_err(|e| Failure::assert("fixture-write", e.to_string()))?;
    Ok(path)
}

fn printer_papers() -> Vec<PaperInfo> {
    vec![
        PaperInfo { name: "A4".into(), id: Some(9), width_pt: None, height_pt: None, is_default: true },
        PaperInfo { name: "Letter".into(), id: Some(1), width_pt: None, height_pt: None, is_default: false },
        PaperInfo { name: "iso_a3_297x420mm".into(), id: None, width_pt: None, height_pt: None, is_default: false },
    ]
}

fn printer_trays() -> Vec<TrayInfo> {
    vec![TrayInfo { name: "Tray1".into(), id: Some(258), is_default: true }, TrayInfo { name: "Upper".into(), id: Some(1), is_default: false }]
}

fn realistic_caps() -> CupsCaps {
    CupsCaps {
        papers: printer_papers(),
        trays: printer_trays(),
        tray_key: Some("InputSlot".into()),
        duplex: Some(true),
        color: Some(true),
        color_model_mono: Some("Gray".into()),
        color_model_color: Some("RGB".into()),
        has_print_color_mode: false,
    }
}

fn reject(stage: &str, e: SpoolError) -> SpoolReply {
    SpoolReply { stage: stage.into(), error_code: Some(e.kind.code().into()), error_message: Some(e.message), lp_args: Vec::new(), job_ids: Vec::new(), patch: None }
}

fn run_spool(case: &SpoolCase) -> SpoolReply {
    let (opts, printer_name, files, prelaid_out, caps) = match case {
        SpoolCase::Valid { printer, title, copies, duplex, color, paper, tray, landscape, prelaid_out, files } => {
            let opts = SpoolOptions {
                printer: PrinterTarget::Named(printer.clone()),
                title: title.clone(),
                copies: *copies,
                duplex: *duplex,
                tray: tray.clone(),
                color: *color,
                paper: paper.clone(),
                landscape: *landscape,
                scale: PrintScale::Shrink,
                auto_rotate: true,
                margins: None,
            };
            (opts, printer.clone(), files.clone(), *prelaid_out, realistic_caps())
        }
        SpoolCase::BadCopies(copies) => {
            (SpoolOptions { printer: PrinterTarget::Named("Office_Printer".into()), copies: *copies, ..Default::default() }, "Office_Printer".into(), vec!["job.pdf".into()], false, realistic_caps())
        }
        SpoolCase::BadPrinter(printer) => {
            (SpoolOptions { printer: PrinterTarget::Named(printer.clone()), ..Default::default() }, printer.clone(), vec!["job.pdf".into()], false, realistic_caps())
        }
        SpoolCase::BadTray { tray, empty_caps } => {
            let caps = if *empty_caps { CupsCaps::default() } else { realistic_caps() };
            (SpoolOptions { printer: PrinterTarget::Named("Office_Printer".into()), tray: Some(tray.clone()), ..Default::default() }, "Office_Printer".into(), vec!["job.pdf".into()], false, caps)
        }
        SpoolCase::BadPaper(paper) => {
            (SpoolOptions { printer: PrinterTarget::Named("Office_Printer".into()), paper: Some(paper.clone()), ..Default::default() }, "Office_Printer".into(), vec!["job.pdf".into()], false, realistic_caps())
        }
        SpoolCase::BadMargins { negative } => {
            let margins = if *negative { [-1.0, 0.0, 0.0, 0.0] } else { [f64::NAN, 0.0, 0.0, 0.0] };
            (SpoolOptions { printer: PrinterTarget::Named("Office_Printer".into()), margins: Some(margins), ..Default::default() }, "Office_Printer".into(), vec!["job.pdf".into()], false, realistic_caps())
        }
        SpoolCase::BadScaleZero => {
            (SpoolOptions { printer: PrinterTarget::Named("Office_Printer".into()), scale: PrintScale::Percent(0.0), ..Default::default() }, "Office_Printer".into(), vec!["job.pdf".into()], false, realistic_caps())
        }
    };
    if let Err(e) = opts.validate() {
        return reject("validate", e);
    }
    let tray = match &opts.tray {
        Some(t) => match resolve_tray(t, &caps.trays) {
            Ok(v) => Some(v),
            Err(e) => return reject("resolve_tray", e),
        },
        None => None,
    };
    let paper = match &opts.paper {
        Some(p) => match resolve_paper(p, &caps.papers) {
            Ok(v) => Some(v),
            Err(e) => return reject("resolve_paper", e),
        },
        None => None,
    };
    let printer_name = match &opts.printer {
        PrinterTarget::Named(n) => n.as_str(),
        PrinterTarget::Default => printer_name.as_str(),
    };
    let mut lp_args = Vec::new();
    let mut job_ids = Vec::new();
    for (i, file) in files.iter().enumerate() {
        let args = match cups::build_lp_args(printer_name, Path::new(file), &opts, paper.as_ref(), tray.as_ref(), &caps, prelaid_out) {
            Ok(a) => a.iter().map(|s| s.to_string_lossy().into_owned()).collect::<Vec<String>>(),
            Err(e) => return reject("build_lp_args", e),
        };
        lp_args.push(args);
        let stdout = format!("request id is {printer_name}-{} (1 file(s))\n", i + 1);
        job_ids.push(cups::parse_lp_job_id(&stdout));
    }
    let patch = match devmode::plan_devmode(&opts, paper.as_ref(), tray.as_ref()) {
        Ok(p) => p,
        Err(e) => return reject("plan_devmode", e),
    };
    SpoolReply {
        stage: "ok".into(),
        error_code: None,
        error_message: None,
        lp_args,
        job_ids,
        patch: Some(DevModeView {
            set_fields: patch.set_fields,
            clear_fields: patch.clear_fields,
            orientation: patch.orientation,
            paper_size: patch.paper_size,
            paper_width_tenths_mm: patch.paper_width_tenths_mm,
            paper_length_tenths_mm: patch.paper_length_tenths_mm,
            copies: patch.copies,
            default_source: patch.default_source,
            color: patch.color,
            duplex: patch.duplex,
        }),
    }
}

pub struct BatchHost;

impl Host for BatchHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Vec<TabView>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let fixtures = Fixtures {
            valid_p1: write_fixture(&dir, "p1.pdf", &pdf_pages(&[(300, 500)]))?,
            valid_p2: write_fixture(&dir, "p2.pdf", &pdf_pages(&[(300, 500), (300, 500)]))?,
            valid_l1: write_fixture(&dir, "l1.pdf", &pdf_pages(&[(500, 300)]))?,
            valid_mixed2: write_fixture(&dir, "mixed2.pdf", &pdf_pages(&[(300, 500), (500, 300)]))?,
            in_memory: write_fixture(&dir, "memory.pdf", &pdf_pages(&[(300, 500)]))?,
            denied: write_fixture(&dir, "denied.pdf", &encrypted_pdf(false, false, PASSWORD)?)?,
            low: write_fixture(&dir, "low.pdf", &encrypted_pdf(true, false, PASSWORD)?)?,
            locked: write_fixture(&dir, "locked.pdf", &encrypted_pdf(true, true, "secret")?)?,
            corrupt: write_fixture(&dir, "corrupt.pdf", b"not a pdf at all")?,
        };
        Ok(App {
            dir,
            fixtures,
            tabs: vec![HostTab { id: 1, kind: TabKind::Start }, HostTab { id: 2, kind: TabKind::ValidP1 }],
            next_id: 3,
        })
    }

    fn act(&self, app: &mut App, action: Action, ctx: &HostCtx) -> Result<Reply, Failure> {
        match action {
            Action::Open(kind) => {
                if app.tabs.len() >= MAX_TABS {
                    return Err(Failure::assert("open-limit", format!("{} tabs", app.tabs.len())));
                }
                let id = app.next_id;
                app.next_id += 1;
                app.tabs.push(HostTab { id, kind });
                Ok(Reply::Tabs { tabs: app.tabs_view() })
            }
            Action::Close(index) => {
                if index >= app.tabs.len() {
                    return Err(Failure::assert("close-index", format!("{index} of {}", app.tabs.len())));
                }
                app.tabs.remove(index);
                Ok(Reply::Tabs { tabs: app.tabs_view() })
            }
            Action::Reorder { from, to } => {
                if from >= app.tabs.len() || to >= app.tabs.len() {
                    return Err(Failure::assert("reorder-index", format!("{from}->{to} of {}", app.tabs.len())));
                }
                let tab = app.tabs.remove(from);
                app.tabs.insert(to, tab);
                Ok(Reply::Tabs { tabs: app.tabs_view() })
            }
            Action::RunBatch { cancel_after } => {
                let planted = ctx.bug.as_deref() == Some(BUG);
                let tabs_before = app.tabs_view();
                let mut items = Vec::new();
                for tab in &app.tabs {
                    if tab.kind == TabKind::Start {
                        continue;
                    }
                    items.push(BatchItem { id: tab.id, title: tab_title(tab.kind, tab.id), source: app.source(tab.kind)? });
                }
                let scratch = app.scratch();
                let out = app.out();
                let _ = std::fs::remove_dir_all(&scratch);
                let _ = std::fs::remove_file(&out);
                let opts = BatchOptions { markups: true, as_image: None, scratch_dir: scratch.clone() };
                let caller_cancel = AtomicBool::new(cancel_after == Some(0));
                let ignored_cancel = AtomicBool::new(false);
                let flag = if planted { &ignored_cancel } else { &caller_cancel };
                let mut progress = Vec::new();
                let result = prepare_batch(items, &opts, &out, flag, |done, total, title| {
                    progress.push((done, total, title.to_string()));
                    if cancel_after == Some(done) {
                        caller_cancel.store(true, Ordering::Relaxed);
                    }
                });
                let result = common::ok("prepare-batch", result)?;
                let out_exists = out.exists();
                let mut output_pages = None;
                let mut output_open_error = None;
                if out_exists {
                    match Document::open(&out) {
                        Ok(doc) => {
                            let n = doc.page_count();
                            let sizes = doc.page_sizes();
                            if sizes.len() != n {
                                output_open_error = Some(format!("page_sizes returned {} for {n} pages", sizes.len()));
                            } else {
                                output_pages = Some(sizes.iter().map(|s| [s.w as f64, s.h as f64]).collect());
                            }
                        }
                        Err(e) => output_open_error = Some(e.message),
                    }
                }
                let (scratch_entries, scratch_error) = match std::fs::read_dir(&scratch) {
                    Ok(rd) => (rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(), None),
                    Err(e) => (Vec::new(), Some(e.to_string())),
                };
                let mut leftovers_beside = Vec::new();
                if let Ok(rd) = std::fs::read_dir(&app.dir) {
                    for entry in rd.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if name.contains(".batch-") {
                            leftovers_beside.push(name);
                        }
                    }
                }
                let tabs_after = app.tabs_view();
                let _ = std::fs::remove_file(&out);
                let _ = std::fs::remove_dir_all(&scratch);
                for name in &leftovers_beside {
                    let _ = std::fs::remove_file(app.dir.join(name));
                }
                let batch = BatchReply {
                    outcomes: result.outcomes.into_iter().map(OutcomeView::from).collect(),
                    included: result.included,
                    failed: result.failed,
                    total_pages: result.total_pages,
                    cancelled: result.cancelled,
                    output_present: result.output.is_some(),
                    out_exists,
                    output_pages,
                    output_open_error,
                    scratch_entries,
                    scratch_error,
                    leftovers_beside,
                    progress,
                };
                Ok(Reply::Batch { batch, tabs_before, tabs_after })
            }
            Action::PlanSpool(case) => Ok(Reply::Spool(run_spool(&case))),
            Action::AplessMarkupPrint => {
                let planted = ctx.bug.as_deref() == Some(BUG_APLESS_PRINT);
                let src_bytes = apless_markup_pdf();
                let scratch_guard = ScratchDir(app.scratch());
                let scratch = &scratch_guard.0;
                let _ = std::fs::remove_dir_all(scratch);
                std::fs::create_dir_all(scratch).map_err(|e| Failure::assert("apless-scratch", e.to_string()))?;
                let src_path = scratch.join("apless-source.pdf");
                let out_markups = scratch.join("apless-markups.pdf");
                let out_no_markups = scratch.join("apless-no-markups.pdf");
                std::fs::write(&src_path, &src_bytes).map_err(|e| Failure::assert("apless-write", e.to_string()))?;
                let doc = edit::open(Arc::new(Bytes::Owned(src_bytes.clone())), None, None).map_err(|e| Failure::assert("apless-open", e.message))?;
                let print_bytes = if planted { apless_markup_pdf_variant(false) } else { src_bytes };
                let print_doc = edit::open(Arc::new(Bytes::Owned(print_bytes)), None, None).map_err(|e| Failure::assert("apless-print-open", e.message))?;
                print::print_document(&print_doc, &PrintOptions::all(1), &out_markups).map_err(|e| Failure::assert("apless-print-markups", e.message))?;
                let no_markups = PrintOptions { markups: false, ..PrintOptions::all(1) };
                print::print_document(&doc, &no_markups, &out_no_markups).map_err(|e| Failure::assert("apless-print-no-markups", e.message))?;
                let source = Document::open(&src_path).map_err(|e| Failure::assert("apless-source-open", e.message))?;
                let printed_markups = Document::open(&out_markups).map_err(|e| Failure::assert("apless-markups-open", e.message))?;
                let printed_no_markups = Document::open(&out_no_markups).map_err(|e| Failure::assert("apless-no-markups-open", e.message))?;
                let reply = AplessReply {
                    original: markup_view(&render_annotations(&source, true)?)?,
                    printed_markups: markup_view(&render_annotations(&printed_markups, false)?)?,
                    printed_no_markups: markup_view(&render_annotations(&printed_no_markups, false)?)?,
                };
                Ok(Reply::Apless(reply))
            }
        }
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Vec<TabView>> {
        Some(app.tabs_view())
    }

    fn close(&self, app: App, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

#[derive(Clone, Serialize)]
pub struct TabModel {
    id: u64,
    kind: TabKind,
}

#[derive(Default, Serialize)]
pub struct State {
    tabs: Vec<TabModel>,
    next_id: u64,
}

fn model_tabs(s: &State) -> Vec<TabView> {
    s.tabs.iter().map(|t| TabView { id: t.id, title: tab_title(t.kind, t.id) }).collect()
}

enum ExpectedOutcome {
    Included { pages: usize, low_quality: bool },
    Failed { exact: Option<&'static str> },
}

fn expected_outcome(kind: TabKind) -> Option<ExpectedOutcome> {
    match kind {
        TabKind::ValidP1 | TabKind::ValidInMemoryDoc => Some(ExpectedOutcome::Included { pages: 1, low_quality: false }),
        TabKind::ValidP2 | TabKind::ValidMixed2 => Some(ExpectedOutcome::Included { pages: 2, low_quality: false }),
        TabKind::ValidL1 => Some(ExpectedOutcome::Included { pages: 1, low_quality: false }),
        TabKind::EncryptedLowQuality => Some(ExpectedOutcome::Included { pages: 1, low_quality: true }),
        TabKind::EncryptedDenied => Some(ExpectedOutcome::Failed { exact: Some("the document doesn't allow printing") }),
        TabKind::EncryptedLocked => Some(ExpectedOutcome::Failed { exact: None }),
        TabKind::Corrupt => Some(ExpectedOutcome::Failed { exact: None }),
        TabKind::Unavailable => Some(ExpectedOutcome::Failed { exact: Some("not open") }),
        TabKind::Start => None,
    }
}

fn expected_sizes(kind: TabKind) -> Vec<[f64; 2]> {
    match kind {
        TabKind::ValidP1 | TabKind::ValidInMemoryDoc | TabKind::EncryptedLowQuality => vec![[300.0, 500.0]],
        TabKind::ValidP2 => vec![[300.0, 500.0], [300.0, 500.0]],
        TabKind::ValidL1 => vec![[500.0, 300.0]],
        TabKind::ValidMixed2 => vec![[300.0, 500.0], [500.0, 300.0]],
        _ => Vec::new(),
    }
}

fn check_apless(a: &AplessReply) -> Result<(), Failure> {
    let orig = &a.original;
    let printed = &a.printed_markups;
    let no_mk = &a.printed_no_markups;
    let is_red = |p: [u8; 3]| p[0] > 200 && p[1] < 40 && p[2] < 40;
    let is_green = |p: [u8; 3]| p[1] > 120 && p[0] < 40;
    let is_yellow = |p: [u8; 3]| p[0] > 200 && p[1] > 200 && p[2] < 40;
    let is_blue = |p: [u8; 3]| p[2] > 200 && p[0] < 40 && p[1] < 40;
    let white = [255u8, 255, 255];

    if !is_red(orig.square) {
        return Err(Failure::assert("apless-original-square", format!("{:?}", orig.square)));
    }
    if !is_blue(orig.ap_square) {
        return Err(Failure::assert("apless-original-ap-square", format!("{:?}", orig.ap_square)));
    }
    if !is_green(orig.ink) {
        return Err(Failure::assert("apless-original-ink", format!("{:?}", orig.ink)));
    }
    if !is_yellow(orig.highlight) {
        return Err(Failure::assert("apless-original-highlight", format!("{:?}", orig.highlight)));
    }
    if orig.freetext_dark == 0 {
        return Err(Failure::assert("apless-original-freetext", format!("{orig:?}")));
    }
    if orig.freetext_line1_dark == 0 || orig.freetext_line2_dark == 0 || orig.freetext_line3_dark != 0 {
        return Err(Failure::assert("apless-original-freetext-crlf", format!("{orig:?}")));
    }

    // The /AP-bearing blue Square prints from its own /AP form stream.
    expect_eq!("apless-ap-square-matches-render", printed.ap_square, orig.ap_square);
    if !is_blue(printed.ap_square) {
        return Err(Failure::assert("apless-ap-square-blue", format!("{:?}", printed.ap_square)));
    }
    expect_eq!("apless-hidden-not-printed", printed.hidden, white);

    // All four /AP-less printable markups print from synthesized appearances.
    expect_eq!("apless-square-matches-render", printed.square, orig.square);
    expect_eq!("apless-ink-matches-render", printed.ink, orig.ink);
    expect_eq!("apless-highlight-matches-render", printed.highlight, orig.highlight);
    if !is_red(printed.square) {
        return Err(Failure::assert("apless-square-red", format!("{:?}", printed.square)));
    }
    if !is_green(printed.ink) {
        return Err(Failure::assert("apless-ink-green", format!("{:?}", printed.ink)));
    }
    if !is_yellow(printed.highlight) {
        return Err(Failure::assert("apless-highlight-yellow", format!("{:?}", printed.highlight)));
    }
    if printed.freetext_dark == 0 || printed.freetext_nonwhite == 0 {
        return Err(Failure::assert("apless-freetext-ink", format!("{printed:?}")));
    }
    if printed.freetext_dark.abs_diff(orig.freetext_dark) > (orig.freetext_dark / 10).max(20) {
        return Err(Failure::assert("apless-freetext-matches-render", format!("{} vs {}", printed.freetext_dark, orig.freetext_dark)));
    }
    if printed.freetext_nonwhite.abs_diff(orig.freetext_nonwhite) > (orig.freetext_nonwhite / 10).max(20) {
        return Err(Failure::assert("apless-freetext-nonwhite-matches-render", format!("{} vs {}", printed.freetext_nonwhite, orig.freetext_nonwhite)));
    }
    if printed.freetext_line1_dark == 0 || printed.freetext_line2_dark == 0 || printed.freetext_line3_dark != 0 {
        return Err(Failure::assert("apless-printed-freetext-crlf", format!("{printed:?}")));
    }

    // markups=false omits every markup, including the /AP-bearing blue Square and the
    // non-print magenta Square, and leaves no FreeText ink in any band.
    expect_eq!("apless-nomk-square-white", no_mk.square, white);
    expect_eq!("apless-nomk-ap-square-white", no_mk.ap_square, white);
    expect_eq!("apless-nomk-ink-white", no_mk.ink, white);
    expect_eq!("apless-nomk-highlight-white", no_mk.highlight, white);
    expect_eq!("apless-nomk-hidden-white", no_mk.hidden, white);
    expect_eq!("apless-nomk-freetext-nonwhite", no_mk.freetext_nonwhite, 0);
    expect_eq!("apless-nomk-freetext-dark", no_mk.freetext_dark, 0);
    expect_eq!("apless-nomk-freetext-line1-dark", no_mk.freetext_line1_dark, 0);
    expect_eq!("apless-nomk-freetext-line2-dark", no_mk.freetext_line2_dark, 0);
    expect_eq!("apless-nomk-freetext-line3-dark", no_mk.freetext_line3_dark, 0);
    Ok(())
}

fn check_batch(state: &State, cancel_after: Option<usize>, batch: &BatchReply, tabs_before: &[TabView], tabs_after: &[TabView]) -> Result<(), Failure> {
    let all = model_tabs(state);
    let non_start: Vec<&TabModel> = state.tabs.iter().filter(|t| t.kind != TabKind::Start).collect();
    let n = non_start.len();
    expect_eq!("tabs-before-order", tabs_before, &all);
    expect_eq!("tabs-after-order", tabs_after, &all);
    expect_eq!("tabs-before-eq-after", tabs_before, tabs_after);
    if let Some(e) = &batch.scratch_error {
        return Err(Failure::assert("scratch-readable", e.clone()));
    }
    expect_eq!("scratch-empty", &batch.scratch_entries, &Vec::<String>::new());
    expect_eq!("no-batch-temp-left-behind", &batch.leftovers_beside, &Vec::<String>::new());

    let cancelled = cancel_after.is_some_and(|k| k == 0 || k <= n);
    let processed = if cancelled { if cancel_after == Some(0) { 0 } else { cancel_after.unwrap() - 1 } } else { n };
    expect_eq!("batch-cancelled-flag", batch.cancelled, cancelled);
    expect_eq!("outcomes-count", batch.outcomes.len(), n);

    let progress_len = if cancelled { if cancel_after == Some(0) { 0 } else { processed + 1 } } else { n };
    let expected_progress: Vec<(usize, usize, String)> = (0..progress_len)
        .map(|i| {
            let t = non_start[i];
            (i + 1, n, tab_title(t.kind, t.id))
        })
        .collect();
    expect_eq!("batch-progress", &batch.progress, &expected_progress);

    let mut expected_included = 0usize;
    let mut expected_failed = 0usize;
    let mut expected_pages = 0usize;
    for (i, t) in non_start.iter().enumerate() {
        let title = tab_title(t.kind, t.id);
        let obs = &batch.outcomes[i];
        if i >= processed {
            if cancelled {
                expect_eq!("outcome-cancelled", obs, &OutcomeView::Cancelled { id: t.id, title: title.clone() });
                continue;
            }
            return Err(Failure::assert("outcome-missing", title));
        }
        match expected_outcome(t.kind).ok_or_else(|| Failure::assert("outcome-start", title.clone()))? {
            ExpectedOutcome::Included { pages, low_quality } => match obs {
                OutcomeView::Included { id, title: ot, pages: op, bytes, low_quality: ol } => {
                    expect_eq!("outcome-id", *id, t.id);
                    expect_eq!("outcome-title", ot, &title);
                    expect_eq!("outcome-pages", *op, pages);
                    expect_eq!("outcome-low-quality", *ol, low_quality);
                    if *bytes == 0 {
                        return Err(Failure::assert("outcome-bytes", title));
                    }
                    expected_included += 1;
                    expected_pages += pages;
                }
                other => return Err(Failure::assert("outcome-kind", format!("{title}: expected Included, got {other:?}"))),
            },
            ExpectedOutcome::Failed { exact } => match obs {
                OutcomeView::Failed { id, title: ot, reason } => {
                    expect_eq!("outcome-id", *id, t.id);
                    expect_eq!("outcome-title", ot, &title);
                    if let Some(r) = exact {
                        expect_eq!("outcome-reason", reason.as_str(), r);
                    } else if reason.trim().is_empty() {
                        return Err(Failure::assert("outcome-reason-empty", title));
                    }
                    expected_failed += 1;
                }
                other => return Err(Failure::assert("outcome-kind", format!("{title}: expected Failed, got {other:?}"))),
            },
        }
    }
    expect_eq!("batch-included", batch.included, expected_included);
    expect_eq!("batch-failed", batch.failed, expected_failed);
    expect_eq!("batch-total-pages", batch.total_pages, expected_pages);

    if cancelled {
        expect_eq!("cancelled-output-none", batch.output_present, false);
        expect_eq!("cancelled-out-absent", batch.out_exists, false);
        expect_eq!("cancelled-output-pages", &batch.output_pages, &None::<Vec<[f64; 2]>>);
        expect_eq!("cancelled-open-error", &batch.output_open_error, &None::<String>);
        return Ok(());
    }
    let expected_sizes_all: Vec<[f64; 2]> = non_start.iter().flat_map(|t| expected_sizes(t.kind)).collect();
    let any_pages = !expected_sizes_all.is_empty();
    expect_eq!("output-present", batch.output_present, any_pages);
    expect_eq!("out-exists", batch.out_exists, any_pages);
    expect_eq!("open-error-none", &batch.output_open_error, &None::<String>);
    if any_pages {
        let pages = batch.output_pages.as_ref().ok_or_else(|| Failure::assert("output-pages", "no pages read"))?;
        if pages.len() != expected_sizes_all.len() {
            return Err(Failure::mismatch("output-page-count", expected_sizes_all.len(), pages.len()));
        }
        for (i, (got, exp)) in pages.iter().zip(&expected_sizes_all).enumerate() {
            if (got[0] - exp[0]).abs() > 0.5 || (got[1] - exp[1]).abs() > 0.5 {
                return Err(Failure::assert("output-page-size", format!("page {i}: got {got:?}, expected {exp:?}")));
            }
        }
    } else {
        expect_eq!("no-output-pages", &batch.output_pages, &None::<Vec<[f64; 2]>>);
    }
    Ok(())
}

fn expected_title(title: &str) -> String {
    let cleaned: String = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() { "Document".to_string() } else { trimmed.to_string() }
}

fn ok_tenths(v: f64, what: &str) -> Result<i16, Failure> {
    devmode::pt_to_tenths_mm(v).map_err(|e| Failure::assert(what, e.message))
}

fn check_spool(case: &SpoolCase, sp: &SpoolReply) -> Result<(), Failure> {
    let SpoolCase::Valid { printer, title, copies, duplex, color, paper, tray, landscape, prelaid_out, files } = case else {
        let expected_stage = match case {
            SpoolCase::BadCopies(_) | SpoolCase::BadPrinter(_) | SpoolCase::BadMargins { .. } | SpoolCase::BadScaleZero => "validate",
            SpoolCase::BadTray { empty_caps, .. } => {
                if *empty_caps {
                    "build_lp_args"
                } else {
                    "resolve_tray"
                }
            }
            SpoolCase::BadPaper(p) => match p.as_str() {
                "A4\nraw" => "validate",
                "A4,raw" | "0x100" | "99999x99999" => "resolve_paper",
                "9999x9999" => "plan_devmode",
                other => return Err(Failure::assert("bad-paper-case", format!("unhandled {other:?}"))),
            },
            SpoolCase::Valid { .. } => unreachable!(),
        };
        expect_eq!("spool-stage", sp.stage.as_str(), expected_stage);
        expect_eq!("spool-error-code", sp.error_code.as_deref(), Some("invalid_option"));
        if sp.error_message.as_deref().is_none_or(|m| m.trim().is_empty()) {
            return Err(Failure::assert("spool-error-message", "missing"));
        }
        return Ok(());
    };

    expect_eq!("spool-stage", sp.stage.as_str(), "ok");
    expect_eq!("spool-no-error-code", &sp.error_code, &None::<String>);
    expect_eq!("spool-no-error-message", &sp.error_message, &None::<String>);
    expect_eq!("lp-args-file-count", sp.lp_args.len(), files.len());
    expect_eq!("job-id-count", sp.job_ids.len(), files.len());

    let (tray_name, tray_id) = match tray.as_deref() {
        None => (None, None),
        Some("Tray1") | Some("tray1") | Some("258") => (Some("Tray1".to_string()), Some(258u32)),
        Some("1") | Some("Upper") | Some("upper") => (Some("Upper".to_string()), Some(1u32)),
        Some(other) => return Err(Failure::assert("valid-tray", other.to_string())),
    };

    let mut paper_present = false;
    let mut expected_media: Option<String> = None;
    let mut expected_paper_size: Option<i16> = None;
    let mut expected_clear = 0u32;
    let mut expected_custom = false;
    let mut expected_custom_wide = false;
    let mut expected_width_tenths: Option<i16> = None;
    let mut expected_length_tenths: Option<i16> = None;
    match paper.as_deref() {
        None => {}
        Some(p) if p.eq_ignore_ascii_case("a4") => {
            paper_present = true;
            expected_media = Some("A4".into());
            expected_paper_size = Some(9);
            expected_clear = DM_PAPERWIDTH | DM_PAPERLENGTH;
        }
        Some(p) if p.eq_ignore_ascii_case("letter") => {
            paper_present = true;
            expected_media = Some("Letter".into());
            expected_paper_size = Some(1);
            expected_clear = DM_PAPERWIDTH | DM_PAPERLENGTH;
        }
        Some("iso_a3_297x420mm") => {
            paper_present = true;
            expected_media = Some("iso_a3_297x420mm".into());
            expected_paper_size = Some(DMPAPER_USER as i16);
            expected_custom = true;
            let (w, h) = Sheet::paper("a3").ok_or_else(|| Failure::assert("a3-size", "unknown"))?;
            expected_width_tenths = Some(ok_tenths(w, "a3-width")?);
            expected_length_tenths = Some(ok_tenths(h, "a3-length")?);
        }
        Some("400x600") => {
            paper_present = true;
            expected_media = Some("Custom.400x600pt".into());
            expected_paper_size = Some(DMPAPER_USER as i16);
            expected_custom = true;
            expected_width_tenths = Some(ok_tenths(400.0, "400x600-width")?);
            expected_length_tenths = Some(ok_tenths(600.0, "400x600-length")?);
        }
        Some("600x400") => {
            paper_present = true;
            expected_media = Some("Custom.600x400pt".into());
            expected_paper_size = Some(DMPAPER_USER as i16);
            expected_custom = true;
            expected_custom_wide = true;
            expected_width_tenths = Some(ok_tenths(400.0, "600x400-width")?);
            expected_length_tenths = Some(ok_tenths(600.0, "600x400-length")?);
        }
        Some(other) => return Err(Failure::assert("valid-paper", other.to_string())),
    }

    let mut option_values: Vec<String> = Vec::new();
    if let Some(d) = duplex {
        option_values.push(format!(
            "sides={}",
            match d {
                Duplex::Simplex => "one-sided",
                Duplex::Long => "two-sided-long-edge",
                Duplex::Short => "two-sided-short-edge",
            }
        ));
    }
    if let Some(c) = color {
        option_values.push(format!(
            "print-color-mode={}",
            match c {
                ColorMode::Color => "color",
                ColorMode::Monochrome => "monochrome",
            }
        ));
        option_values.push(format!(
            "ColorModel={}",
            match c {
                ColorMode::Color => "RGB",
                ColorMode::Monochrome => "Gray",
            }
        ));
    }
    if let Some(media) = &expected_media {
        option_values.push(format!("media={media}"));
    }
    if let Some(name) = &tray_name {
        option_values.push(format!("InputSlot={name}"));
    }
    if !*prelaid_out {
        if *landscape {
            option_values.push("orientation-requested=4".into());
        }
    } else {
        option_values.push("print-scaling=none".into());
    }

    let exp_title = expected_title(title);
    for (i, file) in files.iter().enumerate() {
        let mut expected_args = vec!["-d".to_string(), printer.clone(), "-n".to_string(), copies.to_string(), "-t".to_string(), exp_title.clone()];
        for v in &option_values {
            expected_args.push("-o".into());
            expected_args.push(v.clone());
        }
        expected_args.push("--".into());
        expected_args.push(file.clone());
        expect_eq!("lp-args", &sp.lp_args[i], &expected_args);
        let args = &sp.lp_args[i];
        let len = args.len();
        if len < 2 || args[len - 2] != "--" || args[len - 1] != *file {
            return Err(Failure::assert("lp-dashdash-path", format!("{args:?}")));
        }
        let mut j = 0;
        while j + 1 < len {
            if args[j] == "-o" {
                let v = &args[j + 1];
                if v.is_empty() || v.starts_with('-') || v.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '"' | '\'')) {
                    return Err(Failure::assert("unsafe-lp-option", v.clone()));
                }
                j += 2;
            } else {
                j += 1;
            }
        }
        let exp_id = format!("{printer}-{}", i + 1);
        expect_eq!("job-id", sp.job_ids[i].as_deref(), Some(exp_id.as_str()));
    }

    let patch = sp.patch.as_ref().ok_or_else(|| Failure::assert("devmode-patch", "missing"))?;
    let mut exp_set = DM_COPIES;
    if *landscape || paper_present {
        exp_set |= DM_ORIENTATION;
    }
    if paper_present {
        exp_set |= DM_PAPERSIZE;
        if expected_custom {
            exp_set |= DM_PAPERWIDTH | DM_PAPERLENGTH;
        }
    }
    if tray_name.is_some() {
        exp_set |= DM_DEFAULTSOURCE;
    }
    if duplex.is_some() {
        exp_set |= DM_DUPLEX;
    }
    if color.is_some() {
        exp_set |= DM_COLOR;
    }
    expect_eq!("devmode-set-fields", patch.set_fields, exp_set);
    expect_eq!("devmode-clear-fields", patch.clear_fields, expected_clear);
    expect_eq!("devmode-copies", patch.copies, *copies as i16);
    let exp_duplex = duplex.map(|d| match d {
        Duplex::Simplex => DMDUP_SIMPLEX,
        Duplex::Long => DMDUP_VERTICAL,
        Duplex::Short => DMDUP_HORIZONTAL,
    });
    expect_eq!("devmode-duplex", patch.duplex, exp_duplex);
    let exp_color = color.map(|c| match c {
        ColorMode::Color => DMCOLOR_COLOR,
        ColorMode::Monochrome => DMCOLOR_MONOCHROME,
    });
    expect_eq!("devmode-color", patch.color, exp_color);
    let exp_source = tray_id.map(|id| id as i16);
    expect_eq!("devmode-default-source", patch.default_source, exp_source);
    let exp_orientation = if *landscape || (paper_present && expected_custom && expected_custom_wide) {
        Some(DMORIENT_LANDSCAPE as i16)
    } else if paper_present {
        Some(DMORIENT_PORTRAIT as i16)
    } else {
        None
    };
    expect_eq!("devmode-orientation", patch.orientation, exp_orientation);
    expect_eq!("devmode-paper-size", patch.paper_size, expected_paper_size);
    if expected_custom {
        expect_eq!("devmode-paper-width", patch.paper_width_tenths_mm, expected_width_tenths);
        expect_eq!("devmode-paper-length", patch.paper_length_tenths_mm, expected_length_tenths);
        if let (Some(w), Some(l)) = (patch.paper_width_tenths_mm, patch.paper_length_tenths_mm)
            && (w <= 0 || l < w)
        {
            return Err(Failure::assert("devmode-custom-dims", format!("{w} {l}")));
        }
    } else {
        expect_eq!("devmode-no-paper-width", patch.paper_width_tenths_mm, None::<i16>);
        expect_eq!("devmode-no-paper-length", patch.paper_length_tenths_mm, None::<i16>);
    }
    Ok(())
}

fn valid_cases() -> Vec<SpoolCase> {
    let valid = |printer: &str, title: &str, copies: u16, duplex: Option<Duplex>, color: Option<ColorMode>, paper: Option<&str>, tray: Option<&str>, landscape: bool, prelaid_out: bool, files: &[&str]| {
        SpoolCase::Valid {
            printer: printer.into(),
            title: title.into(),
            copies,
            duplex,
            color,
            paper: paper.map(Into::into),
            tray: tray.map(Into::into),
            landscape,
            prelaid_out,
            files: files.iter().map(|s| s.to_string()).collect(),
        }
    };
    vec![
        valid("Office_Printer", "Plain", 1, None, None, None, None, false, false, &["plain.pdf"]),
        valid("Lab-H_1", "Two\nLines", 2, Some(Duplex::Long), Some(ColorMode::Color), Some("a4"), Some("Tray1"), false, false, &["a.pdf", "b.pdf"]),
        valid(
            "Office_Printer",
            "  ",
            9999,
            Some(Duplex::Simplex),
            Some(ColorMode::Monochrome),
            Some("LETTER"),
            Some("tray1"),
            true,
            false,
            &["-leading-dash.pdf", "file with spaces.pdf", "third.pdf"],
        ),
        valid("Office_Printer", "Wide", 1, Some(Duplex::Short), Some(ColorMode::Color), Some("iso_a3_297x420mm"), Some("258"), true, true, &["-leading-dash.pdf"]),
        valid("Lab-H_1", "Custom\nTall", 2, None, Some(ColorMode::Monochrome), Some("400x600"), Some("1"), false, true, &["file with spaces.pdf", "two.pdf"]),
        valid("Office_Printer", "Custom Wide", 1, Some(Duplex::Long), None, Some("600x400"), None, false, false, &["x.pdf"]),
        valid("Lab-H_1", "", 2, None, None, Some("a4"), Some("Tray1"), true, true, &["-leading-dash.pdf", "file with spaces.pdf"]),
        valid("Office_Printer", "Many", 9999, Some(Duplex::Short), Some(ColorMode::Color), None, Some("1"), false, false, &["many1.pdf", "many2.pdf"]),
    ]
}

fn invalid_cases() -> Vec<SpoolCase> {
    vec![
        SpoolCase::BadCopies(0),
        SpoolCase::BadCopies(10000),
        SpoolCase::BadPrinter(String::new()),
        SpoolCase::BadPrinter("-d".into()),
        SpoolCase::BadPrinter("Bad\nName".into()),
        SpoolCase::BadPrinter("Bad\0Name".into()),
        SpoolCase::BadTray { tray: "Tray1 copies=999".into(), empty_caps: false },
        SpoolCase::BadTray { tray: "Tray1 copies=999".into(), empty_caps: true },
        SpoolCase::BadTray { tray: "Auto;id".into(), empty_caps: false },
        SpoolCase::BadTray { tray: "UnknownTray".into(), empty_caps: false },
        SpoolCase::BadPaper("A4\nraw".into()),
        SpoolCase::BadPaper("A4,raw".into()),
        SpoolCase::BadPaper("0x100".into()),
        SpoolCase::BadPaper("99999x99999".into()),
        SpoolCase::BadPaper("9999x9999".into()),
        SpoolCase::BadMargins { negative: true },
        SpoolCase::BadMargins { negative: false },
        SpoolCase::BadScaleZero,
    ]
}

pub struct PrintBatchTest;

impl Test for PrintBatchTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Batch printing into one print-ready PDF and spool option planning: open, closed and reordered tabs, cancellation, encrypted permissions, and safe CUPS/DEVMODE options".into()),
            max_steps: Some(12),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, BatchHost)
    }

    fn state(&self) -> State {
        State { tabs: vec![TabModel { id: 1, kind: TabKind::Start }, TabModel { id: 2, kind: TabKind::ValidP1 }], next_id: 3 }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        if s.tabs.len() < MAX_TABS {
            for kind in ALL_KINDS {
                let weight = if matches!(kind, TabKind::Start | TabKind::ValidP1 | TabKind::ValidP2 | TabKind::ValidMixed2) { 2 } else { 1 };
                c.push(Choice::exact(Action::Open(kind)).weight(weight));
            }
        }
        for i in 0..s.tabs.len() {
            c.push(Choice::exact(Action::Close(i)));
        }
        let len = s.tabs.len();
        if len >= 2 {
            c.push(Choice::exact(Action::Reorder { from: 0, to: len - 1 }).weight(2));
            c.push(Choice::exact(Action::Reorder { from: len - 1, to: 0 }).weight(2));
            for i in 0..len - 1 {
                c.push(Choice::exact(Action::Reorder { from: i, to: i + 1 }));
                c.push(Choice::exact(Action::Reorder { from: i + 1, to: i }));
            }
        }
        let n = s.tabs.iter().filter(|t| t.kind != TabKind::Start).count();
        c.push(Choice::exact(Action::RunBatch { cancel_after: None }).weight(5));
        if n > 0 {
            c.push(Choice::exact(Action::RunBatch { cancel_after: Some(0) }));
            for k in 1..=n {
                c.push(Choice::exact(Action::RunBatch { cancel_after: Some(k) }));
            }
        }
        for case in valid_cases() {
            c.push(Choice::exact(Action::PlanSpool(case)).weight(2));
        }
        for case in invalid_cases() {
            c.push(Choice::exact(Action::PlanSpool(case)));
        }
        c.push(Choice::exact(Action::AplessMarkupPrint).weight(30));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        match &action {
            Action::Open(kind) => {
                if s.tabs.len() >= MAX_TABS {
                    return Err(Failure::assert("open-limit", format!("{} tabs", s.tabs.len())));
                }
                let id = s.next_id;
                s.next_id += 1;
                s.tabs.push(TabModel { id, kind: *kind });
            }
            Action::Close(index) => {
                if *index >= s.tabs.len() {
                    return Err(Failure::assert("close-index", format!("{index} of {}", s.tabs.len())));
                }
                s.tabs.remove(*index);
            }
            Action::Reorder { from, to } => {
                if *from >= s.tabs.len() || *to >= s.tabs.len() {
                    return Err(Failure::assert("reorder-index", format!("{from}->{to} of {}", s.tabs.len())));
                }
                let tab = s.tabs.remove(*from);
                s.tabs.insert(*to, tab);
            }
            Action::RunBatch { .. } | Action::PlanSpool(_) | Action::AplessMarkupPrint => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &*w.state;
        let action: Action = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match (action, reply) {
            (Action::Open(_) | Action::Close(_) | Action::Reorder { .. }, Reply::Tabs { tabs }) => {
                expect_eq!("tabs-after-edit", &tabs, &model_tabs(s));
                Ok(())
            }
            (Action::RunBatch { cancel_after }, Reply::Batch { batch, tabs_before, tabs_after }) => check_batch(s, cancel_after, &batch, &tabs_before, &tabs_after),
            (Action::PlanSpool(case), Reply::Spool(sp)) => check_spool(&case, &sp),
            (Action::AplessMarkupPrint, Reply::Apless(a)) => check_apless(&a),
            (action, reply) => Err(Failure::assert("reply-to-action", format!("{action:?}: {reply:?}"))),
        }
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let snap: Vec<TabView> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        expect_eq!("tabs-match-model", &snap, &model_tabs(&*w.state));
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(PrintBatchTest)]
}
