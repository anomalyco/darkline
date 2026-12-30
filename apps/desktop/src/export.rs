//! File ▸ Export for text, Markdown, documents and spreadsheets: a small sheet (pages and a few options), the save
//! panel, then `reader-export` on a worker; and Edit ▸ Copy as Markdown for the selection. The
//! options are kept for the session, per format.

use crate::app::App;
use crate::plugins::{self, Hook};
use reader_core::{CancelToken, Document, PageKind};
use reader_i18n::t;
use rune::{El, FileDialogOptions, ScrollSpec, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, Field, Kit, ScrollBar, SegmentedControl, TextInput};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Markdown,
    /// Figures are drawn from the page into the file, so there's no images option.
    Word,
    /// The tables as worksheets.
    Excel,
}

/// The sheet and what it remembers.
pub struct State {
    pub open: Option<Kind>,
    /// All, the current page, or the range typed.
    pub pages: usize,
    pub range: TextEdit,
    pub images: bool,
    pub page_marks: bool,
    pub front_matter: bool,
    /// Paragraphs, lines as on the page, the layout kept.
    pub layout: usize,
    pub form_feeds: bool,
    /// Excel: a sheet per table, per page, or one.
    pub sheets: usize,
    pub ocr: bool,
    pub error: Option<String>,
    /// Convert to PDF failed: shown in its error pill until closed or retried.
    pub convert_error: Option<ConvertError>,
    /// Export was pressed with no usable pages: the range says why until it's fixed.
    pub pressed: bool,
    pub running: Option<(Receiver<Result<(), String>>, CancelToken)>,
    /// A conversion to PDF running on a worker; its result is opened or shown at `poll`.
    pub converting: Option<(Receiver<Result<PathBuf, String>>, CancelToken)>,
}

/// A conversion to PDF that failed.
pub struct ConvertError {
    /// The engine's or writer's words, under Details.
    pub why: String,
    pub shown: bool,
}

impl Default for State {
    fn default() -> Self {
        Self { open: None, pages: 0, range: TextEdit::new(""), images: true, page_marks: false, front_matter: false, layout: 0, form_feeds: false, sheets: 0, ocr: true, error: None, convert_error: None, pressed: false, running: None, converting: None }
    }
}

pub fn has_selection(s: &App) -> bool {
    s.tab().and_then(|t| t.view.selection).is_some_and(|sel| !sel.is_empty())
}

/// File ▸ Convert to PDF…: save a PDF copy of a non-PDF document and open it in its own tab.
pub fn convert_to_pdf(s: &mut App, tx: &mut Tx) {
    if !crate::commands::can_convert_to_pdf(s) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    let stem = tab.path.file_stem().map(|n| n.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| tab.title.clone());
    let directory = if tab.edit.untitled { None } else { tab.path.parent().map(Path::to_path_buf) };
    let options = FileDialogOptions { title: t::convert_to_pdf_save().into(), file_name: Some(crate::files::pdf_file_name(&format!("{stem}.pdf"))), directory, ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_export(s, tx, options, move |s, result| match result {
        Ok(target) => convert_to_target(s, doc, target),
        Err(e) => {
            let why = if e.is_empty() { t::convert_to_pdf_failed().to_string() } else { e };
            s.export.convert_error = Some(ConvertError { why, shown: false });
        }
    });
}

/// Convert the active tab's document to a PDF at out, write it, and open the copy; headless
/// tests and direct conversion use this. The converted PDF is a new tab, the original stays.
pub fn convert_to_pdf_to_path(s: &mut App, out: PathBuf) -> Result<PathBuf, String> {
    let doc = s.tab().and_then(|t| t.doc.as_ref()).cloned().ok_or_else(|| t::convert_to_pdf_failed().to_string())?;
    let bytes = reader_ops::convert::to_pdf(&doc, &reader_ops::convert::ConvertOptions::default(), &CancelToken::new()).map_err(|e| {
        tracing::warn!("can't convert to PDF: {e}");
        t::convert_to_pdf_failed().to_string()
    })?;
    #[cfg(feature = "fs")]
    {
        crate::files::write(&out, &bytes)?;
        s.open_path(out.clone());
        Ok(out)
    }
    #[cfg(not(feature = "fs"))]
    {
        let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| crate::files::pdf_file_name(t::convert_to_pdf()));
        let path = crate::files::hold(&name, bytes);
        s.open_path(path.clone());
        Ok(path)
    }
}

