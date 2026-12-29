//! Tear property tests for extensionless PDF intake, header sniffing, file picker options,
//! drag-and-drop, and saving across the real desktop app (`reader_desktop::build_headless_app`
//! driven through Rune's headless `Runtime`) and shared `files` helpers.
//!
//! Each trial generates a seeded mix of extensionless PDFs, dotted non-`.pdf` PDFs, `.pdf`/`.PDF`
//! files, PDFs with leading preambles inside or past ISO 32000-1's 1024-byte header window, empty
//! files, corrupt PDFs, and non-PDF garbage, then runs shrinkable sequences of window drops,
//! direct opens, web intake filtering, picker filter normalization, and saves.
//!
//! --plant-bug (`extensionless-pdf-drop-gate`) reintroduces the extension-only `.pdf` drop filter
//! and must be caught and shrunk by the checks.

use crate::common;
use reader_desktop::app::App;
use reader_desktop::chrome::Failure as OpenFailure;
use reader_desktop::edit;
use reader_desktop::files::{self, PDF_HEADER_SNIFF_LEN, Probe};
use reader_desktop::rune::{Env, FileDialogOptions, Runtime};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

const BUG: &str = "extensionless-pdf-drop-gate";
const HOST: &str = "extensionless-pdf";
const WINDOW: (f32, f32) = (1180.0, 860.0);
const FRAME: f64 = 1.0 / 60.0;
const MAX_STEPS: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum NameKind {
    NoExt,
    Dotted,
    LowerPdf,
    UpperPdf,
    Txt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum ContentKind {
    Valid1Page,
    Valid2Pages,
    ValidPreamble256,
    ValidPreamble1018,
    HeaderPast1024,
    Garbage2048,
    Empty,
    CorruptPdf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum PickerKind {
    PdfOnly,
    ImageAndPdf,
    TomlOnly,
    ImagesOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileSpec {
    id: u8,
    name_kind: NameKind,
    content_kind: ContentKind,
}

impl FileSpec {
    fn file_name(&self) -> String {
        match self.name_kind {
            NameKind::NoExt => format!("quarterly-report-{}", self.id),
            NameKind::Dotted => format!("2026.04.report-{}", self.id),
            NameKind::LowerPdf => format!("doc-{}.pdf", self.id),
            NameKind::UpperPdf => format!("INVOICE-{}.PDF", self.id),
            NameKind::Txt => format!("notes-{}.txt", self.id),
        }
    }

    fn bytes(&self) -> Vec<u8> {
        match self.content_kind {
            ContentKind::Valid1Page => common::pages_by_width(&[420]),
            ContentKind::Valid2Pages => common::pages_by_width(&[420, 540]),
            ContentKind::ValidPreamble256 => {
                let mut out = vec![b' '; 256];
                out.extend_from_slice(&common::pages_by_width(&[480]));
                out
            }
            ContentKind::ValidPreamble1018 => {
                // Header `%PDF-` sits at bytes 1018..1023 (inside the 1024-byte spec window).
                let mut out = vec![b' '; 1018];
                out.extend_from_slice(&common::pages_by_width(&[500]));
                out
            }
            ContentKind::HeaderPast1024 => {
                let mut out = vec![b'x'; 1024];
                out.extend_from_slice(&common::pages_by_width(&[500]));
                out
            }
            ContentKind::Garbage2048 => vec![b'G'; 2048],
            ContentKind::Empty => Vec::new(),
            ContentKind::CorruptPdf => b"%PDF-1.7\nnot a valid xref or object table\n".to_vec(),
        }
    }

    fn has_pdf_ext(&self) -> bool {
        matches!(self.name_kind, NameKind::LowerPdf | NameKind::UpperPdf)
    }

    fn has_header_in_1024(&self) -> bool {
        matches!(
            self.content_kind,
            ContentKind::Valid1Page | ContentKind::Valid2Pages | ContentKind::ValidPreamble256 | ContentKind::ValidPreamble1018 | ContentKind::CorruptPdf
        )
    }

    fn is_pdf_candidate(&self) -> bool {
        self.has_pdf_ext() || self.has_header_in_1024()
    }

    fn expected_pages(&self) -> Option<usize> {
        match self.content_kind {
            // When opened directly, the engine repairs a valid PDF even past a 1024-byte preamble,
            // while header sniffing (has_pdf_header / probe / web intake) enforces the 1024-byte cap.
            ContentKind::Valid1Page | ContentKind::ValidPreamble256 | ContentKind::ValidPreamble1018 | ContentKind::HeaderPast1024 => Some(1),
            ContentKind::Valid2Pages => Some(2),
            ContentKind::Garbage2048 | ContentKind::Empty | ContentKind::CorruptPdf => None,
        }
    }

    fn expected_failure(&self) -> Option<FailureTag> {
        match self.content_kind {
            ContentKind::Valid1Page | ContentKind::Valid2Pages | ContentKind::ValidPreamble256 | ContentKind::ValidPreamble1018 | ContentKind::HeaderPast1024 => None,
            ContentKind::Empty => Some(FailureTag::Empty),
            ContentKind::Garbage2048 => Some(FailureTag::NotPdf),
            ContentKind::CorruptPdf => Some(FailureTag::Damaged),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum FailureTag {
    Missing,
    Denied,
    Folder,
    Empty,
    NotPdf,
    Damaged,
    Truncated,
    Unreadable,
    Drm,
    FormatDisabled,
    DamagedFormat,
}

impl From<OpenFailure> for FailureTag {
    fn from(f: OpenFailure) -> Self {
        match f {
            OpenFailure::Missing => Self::Missing,
            OpenFailure::Denied => Self::Denied,
            OpenFailure::Folder => Self::Folder,
            OpenFailure::Empty => Self::Empty,
            OpenFailure::NotPdf => Self::NotPdf,
            OpenFailure::Damaged => Self::Damaged,
            OpenFailure::Truncated => Self::Truncated,
            OpenFailure::Unreadable => Self::Unreadable,
            OpenFailure::Drm => Self::Drm,
            OpenFailure::FormatDisabled(_) => Self::FormatDisabled,
            OpenFailure::DamagedFormat(_) => Self::DamagedFormat,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Action {
    DropOnWindow { files: Vec<FileSpec> },
    OpenDirect { file: FileSpec },
    CheckWebIntake { files: Vec<FileSpec> },
    CheckPickerOptions { kind: PickerKind },
    SaveActive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TabSnap {
    title: String,
    pages: Option<usize>,
    failure: Option<FailureTag>,
    has_error: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Snap {
    tabs: Vec<TabSnap>,
    active: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Reply {
    Window(Snap),
    WebIntake { items: Vec<(String, usize, bool)> },
    Picker { web_filters: usize, native_filters: Vec<Vec<String>>, pdf_only: bool },
    Saved { suggested: String, reopened_pages: Option<usize>, header_ok: bool },
}

// ---- Headless Runtime worker thread (Runtime is !Send) -----------------------------------------

type RunFn = Box<dyn FnOnce(&mut Runtime<App>) -> Result<Reply, String> + Send>;

enum Cmd {
    Run(RunFn, Sender<Result<Reply, String>>),
    Snap(Sender<Snap>),
    Quit,
}

struct Runner {
    tx: Sender<Cmd>,
    dir: PathBuf,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Runner {
    fn start(dir: PathBuf) -> Result<Self, Failure> {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let d = dir.clone();
        let thread = std::thread::Builder::new()
            .name("tear-extless".into())
            .spawn(move || owner(d, rx, ready_tx))
            .map_err(|e| Failure::assert("extless/spawn", e.to_string()))?;
        ready_rx.recv().map_err(|e| Failure::assert("extless/start", e.to_string()))??;
        Ok(Self { tx, dir, thread: Some(thread) })
    }

    fn run<F>(&self, f: F) -> Result<Reply, String>
    where
        F: FnOnce(&mut Runtime<App>) -> Result<Reply, String> + Send + 'static,
    {
        let (tx, rx) = channel();
        self.tx.send(Cmd::Run(Box::new(f), tx)).map_err(|_| "runtime closed".to_string())?;
        rx.recv().map_err(|_| "runtime crashed".to_string())?
    }

    fn snap(&self) -> Result<Snap, Failure> {
        let (tx, rx) = channel();
        self.tx.send(Cmd::Snap(tx)).map_err(|_| Failure::assert("extless/snap", "runtime closed"))?;
        rx.recv().map_err(|_| Failure::assert("extless/snap", "runtime crashed"))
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

fn snapshot(rt: &Runtime<App>) -> Snap {
    let tabs = rt
        .state
        .tabs
        .iter()
        .map(|t| TabSnap {
            title: t.title.clone(),
            pages: t.doc.as_ref().map(|d| d.page_count()),
            failure: t.failure.map(FailureTag::from),
            has_error: t.error.is_some(),
        })
        .collect();
    Snap { tabs, active: rt.state.active }
}

fn owner(dir: PathBuf, rx: Receiver<Cmd>, ready: Sender<Result<(), Failure>>) {
    // SAFETY: tear runs one trial at a time in this process.
    unsafe {
        std::env::set_var("RUNE_DIRS_ROOT", dir.join("dirs"));
        std::env::set_var("READER_GPU", "0");
    }
    reader_desktop::init_headless_process();
    let app = reader_desktop::build_headless_app(WINDOW);
    let mut rt = app.headless_runtime(WINDOW, Env::new(false, 1.0));
    rt.frame(FRAME);
    if ready.send(Ok(())).is_err() {
        return;
    }
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Run(f, reply) => {
                let _ = reply.send(f(&mut rt));
            }
            Cmd::Snap(reply) => {
                let _ = reply.send(snapshot(&rt));
            }
            Cmd::Quit => break,
        }
    }
}

fn write_spec(dir: &Path, spec: &FileSpec) -> Result<PathBuf, String> {
    let path = dir.join(spec.file_name());
    std::fs::write(&path, spec.bytes()).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

fn apply(rt: &mut Runtime<App>, action: &Action, bug: Option<&str>, dir: &Path) -> Result<Reply, String> {
    match action {
        Action::DropOnWindow { files } => {
            let mut paths = Vec::with_capacity(files.len());
            for f in files {
                paths.push(write_spec(dir, f)?);
            }
            let drop_paths = if bug == Some(BUG) {
                // Planted regression: reject extensionless files before delivering the drop.
                paths.into_iter().filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))).collect()
            } else {
                paths
            };
            if !drop_paths.is_empty() {
                rt.drop_files(drop_paths, Some((WINDOW.0 * 0.5, WINDOW.1 * 0.5)));
                rt.frame(FRAME);
            }
            Ok(Reply::Window(snapshot(rt)))
        }
        Action::OpenDirect { file } => {
            let path = write_spec(dir, file)?;
            let probe = files::probe(&path);
            let expect_probe = match file.content_kind {
                ContentKind::Empty => Probe::Empty,
                ContentKind::Garbage2048 | ContentKind::HeaderPast1024 => Probe::NotPdf,
                _ => Probe::Pdf,
            };
            if probe != expect_probe {
                return Err(format!("probe mismatch for {}: got {probe:?}, expected {expect_probe:?}", file.file_name()));
            }
            rt.update(|s, _| s.open_path(path));
            rt.frame(FRAME);
            Ok(Reply::Window(snapshot(rt)))
        }
        Action::CheckWebIntake { files } => {
            let raw: Vec<(String, Vec<u8>)> = files.iter().map(|f| (f.file_name(), f.bytes())).collect();
            let got = files::filter_pdf_intake(raw);
            let items = got.into_iter().map(|(name, bytes)| (name, bytes.len(), files::has_pdf_header(&bytes))).collect();
            Ok(Reply::WebIntake { items })
        }
        Action::CheckPickerOptions { kind } => {
            let opts = match kind {
                PickerKind::PdfOnly => FileDialogOptions::new().filter("PDF", &["pdf"]),
                PickerKind::ImageAndPdf => FileDialogOptions::new().filter("Images", &["png", "jpg", "pdf"]),
                PickerKind::TomlOnly => FileDialogOptions::new().filter("TOML", &["toml"]),
                PickerKind::ImagesOnly => FileDialogOptions::new().filter("Images", &["png", "jpg"]),
            };
            let pdf_only = files::is_pdf_only_options(&opts);
            let web = files::web_open_options(opts.clone());
            let native = files::native_open_options(opts);
            Ok(Reply::Picker {
                web_filters: web.filters.len(),
                native_filters: native.filters.into_iter().map(|(_, exts)| exts).collect(),
                pdf_only,
            })
        }
        Action::SaveActive => {
            let Some(tab) = rt.state.tab() else {
                return Err("no active tab".into());
            };
            let title = tab.title.clone();
            let suggested = files::pdf_file_name(&title);
            let out_dir = dir.join("saved");
            std::fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
            let target = out_dir.join(&suggested);
            let saved = std::cell::Cell::new(false);
            rt.update(|s, _| {
                saved.set(edit::save(s, s.active, Some(target.clone())));
            });
            let saved = saved.get();
            rt.frame(FRAME);
            if !saved {
                return Err(format!("save failed for {title}: {:?}", rt.state.edit.error));
            }
            let bytes = std::fs::read(&target).map_err(|e| e.to_string())?;
            let header_ok = files::has_pdf_header(&bytes);
            let reopened_pages = reader_core::Document::open(&target).ok().map(|d| d.page_count());
            Ok(Reply::Saved { suggested, reopened_pages, header_ok })
        }
    }
}

// ---- Model & Test ------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize)]
struct Model {
    step: usize,
    next_id: u8,
    /// Open tabs indexed by title -> expected (pages, failure).
    tabs: BTreeMap<String, (Option<usize>, Option<FailureTag>)>,
    active_title: Option<String>,
}

impl Model {
    fn open_expected(&mut self, spec: &FileSpec) {
        let title = spec.file_name();
        self.tabs.insert(title.clone(), (spec.expected_pages(), spec.expected_failure()));
        self.active_title = Some(title);
    }

    fn has_valid_active(&self) -> bool {
        self.active_title.as_deref().and_then(|t| self.tabs.get(t)).is_some_and(|(pages, _)| pages.is_some())
    }
}

struct ExtlessTest;

impl Test for ExtlessTest {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("extensionless PDF intake, header sniffing, file picker options, drag-and-drop and saving".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ExtlessHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let state = &*w.state;
        if state.step >= MAX_STEPS {
            return Vec::new();
        }
        let id = state.next_id;
        let name_kinds = [NameKind::NoExt, NameKind::Dotted, NameKind::LowerPdf, NameKind::UpperPdf, NameKind::Txt];
        let content_kinds = [
            ContentKind::Valid1Page,
            ContentKind::Valid2Pages,
            ContentKind::ValidPreamble256,
            ContentKind::ValidPreamble1018,
            ContentKind::HeaderPast1024,
            ContentKind::Garbage2048,
            ContentKind::Empty,
            ContentKind::CorruptPdf,
        ];

        let mut out = Vec::new();
        // Single-file drops covering every interesting name x content combination.
        for &nk in &name_kinds {
            for &ck in &[ContentKind::Valid1Page, ContentKind::ValidPreamble256, ContentKind::Garbage2048, ContentKind::Empty, ContentKind::CorruptPdf] {
                out.push(Choice::exact(Action::DropOnWindow {
                    files: vec![FileSpec { id, name_kind: nk, content_kind: ck }],
                }));
            }
        }
        // Mixed drop: non-PDF sidecar + extensionless valid PDF (sidecar must be ignored, PDF opened).
        out.push(Choice::exact(Action::DropOnWindow {
            files: vec![
                FileSpec { id, name_kind: NameKind::Txt, content_kind: ContentKind::Garbage2048 },
                FileSpec { id: id.wrapping_add(1), name_kind: NameKind::NoExt, content_kind: ContentKind::Valid2Pages },
            ],
        }));
        // Direct open with preamble right at the 1024-byte boundary vs past 1024.
        for &ck in &content_kinds {
            out.push(Choice::exact(Action::OpenDirect {
                file: FileSpec { id, name_kind: NameKind::NoExt, content_kind: ck },
            }));
        }
        // Web intake (PWA launch queue / browser intake) with mixed & rejected batches.
        out.push(Choice::exact(Action::CheckWebIntake {
            files: vec![
                FileSpec { id, name_kind: NameKind::NoExt, content_kind: ContentKind::Garbage2048 },
                FileSpec { id: id.wrapping_add(1), name_kind: NameKind::Dotted, content_kind: ContentKind::ValidPreamble1018 },
            ],
        }));
        out.push(Choice::exact(Action::CheckWebIntake {
            files: vec![
                FileSpec { id, name_kind: NameKind::NoExt, content_kind: ContentKind::HeaderPast1024 },
                FileSpec { id: id.wrapping_add(1), name_kind: NameKind::Txt, content_kind: ContentKind::Garbage2048 },
            ],
        }));
        // Picker option checks for all 4 dialog kinds.
        for kind in [PickerKind::PdfOnly, PickerKind::ImageAndPdf, PickerKind::TomlOnly, PickerKind::ImagesOnly] {
            out.push(Choice::exact(Action::CheckPickerOptions { kind }));
        }
        // Save the currently open valid PDF (verifies suggested .pdf name and round-trip validity).
        if state.has_valid_active() {
            out.push(Choice::exact(Action::SaveActive));
        }
        out
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        w.state.step += 1;
        w.state.next_id = w.state.next_id.wrapping_add(2);
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, Model>, sent: &Sent, reply: serde_json::Value) -> Result<(), Failure> {
        let action: Action = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("decode-reply", e.to_string()))?;
        match (&action, reply) {
            (Action::DropOnWindow { files }, Reply::Window(_)) => {
                let candidates: Vec<&FileSpec> = files.iter().filter(|f| f.is_pdf_candidate()).collect();
                if !candidates.is_empty() {
                    for f in candidates {
                        w.state.open_expected(f);
                    }
                } else if let Some(first) = files.first() {
                    w.state.open_expected(first);
                }
            }
            (Action::OpenDirect { file }, Reply::Window(_)) => {
                w.state.open_expected(file);
            }
            (Action::CheckWebIntake { files }, Reply::WebIntake { items }) => {
                let expected: Vec<&FileSpec> = files.iter().filter(|f| f.is_pdf_candidate()).collect();
                if !expected.is_empty() {
                    expect_eq!("web-intake-accepted-count", items.len(), expected.len());
                    for ((name, len, _), spec) in items.iter().zip(expected.iter()) {
                        expect_eq!("web-intake-name", name, &spec.file_name());
                        expect_eq!("web-intake-full-len", *len, spec.bytes().len());
                    }
                } else if let Some(first) = files.first() {
                    expect_eq!("web-intake-rejected-count", items.len(), 1);
                    expect_eq!("web-intake-rejected-name", &items[0].0, &first.file_name());
                    if items[0].1 > PDF_HEADER_SNIFF_LEN {
                        return Err(Failure::assert("web-intake-truncates-non-pdf", format!("len {} > {PDF_HEADER_SNIFF_LEN}", items[0].1)));
                    }
                    expect_eq!("web-intake-rejected-has-no-header", items[0].2, false);
                }
            }
            (Action::CheckPickerOptions { kind }, Reply::Picker { web_filters, native_filters, pdf_only }) => match kind {
                PickerKind::PdfOnly => {
                    expect_eq!("picker-pdf-only", pdf_only, true);
                    expect_eq!("picker-web-clears-pdf-filter", web_filters, 0);
                    expect_eq!("picker-native-adds-wildcard", native_filters.len(), 2);
                    expect_eq!("picker-native-keeps-pdf-first", native_filters[0], vec!["pdf".to_string()]);
                    expect_eq!("picker-native-wildcard-second", native_filters[1], vec!["*".to_string()]);
                }
                PickerKind::ImageAndPdf => {
                    expect_eq!("picker-mixed-not-pdf-only", pdf_only, false);
                    expect_eq!("picker-web-clears-mixed-pdf-filter", web_filters, 0);
                    expect_eq!("picker-native-mixed-adds-wildcard", native_filters.len(), 2);
                    expect_eq!("picker-native-mixed-wildcard", native_filters[1], vec!["*".to_string()]);
                }
                PickerKind::TomlOnly | PickerKind::ImagesOnly => {
                    expect_eq!("picker-non-pdf-not-pdf-only", pdf_only, false);
                    expect_eq!("picker-web-keeps-non-pdf-filter", web_filters, 1);
                    expect_eq!("picker-native-keeps-non-pdf-filter", native_filters.len(), 1);
                }
            },
            (Action::SaveActive, Reply::Saved { suggested, reopened_pages, header_ok }) => {
                if !files::has_pdf_extension(&suggested) {
                    return Err(Failure::assert("saved-name-has-pdf-ext", suggested));
                }
                if suggested.to_ascii_lowercase().ends_with(".pdf.pdf") {
                    return Err(Failure::assert("saved-name-no-double-pdf", suggested));
                }
                expect_eq!("saved-has-pdf-header", header_ok, true);
                let expected_pages = w.state.active_title.as_deref().and_then(|t| w.state.tabs.get(t)).and_then(|(p, _)| *p);
                expect_eq!("saved-reopens-same-pages", reopened_pages, expected_pages);
                // Save As moves the active tab to the saved filename.
                if let Some(old) = w.state.active_title.take()
                    && let Some(entry) = w.state.tabs.remove(&old)
                {
                    w.state.tabs.insert(suggested.clone(), entry);
                    w.state.active_title = Some(suggested);
                }
            }
            _ => return Err(Failure::assert("reply-kind-mismatch", "unexpected reply for action")),
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let live = w.snapshot(HOST).ok_or_else(|| Failure::assert("snapshot", "missing snapshot"))?;
        let snap: Snap = serde_json::from_value(live.clone()).map_err(|e| Failure::assert("snapshot-decode", e.to_string()))?;
        expect_eq!("tab-count", snap.tabs.len(), w.state.tabs.len());
        for tab in &snap.tabs {
            let Some((exp_pages, exp_failure)) = w.state.tabs.get(&tab.title) else {
                return Err(Failure::assert("unexpected-tab", format!("unexpected tab {}", tab.title)));
            };
            expect_eq!("tab-pages", tab.pages, *exp_pages);
            expect_eq!("tab-failure", tab.failure, *exp_failure);
            expect_eq!("tab-error-matches-failure", tab.has_error, exp_failure.is_some());
        }
        if let Some(active) = &w.state.active_title {
            let got = snap.tabs.get(snap.active).map(|t| t.title.as_str());
            expect_eq!("active-tab", got, Some(active.as_str()));
        }
        Ok(())
    }
}

struct ExtlessHost;

impl Host for ExtlessHost {
    type App = Runner;
    type Action = Action;
    type Reply = Reply;
    type Snap = Snap;

    fn open(&self, ctx: &HostCtx) -> Result<Runner, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        Runner::start(dir)
    }

    fn act(&self, app: &mut Runner, action: Action, ctx: &HostCtx) -> Result<Reply, Failure> {
        let bug = ctx.bug.as_deref().filter(|b| *b == BUG).map(str::to_string);
        let dir = app.dir.clone();
        app.run(move |rt| apply(rt, &action, bug.as_deref(), &dir)).map_err(|e| Failure::assert(HOST, e))
    }

    fn observe(&self, app: &Runner, _ctx: &HostCtx) -> Option<Snap> {
        app.snap().ok()
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ExtlessTest)]
}