/// Convert `doc` to a PDF on a worker, write it to `target`, and open the copy; `poll` opens it
/// or shows the failure in the conversion error pill.
fn convert_to_target(s: &mut App, doc: Document, target: crate::files::Target) {
    if let Some((_, previous)) = s.export.converting.take() {
        previous.cancel();
    }
    s.export.convert_error = None;
    let cancel = CancelToken::new();
    let stop = cancel.clone();
    let (tx, rx) = channel();
    crate::background::spawn("convert-pdf", move || {
        let r = convert_run(&doc, target, &stop);
        let _ = tx.send(r);
        crate::boot::wake();
    })
    .expect("spawn convert");
    s.export.converting = Some((rx, cancel));
    s.mark_dirty();
}

fn convert_run(doc: &Document, target: crate::files::Target, cancel: &CancelToken) -> Result<PathBuf, String> {
    let bytes = reader_ops::convert::to_pdf(doc, &reader_ops::convert::ConvertOptions::default(), cancel).map_err(|e| {
        tracing::warn!("can't convert to PDF: {e}");
        reader_log::chain(&e)
    })?;
    #[cfg(feature = "fs")]
    let path = crate::files::path_of(&target);
    crate::files::write(&target, &bytes).map_err(|e| {
        tracing::warn!("can't write the converted PDF: {e}");
        e
    })?;
    #[cfg(feature = "fs")]
    {
        Ok(path)
    }
    #[cfg(not(feature = "fs"))]
    {
        Ok(crate::files::hold(&crate::files::file_name(&target), bytes))
    }
}

/// A conversion to PDF as working, in the status pill's place while it runs.
pub fn pill(s: &App) -> Option<String> {
    s.export.converting.is_some().then(|| t::export_working().to_string())
}

/// A failed conversion to PDF, in an error pill that stays until closed (DESIGN.md: errors):
/// what failed, Convert to PDF… again as the fix, the engine's words under Details, and Close.
pub fn convert_notice(s: &App, k: &Kit) -> Option<El> {
    let e = s.export.convert_error.as_ref()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed {
            key: "convert-error",
            title: t::convert_to_pdf_failed().into(),
            about: None,
            fix: Some(crate::chrome::fix("convert-error-fix", t::convert_to_pdf(), convert_to_pdf, k)),
            details: Some(crate::chrome::Details {
                why: e.why.clone(),
                shown: e.shown,
                toggle: |s: &mut App| {
                    if let Some(e) = &mut s.export.convert_error {
                        e.shown = !e.shown;
                    }
                },
            }),
            close: |s: &mut App| s.export.convert_error = None,
        },
        k,
    ))
}

pub fn open(s: &mut App, kind: Kind) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    s.popup = None;
    let st = &mut s.export;
    st.open = Some(kind);
    st.error = None;
    st.pressed = false;
    s.mark_dirty();
}

fn close(s: &mut App) {
    if let Some((_, cancel)) = s.export.running.take() {
        cancel.cancel();
    }
    s.export.open = None;
    s.export.error = None;
    s.mark_dirty();
}

/// The pages the sheet says (0-based), or why it can't say.
fn pages(s: &App) -> Result<Vec<usize>, String> {
    let tab = s.tab().ok_or_default()?;
    let n = tab.doc.as_ref().map_or(0, |d| d.page_count());
    match s.export.pages {
        0 => Ok((0..n).collect()),
        1 => Ok(vec![tab.view.current_page(s.viewport).min(n.saturating_sub(1))]),
        _ => reader_core::parse_page_range(&s.export.range.text.replace(' ', ""), n).map_err(|_| t::export_range_invalid(n as u64)),
    }
}

trait OkOrDefault<T> {
    fn ok_or_default(self) -> Result<T, String>;
}
impl<T> OkOrDefault<T> for Option<T> {
    fn ok_or_default(self) -> Result<T, String> {
        self.ok_or_else(String::new)
    }
}

/// Ask where, then export.
fn choose(s: &mut App, tx: &mut Tx) {
    let Some(kind) = s.export.open else { return };
    if !pages(s).is_ok_and(|p| !p.is_empty()) {
        s.export.pressed = true;
        return;
    }
    let Some(tab) = s.tab() else { return };
    let (ext, filter) = match kind {
        Kind::Markdown => ("md", "Markdown"),
        Kind::Text => ("txt", "Text"),
        Kind::Word => ("docx", "Word"),
        Kind::Excel => ("xlsx", "Excel"),
    };
    let stem = tab.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tab.title.clone());
    let directory = if tab.edit.untitled { None } else { tab.path.parent().map(Path::to_path_buf) };
    let title = match kind {
        Kind::Markdown => t::export_as_markdown(),
        Kind::Text => t::export_as_text(),
        Kind::Word => t::export_as_word(),
        Kind::Excel => t::export_as_excel(),
    };
    // App Sandbox: a save panel grants access to the .md file alone, not the sibling <stem>_images
    // folder Markdown writes into, so pick a folder and write the file and its images there.
    #[cfg(all(target_os = "macos", feature = "mas", feature = "fs"))]
    if kind == Kind::Markdown && s.export.images {
        let folder_options = FileDialogOptions { title: title.into(), directory, ..Default::default() };
        let name = format!("{stem}.{ext}");
        let source = tab.path.clone();
        crate::files::ask_folder(tx, folder_options, move |s, folder, _tx| {
            let scope = crate::files::acquire_scope(&folder);
            let target = folder.join(&name);
            if crate::files::same_file(&target, &source) {
                s.export.error = Some(reader_i18n::t::print_same_file().into());
                return;
            }
            // A folder picker gives no overwrite prompt of its own; refuse silently clobbering an
            // existing Markdown file with the same name.
            if crate::files::existing_in_folder(&folder, std::slice::from_ref(&name)) > 0 {
                s.export.error = Some(reader_i18n::t::mobile_name_taken_title(&name));
                return;
            }
            start_with_scope(s, target, Some(scope));
        });
        return;
    }
    let options = FileDialogOptions { title: title.into(), file_name: Some(format!("{stem}.{ext}")), directory, ..Default::default() }.filter(filter, &[ext]);
    crate::files::ask_export(s, tx, options, |s, result| match result {
        Ok(target) => start(s, target),
        Err(e) => s.export.error = Some(e),
    });
}

fn start(s: &mut App, path: crate::files::Target) {
    start_with_scope(s, path, None);
}

fn start_with_scope(s: &mut App, path: crate::files::Target, _scope: Option<crate::files::ScopeGuard>) {
    let Some(kind) = s.export.open else { return };
    let Ok(pages) = pages(s) else { return };
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    let source = tab.path.clone();
    let st = &s.export;
    let opts = reader_export::Options {
        format: match kind {
            Kind::Markdown => reader_export::Format::Markdown,
            Kind::Text => reader_export::Format::Text,
            Kind::Word => reader_export::Format::Docx,
            Kind::Excel => reader_export::Format::Xlsx,
        },
        sheets: [reader_export::Sheets::Table, reader_export::Sheets::Page, reader_export::Sheets::Document][st.sheets.min(2)],
        text_mode: [reader_export::TextMode::Paragraphs, reader_export::TextMode::Lines, reader_export::TextMode::Layout][st.layout.min(2)],
        page_breaks: st.form_feeds,
        page_markers: st.page_marks,
        front_matter: st.front_matter,
        ..Default::default()
    };
    let images = kind == Kind::Markdown && st.images;
    #[cfg(feature = "fs")]
    let edited = images.then(|| tab.edit.editor.as_ref().filter(|e| e.doc.has_overlay()).map(|e| e.doc.clone())).flatten();
    let job = Job {
        doc,
        source,
        #[cfg(feature = "fs")]
        edited,
        pages,
        opts,
        images,
        ocr: st.ocr.then(|| s.ocr.recognizer()),
        path,
        #[cfg(all(target_os = "macos", feature = "mas"))]
        folder_scope: _scope,
    };
    let cancel = CancelToken::new();
    let (tx, rx) = channel();
    let stop = cancel.clone();
    let trace = s.trace;
    crate::background::spawn("export", move || {
            let t0 = rune::time::now();
            let r = run(&job, &stop);
            if trace {
                eprintln!("trace: exported {} pages to {} in {:.1} ms: {:?}", job.pages.len(), crate::files::name(&job.path), t0.elapsed().as_secs_f64() * 1000.0, r.as_ref().err());
            }
            let _ = tx.send(r);
            crate::boot::wake();
        })
        .expect("spawn export");
    s.export.error = None;
    s.export.running = Some((rx, cancel));
    s.mark_dirty();
}

/// One export: what, where from, where to.
struct Job {
    doc: Document,
    /// The document's file (its images are read from it when unedited).
    source: PathBuf,
    /// Unsaved edits snapshot so Markdown image extraction matches the edited document.
    #[cfg(feature = "fs")]
    edited: Option<reader_ops::edit::EditDoc>,
    pages: Vec<usize>,
    opts: reader_export::Options,
    images: bool,
    ocr: Option<crate::ocr::Recognizer>,
    path: crate::files::Target,
    /// Keeps the chosen folder's security scope alive while Markdown writes its sibling images.
    #[cfg(all(target_os = "macos", feature = "mas"))]
    folder_scope: Option<crate::files::ScopeGuard>,
}

/// Scanned pages recognised first (through the OCR cache), then the export, written whole
/// beside the target and renamed over it.
fn run(job: &Job, cancel: &CancelToken) -> Result<(), String> {
    let Job {
        doc,
        source,
        #[cfg(feature = "fs")]
        edited,
        pages,
        opts,
        images,
        ocr,
        path,
        #[cfg(all(target_os = "macos", feature = "mas"))]
        folder_scope: _folder_scope,
    } = job;
    let _src_scope = crate::files::acquire_scope(source);
    let (images, pages) = (*images, pages.as_slice());
    if let Some(r) = ocr {
        for &p in pages {
            if cancel.is_cancelled() {
                return Err(t::cancel().into());
            }
            if doc.ocr_page(p).is_none() && doc.analyze(p).is_ok_and(|a| a.kind == PageKind::ImageOnly) {
                r.recognize(doc, p, cancel);
            }
        }
    }
    // Markdown's images go in files beside it, so only to a file on disk.
    #[cfg(feature = "fs")]
    let insp = if images && doc.is_pdf() {
        let (bytes, password) = match edited {
            Some(ed) => (reader_ops::Bytes::Owned(ed.to_bytes(&reader_ops::edit::SaveOptions::default()).map_err(|e| e.to_string())?), None),
            None => (reader_ops::Bytes::open(source).map_err(|e| e.to_string())?, crate::edit::document::password(source)),
        };
        Some(reader_ops::inspect::Inspector::open(std::sync::Arc::new(bytes), password.as_deref()).map_err(|e| e.to_string())?)
    } else {
        None
    };
    #[cfg(feature = "fs")]
    let files = insp.as_ref().map(|i| {
        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let href = format!("{name}_images");
        let mut blocked: std::collections::HashSet<std::path::PathBuf> = std::collections::HashSet::new();
        blocked.insert(source.clone());
        if let Ok(path) = source.canonicalize() {
            blocked.insert(path);
        }
        reader_export::files::ImageFiles::new(i, path.with_file_name(&href), &href).with_blocked(blocked)
    });
    #[cfg(feature = "fs")]
    let images = files.as_ref().map(|f| f as &dyn reader_export::ImageWriter);
    #[cfg(not(feature = "fs"))]
    let images: Option<&dyn reader_export::ImageWriter> = {
        let _ = (images, source);
        None
    };
    let mut out = Vec::new();
    reader_export::export(doc, pages, opts, images, cancel, &mut out).map_err(|e| e.message)?;
    #[cfg(feature = "fs")]
    if let Some(files) = &files {
        if files.refused().is_some() {
            return Err(t::print_same_file().into());
        }
        let errs = files.errors();
        if !errs.is_empty() {
            return Err(errs.join("; "));
        }
    }
    crate::files::write(path, &out)
}

/// The worker finished: close the sheet, or say why not; a converted PDF opens in its tab or its
/// failure is shown. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    if s.export.converting.is_some() {
        let ready = s.export.converting.as_ref().and_then(|(rx, _)| rx.try_recv().ok());
        if let Some(r) = ready {
            s.export.converting = None;
            match r {
                Ok(path) => {
                    s.export.convert_error = None;
                    s.open_path(path);
                }
                Err(why) => s.export.convert_error = Some(ConvertError { why, shown: false }),
            }
            changed = true;
        }
    }
    if s.export.running.is_some() {
        let ready = s.export.running.as_ref().and_then(|(rx, _)| rx.try_recv().ok());
        if let Some(r) = ready {
            s.export.running = None;
            match r {
                Ok(()) => {
                    s.export.open = None;
                    s.export.error = None;
                }
                Err(e) => s.export.error = Some(t::export_failed(e).to_string()),
            }
            changed = true;
        }
    }
    changed
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(kind) = s.export.open else { return };
    let st = &s.export;
    let name = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let title = match kind {
        Kind::Markdown => t::export_as_markdown(),
        Kind::Text => t::export_as_text(),
        Kind::Word => t::export_as_word(),
        Kind::Excel => t::export_as_excel(),
    };
    let busy = st.running.is_some();
    let labels = [t::export_pages_all(), t::export_pages_current(), t::export_pages_range()];
    let which = SegmentedControl::new(&labels, Some(st.pages)).width(Some(crate::chrome::dialog_body_w(s, 440.0, 16.0).min(392.0))).label(t::export_pages()).on_pick(|s: &mut App, i, tx: &mut Tx| {
        s.export.pages = i;
        s.export.error = None;
        if i == 2 {
            tx.focus_when_shown_and_reveal("export-range", false);
        }
    });
    let mut body = col().w_full().px(16.0).gap(12.0).child(Field::new().label(t::export_pages()).control(which.build(k).key("export-pages")).build(k));
    if st.pages == 2 {
        let input = TextInput::new(&st.range).label(t::export_range()).placeholder(t::export_range_example()).width(None).on_edit(|s: &mut App| &mut s.export.range).on_submit(choose).build(k).key("export-range");
        body = body.child(input);
        if let (Err(e), true) = (pages(s), st.pressed || !st.range.text.trim().is_empty()) {
            body = body.child(text(e).font(k.ty.small).color(k.c.text_muted).wrap().w_full());
        }
    }
    match kind {
        Kind::Markdown => {
            body = body
                .child(Checkbox::new(st.images).label(t::export_images()).on_toggle(|s: &mut App| s.export.images = !s.export.images).build(k).key("export-images"))
                .child(Checkbox::new(st.page_marks).label(t::export_page_marks()).on_toggle(|s: &mut App| s.export.page_marks = !s.export.page_marks).build(k).key("export-marks"))
                .child(Checkbox::new(st.front_matter).label(t::export_front_matter()).on_toggle(|s: &mut App| s.export.front_matter = !s.export.front_matter).build(k).key("export-front"));
        }
        Kind::Text => {
            let layouts = [t::export_layout_paragraphs(), t::export_layout_lines(), t::export_layout_keep()];
            let layout = SegmentedControl::new(&layouts, Some(st.layout)).width(Some(crate::chrome::dialog_body_w(s, 440.0, 16.0).min(392.0))).label(t::export_layout()).on_pick(|s: &mut App, i, _tx: &mut Tx| s.export.layout = i);
            body = body
                .child(Field::new().label(t::export_layout()).control(layout.build(k).key("export-layout")).build(k))
                .child(Checkbox::new(st.form_feeds).label(t::export_form_feeds()).wrap_anywhere().on_toggle(|s: &mut App| s.export.form_feeds = !s.export.form_feeds).build(k).key("export-ff"));
        }
        Kind::Word => {}
        Kind::Excel => {
            let choices = [t::export_sheets_table(), t::export_sheets_page(), t::export_sheets_document()];
            let sheets = SegmentedControl::new(&choices, Some(st.sheets)).width(Some(crate::chrome::dialog_body_w(s, 440.0, 16.0).min(392.0))).label(t::export_sheets()).on_pick(|s: &mut App, i, _tx: &mut Tx| s.export.sheets = i);
            body = body.child(Field::new().label(t::export_sheets()).control(sheets.build(k).key("export-sheets")).build(k));
        }
    }
    // Scanned pages among those analysed: offer to recognise them.
    let scanned = s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|d| pages(s).unwrap_or_default().iter().any(|&p| d.cached_analysis(p).is_some_and(|a| a.kind == PageKind::ImageOnly)));
    // Recognised first: where the build recognises text.
    if scanned && cfg!(feature = "ocr-native") {
        body = body.child(Checkbox::new(st.ocr).label(t::export_ocr()).on_toggle(|s: &mut App| s.export.ocr = !s.export.ocr).build(k).key("export-ocr"));
    }
    if busy {
        body = body.child(text(t::export_working()).font(k.ty.ui_medium).color(k.c.text_muted).w_full().key("export-working"));
    } else {
        let plugin_actions = plugins::actions(s, Hook::Export);
        if !plugin_actions.is_empty() {
            let mut buttons = Vec::new();
            for action in plugin_actions {
                let key = format!("export-plugin-{}", action.key);
                let button = Button::new(action.label.clone())
                    .variant(ButtonVariant::Neutral)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        close(s);
                        plugins::invoke(s, &action, tx);
                    })
                    .build(k)
                    .key(key)
                    .shrink()
                    .max_w(408.0);
                buttons.push(button);
            }
            let list = row().w_full().gap(8.0).flex_wrap().children(buttons);
            body = body.child(
                col()
                    .key("export-plugins")
                    .w_full()
                    .max_h(160.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .scroll_edge_fade(16.0)
                    .scroll_margin(16.0)
                    .child(list)
                    .scroll_bar(k),
            );
        }
    }
    if let Some(e) = &st.error {
        body = body.child(crate::chrome::inline_error("export-error", e.clone(), k).w_full());
    }
    let actions = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .justify_end()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("export-cancel"))
        .child(crate::chrome::busy_button(t::export_button(), busy, ButtonVariant::Submit, k).shortcut("↩").on_press(choose).build(k).key("export-ok"));
    crate::chrome::dialog("export", title, Some(name), k).width(440.0).on_close(close).child(body).actions(actions).build(k, layer);
}
